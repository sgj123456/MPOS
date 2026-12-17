/*
 * probe_ptpeer.c - Linux's answers for TIOCGPTPEER, measured on the host and
 * against the guest image: the ioctl that opens a pty's slave through its
 * master (the call rustix's openpty and alacritty's pty setup make).
 *
 * Build:  cc -O2 -o probe_ptpeer probe_ptpeer.c
 * Run:    ./probe_ptpeer
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>
#include <sys/ioctl.h>
#include <sys/stat.h>

#ifndef TIOCGPTPEER
#define TIOCGPTPEER _IO('T', 0x41)
#endif

static void show(const char *what, int rc) {
    if (rc < 0) {
        printf("%-42s -> -1 errno=%d (%s)\n", what, errno, strerror(errno));
        return;
    }
    printf("%-42s -> fd=%d F_GETFL=%#x F_GETFD=%#x\n", what, rc,
           fcntl(rc, F_GETFL), fcntl(rc, F_GETFD));
    close(rc);
}

int main(void) {
    setbuf(stdout, NULL);
    int master = open("/dev/ptmx", O_RDWR | O_NOCTTY);
    if (master < 0) { perror("open /dev/ptmx"); return 1; }

    errno = 0;
    show("locked, O_RDWR|O_NOCTTY", ioctl(master, TIOCGPTPEER, O_RDWR | O_NOCTTY));
    errno = 0;
    show("locked, O_PATH", ioctl(master, TIOCGPTPEER, O_PATH));

    int unlock = 0;
    if (ioctl(master, TIOCSPTLCK, &unlock) != 0) { perror("TIOCSPTLCK"); return 1; }
    unsigned number = 0;
    ioctl(master, TIOCGPTN, &number);
    char path[64];
    snprintf(path, sizeof path, "/dev/pts/%u", number);

    errno = 0; show("unlocked, O_RDONLY", ioctl(master, TIOCGPTPEER, O_RDONLY));
    errno = 0; show("unlocked, O_WRONLY", ioctl(master, TIOCGPTPEER, O_WRONLY));
    errno = 0; show("unlocked, O_RDWR|O_NOCTTY|O_CLOEXEC",
                    ioctl(master, TIOCGPTPEER, O_RDWR | O_NOCTTY | O_CLOEXEC));
    errno = 0; show("unlocked, O_RDWR|O_NONBLOCK",
                    ioctl(master, TIOCGPTPEER, O_RDWR | O_NONBLOCK));
    errno = 0; show("unlocked, O_RDWR|O_APPEND",
                    ioctl(master, TIOCGPTPEER, O_RDWR | O_APPEND));
    errno = 0; show("unlocked, O_PATH", ioctl(master, TIOCGPTPEER, O_PATH));

    int peer = ioctl(master, TIOCGPTPEER, O_RDWR | O_NOCTTY);
    if (peer >= 0) {
        char link[64], target[128];
        snprintf(link, sizeof link, "/proc/self/fd/%d", peer);
        ssize_t n = readlink(link, target, sizeof target - 1);
        if (n >= 0) { target[n] = 0; printf("readlink /proc/self/fd/%d -> %s\n", peer, target); }
        close(peer);
    }

    chmod(path, 0);
    errno = 0;
    show("slave chmod 000, O_RDWR", ioctl(master, TIOCGPTPEER, O_RDWR));
    chmod(path, 0600);

    int slave = open(path, O_RDWR | O_NOCTTY);
    if (slave >= 0) {
        errno = 0;
        show("TIOCGPTPEER on the slave fd", ioctl(slave, TIOCGPTPEER, O_RDWR));
        unsigned n = 123;
        errno = 0;
        int r = ioctl(slave, TIOCGPTN, &n);
        printf("TIOCGPTN on the slave fd                 -> %d errno=%d\n", r, errno);
        close(slave);
    }

    int pipefd[2];
    if (pipe(pipefd) == 0) {
        errno = 0;
        show("TIOCGPTPEER on a pipe", ioctl(pipefd[0], TIOCGPTPEER, O_RDWR));
        close(pipefd[0]);
        errno = 0;
        int closed = ioctl(pipefd[0], TIOCGPTPEER, O_RDWR);
        printf("TIOCGPTPEER on a closed fd               -> %d errno=%d (%s)\n",
               closed, errno, strerror(errno));
        close(pipefd[1]);
    }
    close(master);
    return 0;
}
