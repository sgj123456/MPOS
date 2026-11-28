/* FIONREAD (0x541B) on sockets and ttys: the shapes the first probe left
 * under-measured. The first probe (probe_fionread.c) showed a socketpair end
 * answers its queued bytes and a pty answers 0, but it used a *single*
 * datagram (so total-vs-first is unknowable), a canonical-mode pty (so the
 * "0" may be a mode artifact), and no network socket at all. This probe pins
 * the shape that matters before the arm is written:
 *
 *   - stream vs datagram: total queued bytes, or the first datagram's length?
 *   - pty: raw mode, canonical mode with and without a newline, both
 *     directions
 *   - TCP (stream) and UDP (datagram) over loopback
 *   - a listening socket
 *   - netlink (route) - a datagram-ish socket this kernel also models
 *   - the write side of a socket: is a peer's unread data visible?
 *
 * Run: gcc -O0 -o probe_fionread2 probe_fionread2.c && ./probe_fionread2
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <termios.h>
#include <unistd.h>
#include <linux/netlink.h>

#ifndef FIONREAD
#define FIONREAD 0x541B
#endif

static void q(const char *what, int fd) {
    int v = -7777;
    errno = 0;
    int r = ioctl(fd, FIONREAD, &v);
    if (r == 0)
        printf("%-46s -> 0   value=%d\n", what, v);
    else
        printf("%-46s -> %d   errno=%d (%s)\n", what, r, errno, strerror(errno));
}

int main(void) {
    /* ---- AF_UNIX stream: is the answer the *total* queued? -------------- */
    int s[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, s) != 0) { perror("socketpair"); return 1; }
    write(s[0], "abc", 3);
    write(s[0], "defg", 4);
    q("AF_UNIX stream: 3 + 4 queued", s[1]);
    q("AF_UNIX stream: writer side", s[0]);

    /* ---- AF_UNIX datagram: total or first? ------------------------------ */
    int d[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, d) != 0) { perror("dgrampair"); return 1; }
    send(d[0], "12345", 5, 0);
    send(d[0], "123456789", 9, 0);
    q("AF_UNIX dgram: 5 then 9 queued", d[1]);

    /* ---- TCP loopback: stream bytes available --------------------------- */
    int ls = socket(AF_INET, SOCK_STREAM, 0);
    if (ls < 0) { perror("socket tcp"); return 1; }
    int one = 1;
    setsockopt(ls, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in a;
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    a.sin_port = 0;
    if (bind(ls, (void *)&a, sizeof a) != 0) { perror("bind"); return 1; }
    if (listen(ls, 4) != 0) { perror("listen"); return 1; }
    socklen_t al = sizeof a;
    if (getsockname(ls, (void *)&a, &al) != 0) { perror("getsockname"); return 1; }
    q("TCP listener", ls);

    int c = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(c, (void *)&a, sizeof a) != 0) { perror("connect"); return 1; }
    int srv = accept(ls, NULL, NULL);
    if (srv < 0) { perror("accept"); return 1; }
    write(c, "abcdefghij", 10);           /* 10 bytes on the wire */
    usleep(50000);
    q("TCP server: 10 sent, none read", srv);
    char b[4];
    if (read(srv, b, 4) == 4)
        q("TCP server: 6 left after a 4-byte read", srv);
    q("TCP client: no data back", c);
    /* unread data before close: does the peer's write show on the writer? */
    write(c, "XY", 2);
    usleep(20000);
    q("TCP client: 2 sent, unread by peer", c);

    /* ---- TCP after the peer closes: half-close read side ---------------- */
    shutdown(c, SHUT_WR);
    usleep(50000);
    q("TCP server: peer closed write, 8 queued", srv);

    /* ---- UDP loopback: first datagram or total? ------------------------ */
    int us = socket(AF_INET, SOCK_DGRAM, 0);
    bind(us, (void *)&a, sizeof a);
    /* a's port was overwritten by getsockname on ls; rebind a fresh UDP name */
    int us2 = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in u;
    memset(&u, 0, sizeof u);
    u.sin_family = AF_INET;
    u.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    u.sin_port = 0;
    bind(us2, (void *)&u, sizeof u);
    socklen_t ul = sizeof u;
    getsockname(us2, (void *)&u, &ul);
    sendto(us, "12345", 5, 0, (void *)&u, sizeof u);
    sendto(us, "123456789", 9, 0, (void *)&u, sizeof u);
    usleep(50000);
    q("UDP: 5 then 9 queued", us2);

    /* ---- netlink route: how does a netlink queue answer? ---------------- */
    int nl = socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE);
    if (nl >= 0) {
        q("netlink route (empty)", nl);
    }

    /* ---- pty in raw mode, both directions ------------------------------ */
    int m = posix_openpt(O_RDWR | O_NOCTTY);
    if (m >= 0) {
        grantpt(m);
        unlockpt(m);
        int sl = open(ptsname(m), O_RDWR | O_NOCTTY);
        struct termios t;
        tcgetattr(sl, &t);
        cfmakeraw(&t);
        tcsetattr(sl, TCSANOW, &t);
        write(m, "hello", 5);              /* typed bytes -> slave input q */
        usleep(20000);
        q("pty raw: slave, 5 typed", sl);
        write(sl, "world", 5);             /* slave output -> master q */
        usleep(20000);
        q("pty raw: master, 5 output", m);

        /* back to canonical on the slave; a full line vs a partial one */
        tcgetattr(sl, &t);
        t.c_lflag |= ICANON;
        tcsetattr(sl, TCSANOW, &t);
        write(m, "hi", 2);
        usleep(20000);
        q("pty canon: slave, 2 no newline", sl);
        write(m, "\n", 1);
        usleep(20000);
        q("pty canon: slave, 3 with newline", sl);
    }

    return 0;
}
