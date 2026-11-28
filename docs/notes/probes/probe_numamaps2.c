// The second `numa_maps` probe: the question the first one could not settle.
//
// Which of `dirty=` and `mapped=` a file mapping carries, and when. The first
// probe showed a read-only mapping printing `mapped=4` and a written one
// printing `dirty=4`, which is either about dirtiness or about the mapping
// being writable, and only a mapping that is *writable but never written* can
// tell those apart. It also settles three more:
//
//   * whether the `file=` name is printed for a mapping with no resident page
//     at all (an untouched file mapping), which is the one case where this
//     kernel's answer and Linux's could differ silently;
//   * whether *reading* an anonymous page gathers one (Linux's read fault
//     hands out the shared zero page, which is not a page it counts);
//   * the exact bytes of a line - whether `default` is followed by anything
//     when there are no fields, and whether the line ends in a space.
//
// Every shape is fenced by `PROT_NONE` pages so no two of them merge.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#define PAGE 4096

struct shape {
    const char *label;
    void *addr;
    int printed;
};
static struct shape shapes[32];
static int n_shapes = 0;
static const char *dir = "/home/mp/mpos/.workbuddy";

static void note(const char *label, void *addr) {
    shapes[n_shapes].label = label;
    shapes[n_shapes].addr = addr;
    shapes[n_shapes].printed = 0;
    n_shapes++;
}

static void *map_guarded(size_t bytes, int prot, int flags, int fd) {
    mmap(NULL, PAGE, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    void *p = mmap(NULL, bytes, prot, flags, fd, 0);
    if (p == MAP_FAILED) {
        perror("mmap");
        exit(1);
    }
    mmap(NULL, PAGE, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    return p;
}

static int make_file(const char *name, int bytes) {
    char path[512];
    snprintf(path, sizeof path, "%s/%s", dir, name);
    int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0600);
    if (fd < 0) {
        perror("open");
        exit(1);
    }
    char *buf = calloc(1, bytes);
    memset(buf, 'x', bytes);
    if (write(fd, buf, bytes) != bytes) perror("write");
    free(buf);
    fsync(fd);
    return fd;
}

int main(void) {
    // 1 — private anon, one page written
    char *a = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1);
    a[0] = 1;
    note("1", a);

    // 2 — private anon, one page READ, never written
    char *b = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1);
    volatile char s1 = b[0];
    (void)s1;
    note("2", b);

    // 3 — private anon, never touched
    char *c = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1);
    note("3", c);

    // 4 — shared file, read-only, one page read
    int fd4 = make_file("pn2_4.bin", 4 * PAGE);
    char *d4 = map_guarded(4 * PAGE, PROT_READ, MAP_SHARED, fd4);
    volatile char s4 = d4[0];
    (void)s4;
    note("4", d4);

    // 5 — shared file, WRITABLE BUT NEVER WRITTEN, one page read
    int fd5 = make_file("pn2_5.bin", 4 * PAGE);
    char *d5 = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd5);
    volatile char s5 = d5[0];
    (void)s5;
    note("5", d5);

    // 6 — shared file, writable, one page written
    int fd6 = make_file("pn2_6.bin", 4 * PAGE);
    char *d6 = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd6);
    d6[0] = 1;
    note("6", d6);

    // 7 — private file, read-only, one page read
    int fd7 = make_file("pn2_7.bin", 4 * PAGE);
    char *d7 = map_guarded(4 * PAGE, PROT_READ, MAP_PRIVATE, fd7);
    volatile char s7 = d7[0];
    (void)s7;
    note("7", d7);

    // 8 — private file, writable, one page written (COW)
    int fd8 = make_file("pn2_8.bin", 4 * PAGE);
    char *d8 = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd8);
    d8[0] = 1;
    note("8", d8);

    // 9 — memfd, shared, one page written
    int mfd = memfd_create("t-numa2", 0);
    if (mfd >= 0) {
        ftruncate(mfd, 4 * PAGE);
        char *d9 = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, mfd);
        d9[0] = 1;
        note("9", d9);
    }

    // 10 — shared file, NEVER TOUCHED: is the name printed with no counts?
    int fd10 = make_file("pn2_10.bin", 4 * PAGE);
    char *d10 = map_guarded(4 * PAGE, PROT_READ, MAP_SHARED, fd10);
    note("10", d10);

    // 11 — private file, never touched, writable
    int fd11 = make_file("pn2_11.bin", 4 * PAGE);
    char *d11 = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd11);
    note("11", d11);

    printf("== maps (the shapes) ==\n");
    {
        FILE *f = fopen("/proc/self/maps", "r");
        char buf[8192];
        while (fgets(buf, sizeof buf, f)) {
            if (!strchr(buf, ' ')) continue;
            unsigned long start = strtoul(buf, NULL, 16);
            char *nl = strchr(buf, '\n');
            if (nl) *nl = 0;
            for (int i = 0; i < n_shapes; i++)
                if ((unsigned long)shapes[i].addr == start)
                    printf("  %-3s %s\n", shapes[i].label, buf);
        }
        fclose(f);
    }

    printf("== numa_maps (the shapes) ==\n");
    {
        FILE *f = fopen("/proc/self/numa_maps", "r");
        char buf[8192];
        while (fgets(buf, sizeof buf, f)) {
            if (!strchr(buf, ' ')) continue;
            unsigned long start = strtoul(buf, NULL, 16);
            char *nl = strchr(buf, '\n');
            if (nl) *nl = 0;
            for (int i = 0; i < n_shapes; i++)
                if ((unsigned long)shapes[i].addr == start) {
                    printf("  %-3s [%s]\n", shapes[i].label, buf);
                    shapes[i].printed = 1;
                }
        }
        fclose(f);
    }
    printf("== shapes with no line at all ==\n");
    for (int i = 0; i < n_shapes; i++)
        if (!shapes[i].printed)
            printf("  %-3s %p  <absent>\n", shapes[i].label, shapes[i].addr);

    // The exact bytes of one line, so no invisible trailing space is invented.
    printf("== one line, byte for byte ==\n");
    {
        FILE *f = fopen("/proc/self/numa_maps", "r");
        char buf[8192];
        while (fgets(buf, sizeof buf, f)) {
            unsigned long start = strtoul(buf, NULL, 16);
            if (start == (unsigned long)a) {
                printf("  ");
                for (char *p = buf; *p && *p != '\n'; p++) {
                    if (*p == ' ') printf("_");
                    else printf("%c", *p);
                }
                printf("  (len %zu)\n", strlen(buf) - 1);
            }
        }
        fclose(f);
    }
    printf("== heap and stack ==\n");
    {
        FILE *f = fopen("/proc/self/numa_maps", "r");
        char buf[8192];
        while (fgets(buf, sizeof buf, f)) {
            char *nl = strchr(buf, '\n');
            if (nl) *nl = 0;
            if (strstr(buf, " heap") || strstr(buf, " stack")) printf("  %s\n", buf);
        }
        fclose(f);
    }
    return 0;
}
