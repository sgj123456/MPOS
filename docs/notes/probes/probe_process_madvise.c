// probe_process_madvise - the contract of `process_madvise(2)`, measured on the
// host before this kernel grows the door.
//
//   cc -O0 -g -o probe_process_madvise probe_process_madvise.c
//
// The fixture: a child that owns a four-page private anonymous mapping, writes
// a byte pattern into it, and reports the address up a pipe. The parent opens a
// pidfd for it and drives every question through `process_madvise`:
//
//   * which advice words are accepted at all, and which are EINVAL;
//   * the order of the refusals (flags, iovec, pidfd, task, advice, permission,
//     mm) as each argument is made bad on its own;
//   * what a successful call answers, with one and with several iovecs;
//   * what MADV_DONTNEED does to the target's pages (the child reads back and
//     reports), and whether the pidfd's O_NONBLOCK changes that answer;
//   * a zero-length iovec, a zero vlen, a huge vlen, a bad iov pointer, a NULL
//     iov, a bad target range, and the pidfd of a zombie and of the caller.
//
// Everything is printed as `name: rc/errno [detail]` so the transcript can be
// diffed against a guest run byte for byte.

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef SYS_process_madvise
#define SYS_process_madvise 440
#endif
#ifndef SYS_pidfd_open
#define SYS_pidfd_open 434
#endif

static int pidfd_open_(pid_t pid, unsigned flags) {
    return (int)syscall(SYS_pidfd_open, pid, flags);
}
static long process_madvise_(int pidfd, const struct iovec *iov, size_t vlen,
                             int advice, unsigned flags) {
    return syscall(SYS_process_madvise, pidfd, iov, vlen, advice, flags);
}

static const char *advice_name(int a) {
    switch (a) {
    case MADV_NORMAL: return "MADV_NORMAL(0)";
    case MADV_RANDOM: return "MADV_RANDOM(1)";
    case MADV_SEQUENTIAL: return "MADV_SEQUENTIAL(2)";
    case MADV_WILLNEED: return "MADV_WILLNEED(3)";
    case MADV_DONTNEED: return "MADV_DONTNEED(4)";
    case MADV_FREE: return "MADV_FREE(8)";
    case MADV_REMOVE: return "MADV_REMOVE(9)";
    case MADV_DONTFORK: return "MADV_DONTFORK(10)";
    case MADV_DOFORK: return "MADV_DOFORK(11)";
    case MADV_MERGEABLE: return "MADV_MERGEABLE(12)";
    case MADV_UNMERGEABLE: return "MADV_UNMERGEABLE(13)";
    case MADV_HUGEPAGE: return "MADV_HUGEPAGE(14)";
    case MADV_NOHUGEPAGE: return "MADV_NOHUGEPAGE(15)";
    case MADV_DONTDUMP: return "MADV_DONTDUMP(16)";
    case MADV_DODUMP: return "MADV_DODUMP(17)";
    case MADV_WIPEONFORK: return "MADV_WIPEONFORK(18)";
    case MADV_KEEPONFORK: return "MADV_KEEPONFORK(19)";
    case MADV_COLD: return "MADV_COLD(20)";
    case MADV_PAGEOUT: return "MADV_PAGEOUT(21)";
    case MADV_POPULATE_READ: return "MADV_POPULATE_READ(22)";
    case MADV_POPULATE_WRITE: return "MADV_POPULATE_WRITE(23)";
    case MADV_DONTNEED_LOCKED: return "MADV_DONTNEED_LOCKED(24)";
    case MADV_COLLAPSE: return "MADV_COLLAPSE(25)";
    default: return "?";
    }
}

static void show(const char *name, long rc) {
    if (rc < 0)
        printf("%-46s = -1 errno=%d (%s)\n", name, errno, strerror(errno));
    else
        printf("%-46s = %ld\n", name, rc);
}

// One command byte down, one answer struct up. `cmd` is 'r' (read the first 8
// bytes of the mapping and report them), 'q' (exit).
struct msg { int cmd; int pad; };
struct ans { unsigned char bytes[8]; };

