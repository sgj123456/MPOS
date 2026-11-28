// The two spellings of `smaps`' accounting that `/proc/<pid>` also carries,
// measured before either is written here (AGENTS.md's first rule: measure
// before designing).
//
//   /proc/<pid>/numa_maps      one line per mapping: the policy, the name, and
//                              the per-node page counts (one node here: N0=)
//   /proc/<pid>/smaps_rollup   one record for the whole address space
//
// Two things the first draft of this probe got wrong, and both are worth the
// ink they cost:
//
//   * /tmp is **tmpfs** here, so every "file" mapping made there is a shmem
//     mapping whose folios are dirty from the moment the probe wrote them -
//     `dirty=N` said 4 for a read-only mapping and meant nothing. The files
//     are on ext4 now.
//   * adjacent anonymous mappings **merge**, so two shapes became one VMA and
//     one of them looked absent. Every shape gets a `PROT_NONE` guard page on
//     each side now, and the `maps` line beside every answer proves it.
//
// Scenarios:
//   A  private anon, one of four pages written
//   B  private anon, one page read, never written
//   C  private anon, never touched
//   D  private file (ext4), one page read
//   E  private file (ext4), one page written   (COW: anon or dirty?)
//   F  shared file (ext4), one page written
//   G  shared file (ext4), one page read only
//   H  memfd, shared, one page written
//   I  shared file whose name carries spaces
//   J  PROT_NONE, never touched
//   K  shared file, four pages written   (does mapmax/mapped appear?)
//   L  `smaps_rollup`: its header's bounds against `maps`' first and last line
//   M  `smaps_rollup`: the field list, and each number against the sum of the
//      same field over `smaps`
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

// One `PROT_NONE` page on each side, so the kernel cannot merge two shapes
// into one VMA (which is what made the first draft's A disappear).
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
    // Drop the page cache's dirty state for this file so the mapping's own
    // `dirty=` says something about the mapping.
    fsync(fd);
    return fd;
}

static void show(const char *what) {
    FILE *f = fopen(what, "r");
    if (!f) {
        printf("  (%s: %m)\n", what);
        return;
    }
    char buf[8192];
    // No `strchr(buf, '-')` test here: a `numa_maps` line carries no hyphen of
    // its own, so that test (borrowed from the `maps` reader above) kept every
    // line but the one whose path happened to contain a '-'.
    while (fgets(buf, sizeof buf, f)) {
        if (!strchr(buf, ' ')) continue;
        unsigned long start = strtoul(buf, NULL, 16);
        char *nl = strchr(buf, '\n');
        if (nl) *nl = 0;
        const char *label = "";
        for (int i = 0; i < n_shapes; i++)
            if ((unsigned long)shapes[i].addr == start) {
                label = shapes[i].label;
                shapes[i].printed = 1;
            }
        if (label[0]) printf("  %-3s %s\n", label, buf);
    }
    fclose(f);
}

