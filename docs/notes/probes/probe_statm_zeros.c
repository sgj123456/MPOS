/*
 * probe_statm_zeros.c - what does Linux answer in `statm`'s field 5 (`lib`)
 * and field 7 (`dt`, the dirty-pages slot) once a process actually touches
 * memory of every kind a private address space has?
 *
 * A zero in those fields can be either of two things, and the file itself
 * cannot say which: a book Linux prints as a literal zero, or a book this
 * probe's kernel did not count. The program measures the first by moving
 * every other field and watching 5 and 7 stay put:
 *   - a 16 MiB private anonymous mapping, untouched and then touched;
 *   - a 1 MiB private file mapping of /bin/sh, untouched and then faulted
 *     through its first byte (file text pages);
 *   - a 1 MiB shared anonymous mapping, written;
 *   - a 64 MiB MAP_POPULATE private mapping, touched (page-table-heavy).
 *
 * Measured on a current host (Linux 7.2.14):
 *
 *   baseline               706 408 384 1 0 52 0
 *   anon-mapped           4836 458 432 1 0 4182 0
 *   anon-touched          4836 4554 432 1 0 4182 0
 *   file-mapped           5092 4554 432 1 0 4182 0
 *   file-touched          5092 4570 448 1 0 4182 0
 *   shared-touched        5348 4826 704 1 0 4182 0
 *   large-touched        21732 21210 704 1 0 20566 0
 *
 * Columns are `statm`'s seven fields; fields 1-4 and 6 move with the memory
 * the program makes, while 5 and 7 are `0` in every state. Ten pages of a
 * private file mapping are not a "library" here, and a freshly written page
 * is not counted dirty by `task_statm`: Linux's `proc_pid_statm` prints the
 * two slots as literal zeros. The mpos pin built on this reading is
 * `user/tests/src/bin/proc/t-statm.rs`'s "lib and the dirty-page slot are
 * Linux's own zeros".
 *
 * Build and run (no arguments):
 *   cc -O0 -o probe_statm_zeros probe_statm_zeros.c && ./probe_statm_zeros
 */
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

static void statm(const char *tag) {
    char buf[256];
    int fd = open("/proc/self/statm", O_RDONLY);
    ssize_t n;
    if (fd < 0) {
        perror("open /proc/self/statm");
        exit(1);
    }
    n = read(fd, buf, sizeof buf - 1);
    close(fd);
    if (n < 0) {
        perror("read /proc/self/statm");
        exit(1);
    }
    buf[n] = 0;
    printf("%-22s %s", tag, buf);
    fflush(stdout);
}

int main(void) {
    statm("baseline");

    size_t bytes = 16u << 20;
    char *anon = mmap(NULL, bytes, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (anon == MAP_FAILED) {
        perror("mmap anon");
        return 1;
    }
    statm("anon-mapped");
    memset(anon, 0x5a, bytes);
    statm("anon-touched");

    int fd = open("/bin/sh", O_RDONLY);
    if (fd >= 0) {
        void *file = mmap(NULL, 1u << 20, PROT_READ | PROT_EXEC, MAP_PRIVATE, fd, 0);
        statm("file-mapped");
        if (file != MAP_FAILED) {
            volatile char c = ((volatile char *)file)[0];
            (void)c;
            statm("file-touched");
        }
        close(fd);
    }

    char *shared = mmap(NULL, 1u << 20, PROT_READ | PROT_WRITE,
                        MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    if (shared != MAP_FAILED) {
        memset(shared, 0x33, 1u << 20);
        statm("shared-touched");
    }

    char *large = mmap(NULL, 64u << 20, PROT_READ | PROT_WRITE,
                       MAP_PRIVATE | MAP_ANONYMOUS | MAP_POPULATE, -1, 0);
    if (large != MAP_FAILED) {
        memset(large, 0x11, 64u << 20);
        statm("large-touched");
    }
    return 0;
}