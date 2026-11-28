// What `/proc/<pid>/smaps` answers, measured on a current host before any of
// it is built here (AGENTS.md's first rule).
//
// The file this pins is a *format*, so the probe measures three things and
// prints each verbatim:
//
//   1. the whole file for one process whose mappings cover every shape this
//      kernel can make - private anon (touched and untouched), shared anon, a
//      private file mapping, a shared memfd mapping, the heap, a PROT_NONE
//      reservation, a locked range, and the image itself - so each field's
//      value can be read off the shape that produces it;
//   2. the header line of every smaps record beside the same mapping's
//      `/proc/<pid>/maps` line, because the pin is "the header *is* the maps
//      line" and that is a claim about two files agreeing;
//   3. every `VmFlags` word this host emits, with the mapping that emitted it,
//      because the vocabulary is what the second half of the file is.
//
// It also dumps `numa_maps` and `smaps_rollup` for the same pid: they are the
// other two siblings of `maps`, and whether this kernel should serve them is a
// question about their format rather than about their existence.
//
// Build: cc -O0 -Wall -o probe_smaps probe_smaps.c
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static void dump(const char *path) {
    FILE *f = fopen(path, "r");
    if (!f) {
        perror(path);
        return;
    }
    char buf[4096];
    size_t n;
    while ((n = fread(buf, 1, sizeof buf, f)) > 0) fwrite(buf, 1, n, stdout);
    fclose(f);
}

static void lines_of(const char *path) {
    FILE *f = fopen(path, "r");
    if (!f) {
        perror(path);
        return;
    }
    char buf[4096];
    while (fgets(buf, sizeof buf, f)) fputs(buf, stdout);
    fclose(f);
}

int main(void) {
    printf("== host: "); fflush(stdout);
    system("uname -r");
    printf("sizeof(page)=%ld\n\n", sysconf(_SC_PAGESIZE));

    pid_t child = fork();
    if (child == 0) {
        // private anon, only the first page touched: Size 8 kB, Rss 4 kB
        char *priv = mmap(NULL, 8192, PROT_READ | PROT_WRITE,
                          MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        priv[0] = 1;
        // a PROT_NONE reservation: mapped, nothing resident
        void *guard = mmap(NULL, 8192, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        // shared anon, one page touched
        char *sh = mmap(NULL, 8192, PROT_READ | PROT_WRITE,
                        MAP_SHARED | MAP_ANONYMOUS, -1, 0);
        sh[0] = 2;
        // a private file mapping of this very binary, read-only
        int fd = open("/proc/self/exe", O_RDONLY);
        void *file = fd >= 0 ? mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, fd, 0)
                             : MAP_FAILED;
        // a shared memfd, written
        int mfd = memfd_create("smaps-probe", 0);
        ftruncate(mfd, 8192);
        char *mem = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, mfd, 0);
        if (mem != MAP_FAILED) mem[0] = 3;
        // the heap
        char *heap = malloc(4096 * 3);
        if (heap) heap[0] = 4;
        // a locked private anon range, both pages touched
        char *locked = mmap(NULL, 8192, PROT_READ | PROT_WRITE,
                            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        locked[0] = 5;
        locked[4096] = 6;
        mlock(locked, 8192);
        // how the three addresses look to a parser
        fprintf(stderr, "priv=%p guard=%p sh=%p file=%p mem=%p heap=%p locked=%p\n",
                priv, guard, sh, file, mem, (void *)heap, locked);
        pause();
        _exit(0);
    }

    char path[128];
    sleep(1); // let the child reach the pause
    snprintf(path, sizeof path, "/proc/%d/smaps", child);
    printf("=== /proc/%d/smaps ===\n", child);
    dump(path);
    snprintf(path, sizeof path, "/proc/%d/smaps_rollup", child);
    printf("\n=== /proc/%d/smaps_rollup ===\n", child);
    dump(path);
    snprintf(path, sizeof path, "/proc/%d/numa_maps", child);
    printf("\n=== /proc/%d/numa_maps ===\n", child);
    dump(path);
    // The two files must agree line for line on the header.
    snprintf(path, sizeof path, "/proc/%d/maps", child);
    printf("\n=== /proc/%d/maps (headers) ===\n", child);
    lines_of(path);
    kill(child, SIGKILL);
    waitpid(child, NULL, 0);
    return 0;
}
