/* The zero-length (and one-byte) read on Linux's anonymous descriptors:
 * which of them are EINVAL, and what a plain read on an epoll fd is. */
#define _GNU_SOURCE
#include <errno.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/inotify.h>
#include <sys/signalfd.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static void row(const char *what, int fd) {
    char buf[64] = {0};
    errno = 0;
    ssize_t n0 = read(fd, buf, 0);
    int e0 = errno;
    errno = 0;
    ssize_t n1 = read(fd, buf, sizeof buf);
    int e1 = errno;
    printf("%-9s read(0)=%zd/%s  read(64)=%zd/%s\n", what, n0,
           n0 < 0 ? strerror(e0) : "ok", n1, n1 < 0 ? strerror(e1) : "ok");
}

int main(void) {
    row("eventfd", eventfd(0, EFD_NONBLOCK));
    row("timerfd", timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK));
    sigset_t m;
    sigemptyset(&m);
    sigaddset(&m, SIGUSR1);
    sigprocmask(SIG_BLOCK, &m, 0);
    row("signalfd", signalfd(-1, &m, SFD_NONBLOCK));
    row("epoll", epoll_create1(EPOLL_CLOEXEC));
    row("inotify", inotify_init1(IN_NONBLOCK));
    row("pidfd", (int)syscall(SYS_pidfd_open, getpid(), 0));
    return 0;
}
