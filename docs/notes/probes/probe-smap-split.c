/*
 * Which `smaps` clean/dirty column does each kind of page land in?
 *
 * The question `docs/BUGS.md` BUG-110 exists for: this kernel prints
 * `Private_Dirty: <rss>` on every record and `0` in the other three, and the
 * host measured here does not do that - a read-in page of a shared library is
 * `Shared_Clean`, not private-dirty. Before any fix, what the host does.
 *
 * One case per **child process**, so exactly one mapping of the case's kind is
 * in the child's address space when its `smaps` is read: several mappings in
 * one process merge, alias or shadow each other and a first draft that read
 * them together produced records that could not be attributed to a case.
 *
 *   cc -O0 -o probe-smap-split probe-smap-split.c
 *   probe-smap-split FILE          # FILE is created and 4 pages are written
 *
 * Prints one line per case: the four columns and `Anonymous`, in kB.
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 4096UL

static const char *g_file;

/* Run `body` in a child and print the record of the mapping it reports. */
typedef void (*case_fn)(char **out_addr, int *out_kind);

enum kind {
    K_ANON_RW_WRITTEN,
    K_ANON_R_WRITTEN,
    K_FILE_PRIVATE_READ,
    K_FILE_PRIVATE_COW,
    K_FILE_SHARED_READ,
    K_FILE_SHARED_RW_UNTOUCHED,
    K_FILE_SHARED_RW_WRITTEN,
};

static const char *kind_name(int k)
{
    switch (k) {
    case K_ANON_RW_WRITTEN: return "anon MAP_PRIVATE rw, written";
    case K_ANON_R_WRITTEN: return "anon MAP_PRIVATE r, read-then-written?";
    case K_FILE_PRIVATE_READ: return "file MAP_PRIVATE r, read";
    case K_FILE_PRIVATE_COW: return "file MAP_PRIVATE rw, CoW write";
    case K_FILE_SHARED_READ: return "file MAP_SHARED r, read";
    case K_FILE_SHARED_RW_UNTOUCHED: return "file MAP_SHARED rw, no store";
    case K_FILE_SHARED_RW_WRITTEN: return "file MAP_SHARED rw, written";
    default: return "?";
    }
}

/* The `smaps` record starting at `want`, as the five numbers this asks about. */
static int record(unsigned long want, long *rss, long *sc, long *sd, long *pc,
                  long *pd, long *an)
{
    FILE *fp = fopen("/proc/self/smaps", "r");
    if (!fp) return -1;
    char line[512];
    int in = 0, seen = 0;
    *rss = *sc = *sd = *pc = *pd = *an = 0;
    while (fgets(line, sizeof line, fp)) {
        unsigned long s, e;
        if (sscanf(line, "%lx-%lx", &s, &e) == 2) {
            if (in) break; /* the record ended */
            in = (s == want);
            seen |= in;
            continue;
        }
        if (!in) continue;
        long v;
        if (sscanf(line, "Rss: %ld", &v) == 1) *rss = v;
        else if (sscanf(line, "Shared_Clean: %ld", &v) == 1) *sc = v;
        else if (sscanf(line, "Shared_Dirty: %ld", &v) == 1) *sd = v;
        else if (sscanf(line, "Private_Clean: %ld", &v) == 1) *pc = v;
        else if (sscanf(line, "Private_Dirty: %ld", &v) == 1) *pd = v;
        else if (sscanf(line, "Anonymous: %ld", &v) == 1) *an = v;
    }
    fclose(fp);
    return seen ? 0 : -1;
}

/* The child: make the mapping, touch it as the case says, read its record. */
static void one_case(int k)
{
    char *p = MAP_FAILED;
    switch (k) {
    case K_ANON_RW_WRITTEN:
        p = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p != MAP_FAILED) p[0] = 1;
        break;
    case K_ANON_R_WRITTEN:
        p = mmap(NULL, PAGE, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p != MAP_FAILED) { volatile char s = p[0]; (void)s; }
        break;
    case K_FILE_PRIVATE_READ: {
        int fd = open(g_file, O_RDONLY);
        p = mmap(NULL, PAGE, PROT_READ, MAP_PRIVATE, fd, 0);
        if (p != MAP_FAILED) { volatile char s = p[0]; (void)s; }
        break;
    }
    case K_FILE_PRIVATE_COW: {
        int fd = open(g_file, O_RDWR);
        p = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, PAGE);
        if (p != MAP_FAILED) { volatile char s = p[0]; (void)s; p[0] = 'A'; }
        break;
    }
    case K_FILE_SHARED_READ: {
        int fd = open(g_file, O_RDONLY);
        p = mmap(NULL, PAGE, PROT_READ, MAP_SHARED, fd, 0);
        if (p != MAP_FAILED) { volatile char s = p[0]; (void)s; }
        break;
    }
    case K_FILE_SHARED_RW_UNTOUCHED: {
        int fd = open(g_file, O_RDWR);
        p = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 2 * PAGE);
        break;
    }
    case K_FILE_SHARED_RW_WRITTEN: {
        int fd = open(g_file, O_RDWR);
        p = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 3 * PAGE);
        if (p != MAP_FAILED) { volatile char s = p[0]; (void)s; p[0] = 'B'; }
        break;
    }
    }
    if (p == MAP_FAILED) {
        printf("%-34s (mmap failed)\n", kind_name(k));
        fflush(stdout);
        _exit(0);
    }
    long rss, sc, sd, pc, pd, an;
    if (record((unsigned long)p, &rss, &sc, &sd, &pc, &pd, &an) != 0) {
        printf("%-34s (no record at %p)\n", kind_name(k), (void *)p);
        fflush(stdout);
        _exit(0);
    }
    printf("%-34s rss=%ld Shared_Clean=%ld Shared_Dirty=%ld Private_Clean=%ld Private_Dirty=%ld Anonymous=%ld\n",
           kind_name(k), rss, sc, sd, pc, pd, an);
    fflush(stdout);
    _exit(0);
}

int main(int argc, char **argv)
{
    if (argc < 2) {
        fprintf(stderr, "usage: %s FILE\n", argv[0]);
        return 2;
    }
    g_file = argv[1];
    /* A fresh file whose pages are clean in the cache: write, then fsync, then
     * drop it from the cache with fadvise so a read really comes off the
     * device - the dirty/clean split below is about the page cache's state,
     * and a file this probe just wrote is dirty by construction. */
    int fd = open(g_file, O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) { perror("open"); return 1; }
    char page[PAGE];
    memset(page, 'k', sizeof page);
    for (int i = 0; i < 4; i++)
        if (write(fd, page, sizeof page) != (ssize_t)sizeof page) return 1;
    fsync(fd);
    posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
    close(fd);

    printf("=== probe-smap-split, file %s\n", g_file);
    for (int k = 0; k <= K_FILE_SHARED_RW_WRITTEN; k++) {
        pid_t child = fork();
        if (child == 0) one_case(k);
        int status = 0;
        waitpid(child, &status, 0);
    }
    return 0;
}
