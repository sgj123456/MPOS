/*
 * What do Linux's per-page books say, and when?
 *
 * Three questions this kernel answers with a constant, measured on a real
 * machine before any code moves:
 *
 *   1. `majflt` (stat field 12, `ru_majflt`): does a fault on a *file* page
 *      cost a major fault, and does that depend on whether the page cache
 *      already held the page? (docs/BUGS.md BUG-005 - this kernel has no page
 *      cache, so every file-page fill is a device read and the honest book is
 *      "every one is major".)
 *   2. `statm`'s field 7, `dirty`: does it move when a process writes pages it
 *      already mapped, and does it move for a *file* mapping?
 *   3. soft-dirty: after `/proc/self/clear_refs` is written with `4`, does a
 *      `pagemap` word lose bit 55, and does a later write put it back?
 *
 *   cc -O0 -o probe-page-books probe-page-books.c
 *   ./probe-page-books            # reads and writes only its own files
 *
 * Needs: a writable directory (the probe makes a file in `$TMPDIR`, then
 * unlinks it), and nothing else. The cold-cache half tries to drop the cache
 * through `/proc/sys/vm/drop_caches`; without privilege it says so and skips -
 * the warm reading is still a measurement, and the pair is what says whether
 * the cache decides `majflt`.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#define PAGE 4096UL

/* Field `n` (1-based, as `proc(5)` numbers them) of /proc/self/stat. The
 * split starts after the **last** `)` because the comm field may hold spaces. */
static long stat_field(int n)
{
    FILE *f = fopen("/proc/self/stat", "r");
    if (!f) return -1;
    char buf[4096];
    if (!fgets(buf, sizeof buf, f)) {
        fclose(f);
        return -1;
    }
    fclose(f);
    char *p = strrchr(buf, ')');
    if (!p) return -1;
    p++;
    /* p now points at " state ..."; field 3 is the state letter, so field n is
     * the (n - 2)-th token starting at p. */
    char *save = NULL;
    char *tok = strtok_r(p, " ", &save);
    int idx = 3;
    while (tok) {
        if (idx == n) return atol(tok);
        tok = strtok_r(NULL, " ", &save);
        idx++;
    }
    return -1;
}

/* statm's seven fields: total resident shared text library data dirty. */
static void statm_fields(long out[7])
{
    for (int i = 0; i < 7; i++) out[i] = -1;
    FILE *f = fopen("/proc/self/statm", "r");
    if (!f) return;
    long v[7];
    if (fscanf(f, "%ld %ld %ld %ld %ld %ld %ld", &v[0], &v[1], &v[2], &v[3],
               &v[4], &v[5], &v[6]) == 7) {
        for (int i = 0; i < 7; i++) out[i] = v[i];
    }
    fclose(f);
}

static int drop_caches(void)
{
    FILE *f = fopen("/proc/sys/vm/drop_caches", "w");
    if (!f) return -1;
    fprintf(f, "3\n");
    fclose(f);
    return 0;
}

/* --- 1. majflt: a file page, warm and cold -------------------------------- */

static const char *make_file(size_t pages)
{
    static char path[256];
    const char *tmp = getenv("TMPDIR");
    if (!tmp) tmp = "/tmp";
    snprintf(path, sizeof path, "%s/probe-page-books.XXXXXX", tmp);
    int fd = mkstemp(path);
    if (fd < 0) return NULL;
    for (size_t i = 0; i < pages; i++) {
        char page[PAGE];
        memset(page, (int)('a' + (i % 26)), sizeof page);
        if (write(fd, page, PAGE) != (ssize_t)PAGE) {
            close(fd);
            unlink(path);
            return NULL;
        }
    }
    fsync(fd);
    close(fd);
    return path;
}

