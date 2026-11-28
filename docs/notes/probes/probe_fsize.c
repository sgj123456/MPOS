// probe_fsize.c - the two calls that change a file's size, asked of a zoo of
// descriptors on a real Linux host.
//
// `ftruncate(2)` and `fallocate(2)` both mean "this descriptor's file changes
// size", and the question of *which descriptors* are refused - and with which
// errno - is the whole of what mpos's handlers get wrong. Every call goes
// through syscall(2) so no libc's rewrite can be mistaken for the kernel's.
//
// Build: gcc -O0 -Wall -o /tmp/probe_fsize .workbuddy/probe_fsize.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/types.h>
#include <unistd.h>

static void row(const char *label, int fd, int open_errno) {
    if (fd < 0) {
        printf("%-38s open/creation failed: errno=%d (%s)\n", label, open_errno, strerror(open_errno));
        return;
    }
    errno = 0;
    long t = syscall(SYS_ftruncate, fd, 4);
    int te = errno;
    errno = 0;
    long a = syscall(SYS_fallocate, fd, 0, 0, 1);
    int ae = errno;
    printf("%-38s ftruncate=%4ld (errno %2d %-22s) fallocate=%4ld (errno %2d %s)\n", label, t, te,
           strerror(te), a, ae, strerror(ae));
}

static int openat_raw(const char *path, long flags) {
    errno = 0;
    return (int)syscall(SYS_openat, AT_FDCWD, path, flags, 0644);
}

int main(void) {
    char path[] = "/tmp/probe_fsizeXXXXXX";
    int tmpfd = mkstemp(path);
    if (tmpfd < 0) { perror("mkstemp"); return 1; }
    close(tmpfd);
    syscall(SYS_unlinkat, AT_FDCWD, path, 0);
    FILE *f = fopen(path, "w+");
    fputs("hello", f);
    fclose(f);

    printf("== a regular file, as the control ==\n");
    row("open(file, O_RDWR)", openat_raw(path, O_RDWR), errno);

    printf("\n== a pipe, both ends ==\n");
    int p[2];
    if (syscall(SYS_pipe2, p, 0) == 0) {
        row("pipe() read end", p[0], 0);
        row("pipe() write end", p[1], 0);
    }

    printf("\n== sockets ==\n");
    int s[2];
    if (syscall(SYS_socketpair, AF_UNIX, SOCK_STREAM, 0, s) == 0) {
        row("socketpair() end", s[0], 0);
    }
    row("socket(AF_INET, SOCK_STREAM)", (int)syscall(SYS_socket, AF_INET, SOCK_STREAM, 0), errno);

    printf("\n== the anon-inode doors ==\n");
    row("eventfd(0, 0)", (int)syscall(SYS_eventfd2, 0, 0), errno);
    row("timerfd_create(CLOCK_MONOTONIC)", (int)syscall(SYS_timerfd_create, CLOCK_MONOTONIC, 0), errno);
    sigset_t empty;
    sigemptyset(&empty);
    row("signalfd(-1, &empty)", (int)syscall(SYS_signalfd4, -1, &empty, 8, 0), errno);
    row("inotify_init1(0)", (int)syscall(SYS_inotify_init1, 0), errno);
    row("epoll_create1(0)", (int)syscall(SYS_epoll_create1, 0), errno);
    row("memfd_create(\"x\", 0)", (int)syscall(SYS_memfd_create, "x", 0), errno);

    printf("\n== devices and directories by path ==\n");
    row("open(/dev/null, O_RDWR)", openat_raw("/dev/null", O_RDWR), errno);
    row("open(/dev/zero, O_RDWR)", openat_raw("/dev/zero", O_RDWR), errno);
    row("open(/tmp, O_RDONLY|O_DIRECTORY)", openat_raw("/tmp", O_RDONLY | O_DIRECTORY), errno);

    printf("\n== the path spelling: truncate(path, len) ==\n");
    errno = 0;
    long pt = syscall(SYS_truncate, path, 4);
    printf("truncate(file, 4)                = %ld errno=%d (%s)\n", pt, errno, strerror(errno));
    errno = 0;
    long pd = syscall(SYS_truncate, "/tmp", 4);
    printf("truncate(/tmp, 4)                = %ld errno=%d (%s)\n", pd, errno, strerror(errno));
    errno = 0;
    long pn = syscall(SYS_truncate, "/dev/null", 4);
    printf("truncate(/dev/null, 4)           = %ld errno=%d (%s)\n", pn, errno, strerror(errno));
    // A pipe has no name of its own, so the only way to spell this is a
    // descriptor's own name. Between the two calls the descriptor is closed,
    // which is why the name is built before it.
    {
        char proc[64];
        snprintf(proc, sizeof proc, "/proc/self/fd/%d", p[1]);
        errno = 0;
        long pp = syscall(SYS_truncate, proc, 4);
        printf("truncate(/proc/self/fd/<pipe w>, 4) = %ld errno=%d (%s)\n", pp, errno, strerror(errno));
    }

    printf("\n== a FIFO made by mknod ==\n");
    // A named pipe is a *file* to the size-changing calls - `S_IFIFO`, and
    // neither a regular file nor a directory - so both of them refuse it, and
    // opening it is a pipe rather than a file.
    {
        char fifo[] = "/tmp/probe_fsize_fifo";
        syscall(SYS_unlinkat, AT_FDCWD, fifo, 0);
        errno = 0;
        long mk = syscall(SYS_mknodat, AT_FDCWD, fifo, 0o010644, 0);
        printf("mknod(fifo)                      = %ld errno=%d (%s)\n", mk, errno, strerror(errno));
        errno = 0;
        long ft = syscall(SYS_truncate, fifo, 4);
        printf("truncate(fifo, 4)                = %ld errno=%d (%s)\n", ft, errno, strerror(errno));
        int rfd = openat_raw(fifo, O_RDONLY | O_NONBLOCK);
        printf("open(fifo, O_RDONLY|O_NONBLOCK)  = %d errno=%d (%s)\n", rfd, errno, strerror(errno));
        row("the open FIFO's read end", rfd, 0);
        char one = 'x';
        errno = 0;
        long rn = syscall(SYS_read, rfd, &one, 1);
        printf("read(empty fifo)                 = %ld errno=%d (%s)\n", rn, errno, strerror(errno));
        syscall(SYS_unlinkat, AT_FDCWD, fifo, 0);
    }

    printf("\n== the length word, on a regular file ==\n");
    int fd = openat_raw(path, O_RDWR);
    // `-1L`, not `-1`: the argument is variadic, so an `int` arrives as
    // 0x00000000ffffffff (a positive 4 GiB, which succeeds) rather than as the
    // signed word the call's `loff_t` is. The first draft of this probe wrote
    // `-1` and measured `0`, which is what that mistake looks like.
    errno = 0;
    long neg = syscall(SYS_ftruncate, fd, -1L);
    printf("ftruncate(file, -1L)             = %ld errno=%d (%s)\n", neg, errno, strerror(errno));
    errno = 0;
    long huge = syscall(SYS_ftruncate, fd, (long)0x7fffffffffffffffL);
    printf("ftruncate(file, i64::MAX)        = %ld errno=%d (%s)\n", huge, errno, strerror(errno));

    syscall(SYS_unlinkat, AT_FDCWD, path, 0);
    return 0;
}
