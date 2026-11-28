// What Linux answers for utimensat/futimens on each kind of node this kernel
// can produce. §15.32 gave one node kind its clocks by guessing which one a
// boot refused on, and recorded that the enumeration was never made; this is
// the measurement that enumeration has to match.
//
// For every case: set both clocks to "now" and report the result, then read
// the mtime back so "succeeded" is separated from "succeeded and stored".
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/epoll.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <errno.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/timerfd.h>
#include <unistd.h>
#include <signal.h>
#include <stdlib.h>

static void report(const char *what, int rc, long after) {
    if (rc == 0) {
        printf("  %-34s ok          mtime after %ld\n", what, after);
    } else {
        printf("  %-34s ERR %s\n", what, strerror(errno));
    }
}

// utimensat(AT_FDCWD, path, times, flags)
static void by_path(const char *what, const char *path, int flags) {
    struct timespec ts[2];
    ts[0].tv_sec = 0;
    ts[0].tv_nsec = UTIME_NOW;
    ts[1].tv_sec = 0;
    ts[1].tv_nsec = UTIME_NOW;
    int rc = utimensat(AT_FDCWD, path, ts, flags);
    struct stat st;
    long after = -1;
    if (rc == 0 && lstat(path, &st) == 0) after = (long)st.st_mtime;
    report(what, rc, after);
}

// futimens(fd, times) == utimensat(fd, NULL, times, 0)
static void by_fd(const char *what, int fd) {
    struct timespec ts[2];
    ts[0].tv_sec = 0;
    ts[0].tv_nsec = UTIME_NOW;
    ts[1].tv_sec = 0;
    ts[1].tv_nsec = UTIME_NOW;
    int rc = futimens(fd, ts);
    struct stat st;
    long after = -1;
    if (rc == 0 && fstat(fd, &st) == 0) after = (long)st.st_mtime;
    report(what, rc, after);
}

int main(void) {
    printf("path-based (utimensat(AT_FDCWD, ...)):\n");
    by_path("regular file (/tmp)", "/tmp/.ut-probe-file", 0);
    by_path("directory (/tmp)", "/tmp", 0);
    by_path("fifo (/tmp)", "/tmp/.ut-probe-fifo", 0);
    by_path("symlink, followed", "/tmp/.ut-probe-link", 0);
    by_path("symlink, AT_SYMLINK_NOFOLLOW", "/tmp/.ut-probe-link", AT_SYMLINK_NOFOLLOW);
    by_path("char device (/dev/null)", "/dev/null", 0);
    by_path("char device (/dev/zero)", "/dev/zero", 0);
    by_path("directory (/dev)", "/dev", 0);
    by_path("procfs file", "/proc/self/status", 0);
    by_path("procfs dir", "/proc/self", 0);
    by_path("sysfs dir", "/sys/kernel", 0);
    by_path("sysfs file", "/sys/devices/system/cpu/online", 0);
    by_path("block device, if present", "/dev/vda", 0);

    printf("\nfd-based (futimens):\n");
    int fd;
    fd = open("/tmp/.ut-probe-file", O_RDWR | O_CREAT, 0644);
    by_fd("regular file fd", fd);
    close(fd);

    int p[2];
    if (pipe(p) == 0) {
        by_fd("pipe read end", p[0]);
        close(p[0]);
        close(p[1]);
    }
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0) {
        by_fd("unix socket", sv[0]);
        close(sv[0]);
        close(sv[1]);
    }
    by_fd("eventfd", eventfd(0, 0));
    by_fd("epoll", epoll_create1(0));
    by_fd("memfd", memfd_create("probe", 0));
    by_fd("timerfd", timerfd_create(CLOCK_MONOTONIC, 0));
    by_fd("inotify", inotify_init1(0));
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGUSR1);
    by_fd("signalfd", signalfd(-1, &mask, 0));
    fd = open("/dev/null", O_RDWR);
    by_fd("char device fd (/dev/null)", fd);
    close(fd);
    fd = open("/tmp", O_RDONLY | O_DIRECTORY);
    by_fd("directory fd (/tmp)", fd);
    close(fd);
    fd = open("/dev/pts/ptmx", O_RDWR);
    if (fd >= 0) {
        by_fd("ptmx", fd);
        close(fd);
    } else {
        printf("  %-34s (no /dev/pts/ptmx here)\n", "ptmx");
    }
    return 0;
}
