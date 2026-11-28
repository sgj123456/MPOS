/* FIONREAD (0x541B) contract probe.
 *
 * What this kernel answers: EINVAL for the entropy pair, ENOTTY for
 * everything else. What Linux answers is not one rule but one per node kind,
 * and the uapi entry only names two of them (regular file, pipe). This probe
 * walks the descriptor zoo so the *whole* answer is measured before any of it
 * is written, and so the parts deliberately left named are named from a
 * measurement rather than from recall.
 *
 * Run: gcc -O0 -o probe_fionread probe_fionread.c && ./probe_fionread
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/mman.h>
#include <sys/types.h>
#include <unistd.h>

#ifndef FIONREAD
#define FIONREAD 0x541B
#endif

static void show(const char *what, int r, int err, int v) {
    if (r == 0)
        printf("%-38s -> 0   value=%d\n", what, v);
    else
        printf("%-38s -> %d   errno=%d (%s)\n", what, r, err, strerror(err));
}

/* One call, printing the return and the (untouched-or-written) word. */
static void q(const char *what, int fd) {
    int v = -7777; /* sentinel: a refusal must leave it alone */
    errno = 0;
    int r = ioctl(fd, FIONREAD, &v);
    show(what, r, errno, v);
}

int main(void) {
    char path[] = "/tmp/probe_fionread.XXXXXX";
    int fd = mkstemp(path);
    if (fd < 0) { perror("mkstemp"); return 1; }
    if (write(fd, "0123456789", 10) != 10) { perror("write"); return 1; }
    lseek(fd, 0, SEEK_SET);
    char buf[4];

    /* regular file, O_RDWR: position 0 of 10. */
    q("regular file (pos 0, size 10)", fd);
    if (read(fd, buf, 4) != 4) { perror("read"); return 1; }
    q("regular file (pos 4)", fd);
    lseek(fd, 0, SEEK_END);
    q("regular file (pos 10 = EOF)", fd);
    lseek(fd, 20, SEEK_SET);
    q("regular file (pos 20 > size 10)", fd);
    lseek(fd, 0, SEEK_SET);

    /* a second, write-only description of the same file. */
    int wfd = open(path, O_WRONLY);
    q("regular file opened O_WRONLY", wfd);

    /* a read-only description. */
    int rfd = open(path, O_RDONLY);
    q("regular file opened O_RDONLY", rfd);

    /* directory. */
    int dfd = open("/tmp", O_RDONLY | O_DIRECTORY);
    q("directory", dfd);

    /* pipe, both ends. */
    int p[2];
    if (pipe(p) != 0) { perror("pipe"); return 1; }
    q("pipe read end (empty)", p[0]);
    q("pipe write end (empty)", p[1]);
    if (write(p[1], "abcde", 5) != 5) { perror("write pipe"); return 1; }
    q("pipe read end (5 queued)", p[0]);
    q("pipe write end (5 queued)", p[1]);

    /* socketpair, both ends. */
    int s[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, s) != 0) { perror("socketpair"); return 1; }
    q("socketpair end (empty)", s[0]);
    if (write(s[0], "xyz", 3) != 3) { perror("write sock"); return 1; }
    q("socketpair peer read (3 queued)", s[1]);

    /* a datagram pair: one queued message. */
    int d[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, d) != 0) { perror("dgrampair"); return 1; }
    q("dgram end (empty)", d[0]);
    if (send(d[0], "hello", 5, 0) != 5) { perror("send dgram"); return 1; }
    q("dgram peer (5 queued)", d[1]);

    /* eventfd. */
    int e = eventfd(0, 0);
    q("eventfd (0)", e);
    uint64_t one = 3;
    if (write(e, &one, 8) != 8) { perror("write eventfd"); return 1; }
    q("eventfd (3)", e);

    /* /dev/null, /dev/zero. */
    int nul = open("/dev/null", O_RDWR);
    q("/dev/null", nul);
    int z = open("/dev/zero", O_RDONLY);
    q("/dev/zero", z);

    /* entropy pair: the one arm this kernel already serves. */
    int rnd = open("/dev/random", O_RDONLY);
    q("/dev/random", rnd);
    int urnd = open("/dev/urandom", O_RDONLY);
    q("/dev/urandom", urnd);

    /* pointer shapes: NULL and an unmapped page. */
    errno = 0;
    int r = ioctl(fd, FIONREAD, NULL);
    show("regular file, NULL pointer", r, errno, 0);
    errno = 0;
    r = ioctl(fd, FIONREAD, (void *)0x1);
    show("regular file, bad pointer 0x1", r, errno, 0);
    errno = 0;
    r = ioctl(dfd, FIONREAD, NULL);
    show("directory, NULL pointer", r, errno, 0);
    errno = 0;
    r = ioctl(p[0], FIONREAD, NULL);
    show("pipe, NULL pointer", r, errno, 0);
    errno = 0;
    r = ioctl(rnd, FIONREAD, (void *)0x1);
    show("/dev/random, bad pointer", r, errno, 0);

    /* procfs/sysfs: regular files by S_ISREG, size 0. */
    int proc = open("/proc/self/status", O_RDONLY);
    q("/proc/self/status (pos 0)", proc);
    if (read(proc, buf, 1) == 1) q("/proc/self/status (pos 1)", proc);
    int sysf = open("/sys/kernel/osrelease", O_RDONLY);
    q("/sys/kernel/osrelease (pos 0)", sysf);

    /* A PROT_READ mapping as the destination: Linux's put_user faults it. */
    {
        char *ro = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (ro != MAP_FAILED) {
            errno = 0;
            r = ioctl(fd, FIONREAD, ro);
            show("regular file, PROT_READ destination", r, errno, 0);
        }
    }

    /* A pty pair: input queue on the slave. */
    int m = posix_openpt(O_RDWR | O_NOCTTY);
    if (m >= 0) {
        grantpt(m);
        unlockpt(m);
        int sl = open(ptsname(m), O_RDWR | O_NOCTTY);
        q("pty slave (nothing typed)", sl);
        q("pty master (nothing typed)", m);
        if (write(m, "hi", 2) == 2)
            q("pty slave (2 typed)", sl);
        if (write(sl, "yo", 2) == 2)
            q("pty master (2 output pending)", m);
    }

    return 0;
}
