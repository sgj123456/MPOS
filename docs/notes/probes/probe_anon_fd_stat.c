/* What `fstat` and `/proc/self/fd` say about Linux's anonymous descriptors:
 * the mode's type, st_blksize, and the link target. Every row measured. */
#define _GNU_SOURCE
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/inotify.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <netinet/in.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static void row(const char *what, int fd) {
    struct stat st;
    char link[128] = {0};
    char path[64];
    snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(path, link, sizeof link - 1);
    if (n < 0) strcpy(link, "(readlink failed)");
    if (fstat(fd, &st)) { perror(what); return; }
    printf("%-10s fd=%-2d mode=%06o type=%s blksize=%ld size=%ld link=%s\n",
           what, fd, st.st_mode, S_ISREG(st.st_mode) ? "REG"
           : S_ISCHR(st.st_mode) ? "CHR"
           : S_ISFIFO(st.st_mode) ? "FIFO"
           : S_ISSOCK(st.st_mode) ? "SOCK" : "?",
           (long)st.st_blksize, (long)st.st_size, link);
}

int main(void) {
    row("eventfd", eventfd(0, 0));
    row("timerfd", timerfd_create(CLOCK_MONOTONIC, 0));
    sigset_t m;
    sigemptyset(&m);
    sigaddset(&m, SIGUSR1);
    sigprocmask(SIG_BLOCK, &m, 0);
    row("signalfd", signalfd(-1, &m, 0));
    row("epoll", epoll_create1(0));
    row("inotify", inotify_init1(0));
    row("pidfd", (int)syscall(SYS_pidfd_open, getpid(), 0));
    int p[2];
    pipe(p);
    row("pipe-r", p[0]);
    row("pipe-w", p[1]);
    int s = socket(AF_INET, SOCK_STREAM, 0);
    row("socket", s);
    FILE *f = tmpfile();
    row("regular", f ? fileno(f) : -1);
    printf("-- fdinfo --\n");
    system("for f in $(ls /proc/self/fd); do printf '%s ' $f; done; echo");
    return 0;
}
