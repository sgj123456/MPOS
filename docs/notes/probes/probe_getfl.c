// probe_getfl.c - what fcntl(F_GETFL) reports, on a real Linux host.
//
// Every call goes through syscall(2): glibc rewrites some *at doors (fchmodat,
// faccessat) into /proc/self/fd opens, and a wrapper's answer is not the
// kernel's. None of the doors here are rewritten, but the rule is the rule.
//
// Build: gcc -O0 -Wall -o /tmp/probe_getfl .workbuddy/probe_getfl.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdarg.h>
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

#define F(a) (1L << (a))

static const char *name_of(long bit) {
    switch (bit) {
    case O_APPEND: return "O_APPEND";
    case O_NONBLOCK: return "O_NONBLOCK";
    case O_ASYNC: return "O_ASYNC";
    case O_DIRECT: return "O_DIRECT";
    case O_NOATIME: return "O_NOATIME";
    case O_DIRECTORY: return "O_DIRECTORY";
    case O_CLOEXEC: return "O_CLOEXEC";
    case O_PATH: return "O_PATH";
    case O_LARGEFILE: return "O_LARGEFILE";
    case O_SYNC: return "O_SYNC";
    case O_DSYNC: return "O_DSYNC";
    case O_NOFOLLOW: return "O_NOFOLLOW";
    case O_CREAT: return "O_CREAT";
    case O_TRUNC: return "O_TRUNC";
    case O_EXCL: return "O_EXCL";
    default: return NULL;
    }
}

static void show(const char *label, int fd, int open_errno) {
    if (fd < 0) {
        printf("%-38s open/creation failed: errno=%d (%s)\n", label, open_errno, strerror(open_errno));
        return;
    }
    errno = 0;
    long v = syscall(SYS_fcntl, fd, F_GETFL, 0);
    if (v < 0) {
        printf("%-38s F_GETFL = -1 errno=%d (%s)\n", label, errno, strerror(errno));
        return;
    }
    printf("%-38s F_GETFL = 0x%lx (%ld) accmode=%ld", label, v, v, v & O_ACCMODE);
    long bits[] = {O_APPEND, O_NONBLOCK, O_ASYNC, O_DIRECT, O_NOATIME, O_DIRECTORY,
                   O_CLOEXEC, O_PATH, O_LARGEFILE, O_SYNC, O_DSYNC, O_NOFOLLOW};
    for (unsigned i = 0; i < sizeof(bits) / sizeof(bits[0]); i++)
        if (v & bits[i]) printf(" %s", name_of(bits[i]));
    printf("\n");
}

static int openat_raw(const char *path, long flags) {
    errno = 0;
    return (int)syscall(SYS_openat, AT_FDCWD, path, flags, 0644);
}

static int setfl(int fd, long arg) {
    errno = 0;
    return (int)syscall(SYS_fcntl, fd, F_SETFL, arg);
}