static void majflt_on_a_file(const char *path)
{
    long before_maj = stat_field(12), before_min = stat_field(10);
    int fd = open(path, O_RDWR);
    if (fd < 0) {
        printf("=== MAJFLT: open failed %d\n", errno);
        return;
    }
    long size = 4L * PAGE;
    char *p = mmap(NULL, (size_t)size, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    if (p == MAP_FAILED) {
        printf("=== MAJFLT: mmap failed %d\n", errno);
        close(fd);
        return;
    }
    /* Touch only the first page: the rest stay untouched so a second pass can
     * fault a page that the first pass already brought in. */
    volatile char sink = p[0];
    (void)sink;
    long after_maj = stat_field(12), after_min = stat_field(10);
    printf("=== MAJFLT: warm-cache read of 1 file page: majflt %ld->%ld, minflt %ld->%ld\n",
           before_maj, after_maj, before_min, after_min);

    /* Write it: a private file page that a write fault copies. */
    p[0] = 'Z';
    long after_maj2 = stat_field(12), after_min2 = stat_field(10);
    printf("=== MAJFLT: private write of that page: majflt %ld->%ld, minflt %ld->%ld\n",
           after_maj, after_maj2, after_min, after_min2);
    munmap(p, (size_t)size);
    close(fd);

    /* The cold half: the same file again, after the cache is dropped. */
    before_maj = stat_field(12);
    before_min = stat_field(10);
    if (drop_caches() != 0) {
        printf("=== MAJFLT: cannot drop caches (errno %d); the cold half is skipped\n", errno);
        return;
    }
    fd = open(path, O_RDONLY);
    if (fd < 0) return;
    p = mmap(NULL, PAGE, PROT_READ, MAP_PRIVATE, fd, 0);
    if (p != MAP_FAILED) {
        sink = p[0];
        (void)sink;
        long now_maj = stat_field(12), now_min = stat_field(10);
        printf("=== MAJFLT: cold-cache read of 1 file page: majflt %ld->%ld, minflt %ld->%ld\n",
               before_maj, now_maj, before_min, now_min);
        munmap(p, PAGE);
    }
    close(fd);
}

/* --- 2. statm dirty ------------------------------------------------------- */

static void statm_dirty(void)
{
    long before[7], after[7];
    statm_fields(before);
    size_t pages = 16;
    char *p = mmap(NULL, pages * PAGE, PROT_READ | PROT_WRITE,
                   MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) {
        printf("=== STATM: mmap failed %d\n", errno);
        return;
    }
    for (size_t i = 0; i < pages; i++) p[i * PAGE] = 1;
    statm_fields(after);
    printf("=== STATM: touching %zu anon pages: resident %ld->%ld, data %ld->%ld, dirty %ld->%ld\n",
           pages, before[1], after[1], before[5], after[5], before[6], after[6]);
    munmap(p, pages * PAGE);
    statm_fields(after);
    printf("=== STATM: after munmap: resident %ld, dirty %ld\n", after[1], after[6]);

    /* The other candidate: a *file* page written through a shared mapping. If
     * `dirty` means anything, it means this - the page the page cache now has
     * to write back. */
    const char *path = make_file(4);
    if (!path) return;
    int fd = open(path, O_RDWR);
    if (fd < 0) return;
    long fbefore[7], fafter[7];
    statm_fields(fbefore);
    char *q = mmap(NULL, 4L * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (q != MAP_FAILED) {
        q[0] = 'Q';
        fsync(fd);
        statm_fields(fafter);
        printf("=== STATM: a written shared file page: resident %ld->%ld, dirty %ld->%ld\n",
               fbefore[1], fafter[1], fbefore[6], fafter[6]);
        munmap(q, 4L * PAGE);
    }
    close(fd);
    unlink(path);
}

/* --- 3. soft-dirty -------------------------------------------------------- */

static unsigned long long pagemap_word(void *address)
{
    int fd = open("/proc/self/pagemap", O_RDONLY);
    if (fd < 0) return 0;
    unsigned long long word = 0;
    off_t off = (off_t)((unsigned long)address / PAGE) * 8;
    if (pread(fd, &word, 8, off) != 8) word = 0;
    close(fd);
    return word;
}

static int clear_refs(int mode)
{
    int fd = open("/proc/self/clear_refs", O_WRONLY);
    if (fd < 0) return -1;
    char buf[8];
    int n = snprintf(buf, sizeof buf, "%d\n", mode);
    if (write(fd, buf, (size_t)n) != n) {
        int e = errno;
        close(fd);
        errno = e;
        return -1;
    }
    close(fd);
    return 0;
}

static void soft_dirty(void)
{
    char *p = mmap(NULL, PAGE, PROT_READ | PROT_WRITE,
                   MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) {
        printf("=== SOFTDIRTY: mmap failed %d\n", errno);
        return;
    }
    p[0] = 1; /* touch: the page is now present */
    unsigned long long w1 = pagemap_word(p);
    printf("=== SOFTDIRTY: after a write: word %016llx, soft-dirty %d\n",
           w1, (int)((w1 >> 55) & 1));
    if (clear_refs(4) != 0) {
        printf("=== SOFTDIRTY: clear_refs 4 refused (errno %d %s)\n", errno, strerror(errno));
        munmap(p, PAGE);
        return;
    }
    unsigned long long w2 = pagemap_word(p);
    printf("=== SOFTDIRTY: after clear_refs 4: word %016llx, soft-dirty %d\n",
           w2, (int)((w2 >> 55) & 1));
    /* A write after the clearing has to put the bit back: that is the whole
     * promise the bit makes to a dirty-tracking reader. */
    p[1] = 2;
    unsigned long long w3 = pagemap_word(p);
    printf("=== SOFTDIRTY: after a later write: word %016llx, soft-dirty %d\n",
           w3, (int)((w3 >> 55) & 1));
    /* A *read* must not. */
    volatile char sink = p[2];
    (void)sink;
    unsigned long long w4 = pagemap_word(p);
    printf("=== SOFTDIRTY: after a later read: word %016llx, soft-dirty %d\n",
           w4, (int)((w4 >> 55) & 1));
    munmap(p, PAGE);
}

int main(void)
{
    printf("=== probe-page-books\n");
    const char *path = make_file(4);
    if (path) {
        majflt_on_a_file(path);
        unlink(path);
    } else {
        printf("=== MAJFLT: no temporary file could be made\n");
    }
    statm_dirty();
    soft_dirty();
    return 0;
}