int main(void) {
    // A — private anon, one page written
    char *a = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1);
    a[0] = 1;
    note("A", a);

    // B — private anon, one page read, never written
    char *b = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1);
    volatile char sink = b[0];
    (void)sink;
    note("B", b);

    // C — private anon, never touched
    char *c = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1);
    note("C", c);

    // D — private file, one page read
    int fdd = make_file("probe_numamaps_d.bin", 4 * PAGE);
    char *d = map_guarded(4 * PAGE, PROT_READ, MAP_PRIVATE, fdd);
    volatile char s2 = d[0];
    (void)s2;
    note("D", d);

    // E — private file, one page written
    int fde = make_file("probe_numamaps_e.bin", 4 * PAGE);
    char *e = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE, fde);
    e[0] = 1;
    note("E", e);

    // F — shared file, one page written
    int fdf = make_file("probe_numamaps_f.bin", 4 * PAGE);
    char *f = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fdf);
    f[0] = 1;
    note("F", f);

    // G — shared file, one page read only
    int fdg = make_file("probe_numamaps_g.bin", 4 * PAGE);
    char *g = map_guarded(4 * PAGE, PROT_READ, MAP_SHARED, fdg);
    volatile char s3 = g[0];
    (void)s3;
    note("G", g);

    // H — memfd, shared, one page written
    int mfd = memfd_create("t-numa", 0);
    if (mfd >= 0) {
        ftruncate(mfd, 4 * PAGE);
        char *h = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, mfd);
        h[0] = 1;
        note("H", h);
    }

    // I — shared file whose name carries spaces
    char spaced[512];
    snprintf(spaced, sizeof spaced, "%s/probe_numamaps a b.bin", dir);
    int fdi = open(spaced, O_RDWR | O_CREAT | O_TRUNC, 0600);
    char *fill = calloc(1, 4 * PAGE);
    memset(fill, 'y', 4 * PAGE);
    if (write(fdi, fill, 4 * PAGE) != 4 * PAGE) perror("write");
    free(fill);
    fsync(fdi);
    char *i = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fdi);
    i[0] = 1;
    note("I", i);

    // J — PROT_NONE, never touched
    void *j = map_guarded(4 * PAGE, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1);
    note("J", j);

    // K — shared file, all four pages written
    int fdk = make_file("probe_numamaps_k.bin", 4 * PAGE);
    char *k = map_guarded(4 * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fdk);
    k[0] = k[PAGE] = k[2 * PAGE] = k[3 * PAGE] = 1;
    note("K", k);

    printf("== maps (the shapes, so no merge is invisible) ==\n");
    show("/proc/self/maps");

    // The absence question belongs to `numa_maps` alone, and `maps` has just
    // answered for every shape, so the marks are cleared before it is asked.
    for (int q = 0; q < n_shapes; q++) shapes[q].printed = 0;
    printf("== numa_maps (the shapes) ==\n");
    show("/proc/self/numa_maps");

    printf("== numa_maps: shapes with no line at all ==\n");
    for (int i2 = 0; i2 < n_shapes; i2++)
        if (!shapes[i2].printed)
            printf("  %-3s %p  <absent>\n", shapes[i2].label, shapes[i2].addr);

    printf("== numa_maps: the heap's and the stack's own lines ==\n");
    {
        FILE *fp = fopen("/proc/self/numa_maps", "r");
        char buf[8192];
        while (fgets(buf, sizeof buf, fp)) {
            char *nl = strchr(buf, '\n');
            if (nl) *nl = 0;
            if (strstr(buf, " heap") || strstr(buf, " stack") || strstr(buf, "hugetlb"))
                printf("  %s\n", buf);
        }
        fclose(fp);
    }

    // L — the rollup's header bounds against `maps`' first and last line.
    printf("== maps (first and last) ==\n");
    {
        FILE *fp = fopen("/proc/self/maps", "r");
        char buf[4096], first[4096] = {0}, last[4096] = {0};
        while (fgets(buf, sizeof buf, fp)) {
            if (!first[0]) snprintf(first, sizeof first, "%s", buf);
            snprintf(last, sizeof last, "%s", buf);
        }
        fclose(fp);
        first[strcspn(first, "\n")] = 0;
        last[strcspn(last, "\n")] = 0;
        printf("  first: %s\n", first);
        printf("  last : %s\n", last);
    }

    // M — the rollup, verbatim, then the sums of the same fields over smaps.
    printf("== smaps_rollup (verbatim) ==\n");
    {
        FILE *fp = fopen("/proc/self/smaps_rollup", "r");
        char buf[4096];
        if (!fp)
            printf("  (absent: %m)\n");
        else {
            while (fgets(buf, sizeof buf, fp)) fputs(buf, stdout);
            fclose(fp);
        }
    }
    printf("== smaps: the sum of each field over every record ==\n");
    {
        FILE *fp = fopen("/proc/self/smaps", "r");
        char buf[4096];
        const char *names[] = {"Rss:", "Pss:", "Pss_Dirty:", "Pss_Anon:", "Pss_File:",
                               "Pss_Shmem:", "Shared_Clean:", "Shared_Dirty:",
                               "Private_Clean:", "Private_Dirty:", "Referenced:",
                               "Anonymous:", "Locked:", "Swap:"};
        int nnames = sizeof names / sizeof names[0];
        long sum[64] = {0};
        while (fgets(buf, sizeof buf, fp))
            for (int q = 0; q < nnames; q++)
                if (!strncmp(buf, names[q], strlen(names[q])))
                    sum[q] += atol(buf + strlen(names[q]));
        fclose(fp);
        for (int q = 0; q < nnames; q++) printf("  %-16s %ld\n", names[q], sum[q]);
    }
    printf("== status (VmRSS, the number a reader compares with) ==\n");
    {
        FILE *fp = fopen("/proc/self/status", "r");
        char buf[4096];
        while (fgets(buf, sizeof buf, fp))
            if (!strncmp(buf, "VmRSS", 5) || !strncmp(buf, "VmSize", 6)) fputs(buf, stdout);
        fclose(fp);
    }
    return 0;
}