int main(void) {
    int up[2], down[2];
    if (pipe(up) || pipe(down)) { perror("pipe"); return 1; }

    pid_t child = fork();
    if (child == 0) {
        close(up[0]); close(down[1]);
        size_t len = 4 * 4096;
        unsigned char *p = mmap(NULL, len, PROT_READ | PROT_WRITE,
                                MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED) _exit(10);
        memset(p, 0xAB, len);
        struct iovec report = { .iov_base = p, .iov_len = len };
        write(up[1], &report, sizeof(report));
        for (;;) {
            struct msg m;
            if (read(down[0], &m, sizeof(m)) != sizeof(m)) _exit(0);
            if (m.cmd == 'q') _exit(0);
            if (m.cmd == 'r') {
                struct ans a;
                memcpy(a.bytes, p, sizeof(a.bytes));
                write(up[1], &a, sizeof(a));
            }
        }
    }
    close(up[1]); close(down[0]);

    struct iovec region;
    if (read(up[0], &region, sizeof(region)) != sizeof(region)) {
        fprintf(stderr, "child never reported\n");
        return 1;
    }
    printf("child=%d base=%p len=%zu\n", child, region.iov_base, region.iov_len);

    int pfd = pidfd_open_(child, 0);
    printf("pidfd_open              = %d\n", pfd);

    // ---- 1. which advice words are accepted ------------------------------
    static const int advices[] = {
        MADV_NORMAL, MADV_RANDOM, MADV_SEQUENTIAL, MADV_WILLNEED, MADV_DONTNEED,
        MADV_FREE, MADV_REMOVE, MADV_DONTFORK, MADV_DOFORK, MADV_MERGEABLE,
        MADV_UNMERGEABLE, MADV_HUGEPAGE, MADV_NOHUGEPAGE, MADV_DONTDUMP,
        MADV_DODUMP, MADV_WIPEONFORK, MADV_KEEPONFORK, MADV_COLD, MADV_PAGEOUT,
        MADV_POPULATE_READ, MADV_POPULATE_WRITE, MADV_DONTNEED_LOCKED,
        MADV_COLLAPSE, 99, -1,
    };
    for (size_t i = 0; i < sizeof(advices) / sizeof(advices[0]); i++) {
        struct iovec one = { .iov_base = region.iov_base, .iov_len = region.iov_len };
        errno = 0;
        long rc = process_madvise_(pfd, &one, 1, advices[i], 0);
        char name[80];
        snprintf(name, sizeof(name), "advice %s", advice_name(advices[i]));
        show(name, rc);
    }

    // ---- 2. the refusal order, one bad thing at a time -------------------
    {
        struct iovec one = { .iov_base = region.iov_base, .iov_len = 4096 };
        errno = 0; show("flags=1", process_madvise_(pfd, &one, 1, MADV_DONTNEED, 1));
        errno = 0; show("flags=1 beside pidfd=-1", process_madvise_(-1, &one, 1, MADV_DONTNEED, 1));
        errno = 0; show("pidfd=-1", process_madvise_(-1, &one, 1, MADV_DONTNEED, 0));
        errno = 0; show("pidfd=0 (stdin)", process_madvise_(0, &one, 1, MADV_DONTNEED, 0));
        errno = 0; show("pidfd=a regular fd", process_madvise_(up[0], &one, 1, MADV_DONTNEED, 0));
        errno = 0; show("iov=NULL vlen=1", process_madvise_(pfd, NULL, 1, MADV_DONTNEED, 0));
        errno = 0; show("iov=NULL vlen=0", process_madvise_(pfd, NULL, 0, MADV_DONTNEED, 0));
        errno = 0; show("iov=bogus ptr", process_madvise_(pfd, (void *)0x1, 1, MADV_DONTNEED, 0));
        errno = 0; show("vlen=0 with a real iov", process_madvise_(pfd, &one, 0, MADV_DONTNEED, 0));
        errno = 0; show("vlen=1025", process_madvise_(pfd, &one, 1025, MADV_DONTNEED, 0));
        errno = 0; show("vlen=1024", process_madvise_(pfd, &one, 1024, MADV_DONTNEED, 0));
        errno = 0; show("advice=99 with a bad pidfd", process_madvise_(-1, &one, 1, 99, 0));
        errno = 0; show("advice=99 with flags=1", process_madvise_(pfd, &one, 1, 99, 1));
    }

    // ---- 3. a zero-length iovec and a bad target range -------------------
    {
        struct iovec zero = { .iov_base = region.iov_base, .iov_len = 0 };
        errno = 0; show("one zero-length iovec, DONTNEED", process_madvise_(pfd, &zero, 1, MADV_DONTNEED, 0));
        errno = 0; show("one zero-length iovec, COLD", process_madvise_(pfd, &zero, 1, MADV_COLD, 0));

        struct iovec bad = { .iov_base = (void *)0x1000, .iov_len = 4096 };
        errno = 0; show("an unmapped target range", process_madvise_(pfd, &bad, 1, MADV_DONTNEED, 0));
        struct iovec wild = { .iov_base = (void *)0x7ffffffff000ULL, .iov_len = 4096 };
        errno = 0; show("a target range past the space", process_madvise_(pfd, &wild, 1, MADV_DONTNEED, 0));
    }

    // ---- 4. the return value across several iovecs -----------------------
    {
        struct iovec many[3] = {
            { .iov_base = region.iov_base, .iov_len = 4096 },
            { .iov_base = (char *)region.iov_base + 8192, .iov_len = 4096 },
            { .iov_base = (char *)region.iov_base + 4096, .iov_len = 4096 },
        };
        errno = 0; show("three iovecs, COLD (sum 12288)", process_madvise_(pfd, many, 3, MADV_COLD, 0));
        errno = 0; show("three iovecs, empty ones interleaved", process_madvise_(pfd, many, 2, MADV_COLD, 0));
    }

    // ---- 5. does MADV_DONTNEED actually drop the target's pages? ---------
    // The child wrote 0xAB everywhere. After a private-anonymous DONTNEED the
    // page comes back zero-filled on Linux.
    {
        struct msg m = { .cmd = 'r', .pad = 0 };
        struct ans a;
        // before
        write(down[1], &m, sizeof(m));
        if (read(up[0], &a, sizeof(a)) != sizeof(a)) return 1;
        printf("first 8 before            = %02x %02x %02x %02x %02x %02x %02x %02x\n",
               a.bytes[0], a.bytes[1], a.bytes[2], a.bytes[3],
               a.bytes[4], a.bytes[5], a.bytes[6], a.bytes[7]);

        struct iovec one = { .iov_base = region.iov_base, .iov_len = 4096 };
        errno = 0;
        long rc = process_madvise_(pfd, &one, 1, MADV_DONTNEED, 0);
        show("DONTNEED one page (blocking pidfd)", rc);

        write(down[1], &m, sizeof(m));
        if (read(up[0], &a, sizeof(a)) != sizeof(a)) return 1;
        printf("first 8 after             = %02x %02x %02x %02x %02x %02x %02x %02x\n",
               a.bytes[0], a.bytes[1], a.bytes[2], a.bytes[3],
               a.bytes[4], a.bytes[5], a.bytes[6], a.bytes[7]);
    }

    // ---- 6. a non-blocking pidfd and MADV_DONTNEED -----------------------
    {
        int npfd = pidfd_open_(child, O_NONBLOCK);
        printf("pidfd_open(O_NONBLOCK)    = %d\n", npfd);
        struct iovec one = { .iov_base = region.iov_base, .iov_len = 4096 };
        errno = 0; show("DONTNEED on a non-blocking pidfd", process_madvise_(npfd, &one, 1, MADV_DONTNEED, 0));
        errno = 0; show("COLD on a non-blocking pidfd", process_madvise_(npfd, &one, 1, MADV_COLD, 0));
        close(npfd);
    }

    // ---- 7. the caller's own pidfd, and a zombie's ------------------------
    {
        int self = pidfd_open_(getpid(), 0);
        struct iovec one = { .iov_base = region.iov_base, .iov_len = 4096 };
        errno = 0; show("the caller's own pidfd", process_madvise_(self, &one, 1, MADV_COLD, 0));
        close(self);
    }
    {
        struct iovec one = { .iov_base = region.iov_base, .iov_len = 4096 };
        // ask the child to exit, then wait for it to become a zombie without
        // reaping (WNOWAIT), so the pidfd names a zombie.
        struct msg m = { .cmd = 'q', .pad = 0 };
        write(down[1], &m, sizeof(m));
        siginfo_t info;
        waitid(P_PID, child, &info, WEXITED | WNOWAIT);
        errno = 0; show("a zombie's pidfd", process_madvise_(pfd, &one, 1, MADV_DONTNEED, 0));
        waitpid(child, NULL, 0);
        errno = 0; show("a reaped process's pidfd", process_madvise_(pfd, &one, 1, MADV_DONTNEED, 0));
    }

    close(pfd);
    close(up[0]); close(down[1]);
    return 0;
}