int main(void) {
    char path[] = "/tmp/probe_getflXXXXXX";
    int tmpfd = mkstemp(path);
    if (tmpfd < 0) { perror("mkstemp"); return 1; }
    close(tmpfd);
    syscall(SYS_unlinkat, AT_FDCWD, path, 0);
    FILE *f = fopen(path, "w+");
    fputs("hello", f);
    fclose(f);

    printf("== the access mode, one open per spelling (regular file) ==\n");
    show("open(O_RDONLY)", openat_raw(path, O_RDONLY), errno);
    show("open(O_WRONLY)", openat_raw(path, O_WRONLY), errno);
    show("open(O_RDWR)", openat_raw(path, O_RDWR), errno);

    printf("\n== the status bits an open leaves behind ==\n");
    show("open(O_WRONLY|O_APPEND)", openat_raw(path, O_WRONLY | O_APPEND), errno);
    show("open(O_RDONLY|O_APPEND)", openat_raw(path, O_RDONLY | O_APPEND), errno);
    show("open(O_WRONLY|O_NONBLOCK)", openat_raw(path, O_WRONLY | O_NONBLOCK), errno);
    show("open(O_WRONLY|O_SYNC)", openat_raw(path, O_WRONLY | O_SYNC), errno);
    show("open(O_RDWR|O_DSYNC)", openat_raw(path, O_RDWR | O_DSYNC), errno);
    show("open(O_RDONLY|O_ASYNC)", openat_raw(path, O_RDONLY | O_ASYNC), errno);
    show("open(O_RDONLY|O_NOATIME)", openat_raw(path, O_RDONLY | O_NOATIME), errno);
    show("open(O_WRONLY|O_CLOEXEC)", openat_raw(path, O_WRONLY | O_CLOEXEC), errno);
    show("open(O_RDONLY|O_NOFOLLOW)", openat_raw(path, O_RDONLY | O_NOFOLLOW), errno);
    show("open(O_WRONLY|O_CREAT|O_TRUNC)", openat_raw(path, O_WRONLY | O_CREAT | O_TRUNC), errno);
    show("open(O_RDWR|O_DIRECT)", openat_raw(path, O_RDWR | O_DIRECT), errno);
    show("open(O_PATH)", openat_raw(path, O_PATH), errno);
    show("open(dir, O_RDONLY|O_DIRECTORY)", openat_raw("/tmp", O_RDONLY | O_DIRECTORY), errno);
    show("open(dir, O_RDONLY|O_DIRECTORY|O_CLOEXEC)", openat_raw("/tmp", O_RDONLY | O_DIRECTORY | O_CLOEXEC), errno);

    printf("\n== F_SETFL replaces what, exactly ==\n");
    int w = openat_raw(path, O_WRONLY);
    show("before any F_SETFL (O_WRONLY)", w, 0);
    printf("F_SETFL(O_NONBLOCK) -> %d\n", setfl(w, O_NONBLOCK));
    show("after F_SETFL(O_NONBLOCK)", w, 0);
    printf("F_SETFL(0) -> %d\n", setfl(w, 0));
    show("after F_SETFL(0)", w, 0);
    printf("F_SETFL(O_RDONLY) -> %d\n", setfl(w, O_RDONLY));
    show("after F_SETFL(O_RDONLY)", w, 0);
    printf("F_SETFL(O_RDWR) -> %d\n", setfl(w, O_RDWR));
    show("after F_SETFL(O_RDWR)", w, 0);
    printf("F_SETFL(0xFFFFFFFF) -> %d\n", setfl(w, 0xFFFFFFFFL));
    show("after F_SETFL(0xFFFFFFFF)", w, 0);
    printf("F_SETFL(O_RDWR|O_APPEND) -> %d\n", setfl(w, O_RDWR | O_APPEND));
    show("after F_SETFL(O_RDWR|O_APPEND)", w, 0);

    int r = openat_raw(path, O_RDONLY);
    show("a second, independent O_RDONLY open", r, 0);
    int d = (int)syscall(SYS_dup, w);
    show("dup of the O_WRONLY description", d, 0);

    printf("\n== pipes ==\n");
    int p[2];
    if (syscall(SYS_pipe2, p, 0) == 0) {
        show("pipe() read end", p[0], 0);
        show("pipe() write end", p[1], 0);
    }
    if (syscall(SYS_pipe2, p, O_NONBLOCK) == 0) {
        show("pipe2(O_NONBLOCK) read end", p[0], 0);
        show("pipe2(O_NONBLOCK) write end", p[1], 0);
    }
    if (syscall(SYS_pipe2, p, O_CLOEXEC) == 0) {
        show("pipe2(O_CLOEXEC) read end", p[0], 0);
        show("pipe2(O_CLOEXEC) write end", p[1], 0);
    }

    printf("\n== sockets ==\n");
    int s[2];
    if (syscall(SYS_socketpair, AF_UNIX, SOCK_STREAM, 0, s) == 0) {
        show("socketpair() end 0", s[0], 0);
        show("socketpair() end 1", s[1], 0);
    }
    show("socket(AF_INET, SOCK_STREAM)", (int)syscall(SYS_socket, AF_INET, SOCK_STREAM, 0), errno);
    show("socket(AF_UNIX, SOCK_DGRAM)", (int)syscall(SYS_socket, AF_UNIX, SOCK_DGRAM, 0), errno);

    printf("\n== the anon-inode doors ==\n");
    show("eventfd(0, 0)", (int)syscall(SYS_eventfd2, 0, 0), errno);
    show("timerfd_create(CLOCK_MONOTONIC)", (int)syscall(SYS_timerfd_create, CLOCK_MONOTONIC, 0), errno);
    sigset_t empty;
    sigemptyset(&empty);
    show("signalfd(-1, &empty)", (int)syscall(SYS_signalfd4, -1, &empty, 8, 0), errno);
    show("inotify_init1(0)", (int)syscall(SYS_inotify_init1, 0), errno);
    show("epoll_create1(0)", (int)syscall(SYS_epoll_create1, 0), errno);
    show("memfd_create(\"x\", 0)", (int)syscall(SYS_memfd_create, "x", 0), errno);

    printf("\n== F_SETFL with a word that names only open-only flags ==\n");
    int ap = openat_raw(path, O_WRONLY | O_APPEND);
    show("open(O_WRONLY|O_APPEND)", ap, 0);
    printf("F_SETFL(O_CREAT|O_EXCL|O_NOCTTY|O_TRUNC) -> %d\n",
           setfl(ap, O_CREAT | O_EXCL | O_NOCTTY | O_TRUNC));
    show("after it", ap, 0);

    printf("\n== F_SETFL on the doors that mint their own direction ==\n");
    if (syscall(SYS_pipe2, p, 0) == 0) {
        show("pipe write end, before F_SETFL", p[1], 0);
        printf("F_SETFL(O_NONBLOCK) -> %d\n", setfl(p[1], O_NONBLOCK));
        show("pipe write end, after F_SETFL(O_NONBLOCK)", p[1], 0);
        show("the same pipe's read end (untouched)", p[0], 0);
    }
    if (syscall(SYS_socketpair, AF_UNIX, SOCK_STREAM, 0, s) == 0) {
        printf("F_SETFL(O_NONBLOCK) -> %d\n", setfl(s[0], O_NONBLOCK));
        show("socketpair end, after F_SETFL(O_NONBLOCK)", s[0], 0);
    }

    printf("\n== the size-changing calls on a pipe's two ends ==\n");
    if (syscall(SYS_pipe2, p, 0) == 0) {
        int (*ftrunc)(int, long) = (int (*)(int, long))0;
        (void)ftrunc;
        errno = 0;
        long r1 = syscall(SYS_ftruncate, p[0], 4);
        printf("ftruncate(pipe read end, 4)  = %ld errno=%d (%s)\n", r1, errno, strerror(errno));
        errno = 0;
        long r2 = syscall(SYS_ftruncate, p[1], 4);
        printf("ftruncate(pipe write end, 4) = %ld errno=%d (%s)\n", r2, errno, strerror(errno));
        errno = 0;
        long r3 = syscall(SYS_fallocate, p[0], 0, 0, 1);
        printf("fallocate(pipe read end)     = %ld errno=%d (%s)\n", r3, errno, strerror(errno));
        errno = 0;
        long r4 = syscall(SYS_fallocate, p[1], 0, 0, 1);
        printf("fallocate(pipe write end)    = %ld errno=%d (%s)\n", r4, errno, strerror(errno));
    }

    printf("\n== char devices by path ==\n");
    show("open(/dev/null, O_RDONLY)", openat_raw("/dev/null", O_RDONLY), errno);
    show("open(/dev/null, O_WRONLY)", openat_raw("/dev/null", O_WRONLY), errno);
    show("open(/dev/null, O_RDWR|O_NONBLOCK)", openat_raw("/dev/null", O_RDWR | O_NONBLOCK), errno);
    show("open(/dev/ptmx, O_RDWR|O_NOCTTY)", openat_raw("/dev/ptmx", O_RDWR | O_NOCTTY), errno);

    syscall(SYS_unlinkat, AT_FDCWD, path, 0);
    return 0;
}
