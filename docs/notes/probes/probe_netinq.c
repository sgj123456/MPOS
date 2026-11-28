/* FIONREAD on the network sockets: the corners the main probe did not settle.
 *
 *   - a fresh, unconnected TCP socket
 *   - a listening TCP socket (the main probe said EINVAL; confirm)
 *   - a UDP socket with nothing queued
 *   - a raw socket (IPPROTO_RAW / IPPROTO_ICMP) - datagram semantics
 *   - a TCP socket whose peer half-closed
 *
 * Run: gcc -O0 -o probe_netinq probe_netinq.c && ./probe_netinq
 */
#define _GNU_SOURCE
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <unistd.h>

#ifndef FIONREAD
#define FIONREAD 0x541B
#endif

static void q(const char *what, int fd) {
    int v = -7777;
    errno = 0;
    int r = ioctl(fd, FIONREAD, &v);
    if (r == 0) printf("%-40s -> 0   value=%d\n", what, v);
    else        printf("%-40s -> %d   errno=%d (%s)\n", what, r, errno, strerror(errno));
}

int main(void) {
    /* fresh, unconnected TCP */
    int t = socket(AF_INET, SOCK_STREAM, 0);
    q("TCP unconnected", t);

    /* listener */
    int ls = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a;
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    a.sin_port = 0;
    bind(ls, (void *)&a, sizeof a);
    listen(ls, 4);
    q("TCP listener", ls);

    /* UDP, nothing queued */
    int u = socket(AF_INET, SOCK_DGRAM, 0);
    q("UDP unconnected, empty", u);
    bind(u, (void *)&a, sizeof a);
    q("UDP bound, empty", u);

    /* raw sockets: datagram-ish */
    int r1 = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
    if (r1 >= 0) q("RAW ICMP", r1);
    int r2 = socket(AF_INET, SOCK_RAW, IPPROTO_RAW);
    if (r2 >= 0) q("RAW IPPROTO_RAW", r2);

    /* packet socket */
    int p = socket(AF_PACKET, SOCK_RAW, htons(0x0003));
    if (p >= 0) q("AF_PACKET SOCK_RAW", p);

    /* connexion TCP, then peer half-close with data outstanding */
    int ls2 = socket(AF_INET, SOCK_STREAM, 0);
    bind(ls2, (void *)&a, sizeof a);
    listen(ls2, 4);
    socklen_t al = sizeof a;
    getsockname(ls2, (void *)&a, &al);
    int c = socket(AF_INET, SOCK_STREAM, 0);
    connect(c, (void *)&a, sizeof a);
    int srv = accept(ls2, NULL, NULL);
    write(c, "abcdef", 6);
    usleep(40000);
    q("TCP server: 6 sent", srv);
    shutdown(c, SHUT_WR);
    usleep(40000);
    q("TCP server: peer closed write, 6 left", srv);

    return 0;
}
