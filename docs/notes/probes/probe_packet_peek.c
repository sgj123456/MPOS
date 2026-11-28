// What does Linux's `AF_PACKET` receive hand a caller that asks to look
// without taking, or to be told the frame's own length?
//
// `docs/uapi/` §5.2's item 76 left this family named, and this kernel's two
// packet doors refuse `MSG_PEEK` with `EOPNOTSUPP` and ignore `MSG_TRUNC`
// (the return is always the copy). The probe makes the capability the host
// lacks the way item 74's did: `unshare(CLONE_NEWUSER | CLONE_NEWNET)` hands
// the caller the whole set inside a user namespace of its own, and a network
// namespace that namespace owns answers `ns_capable(CAP_NET_RAW)`. `lo` comes
// up, and the frame is one this socket sends to `lo` itself: loopback hands
// the skb back through the receive path, so the socket's queue gets it with
// `PACKET_OUTGOING` (and, on the RX pass, a second copy).
//
//   A  `recvfrom(MSG_PEEK)` full buffer: count, then a plain receive
//   B  `MSG_PEEK|MSG_TRUNC` through an 8-byte buffer: the return vs the copy
//   C  `MSG_TRUNC` without the peek through 8 bytes: return, consume, msg_flags
//   D  a short plain receive through 8 bytes: return and msg_flags
//   E  a zero-length plain receive
//   F  a zero-length `MSG_PEEK`
//   G  `MSG_DONTWAIT` `MSG_PEEK` on a queue with a frame
//
//   cc -O0 -o probe_packet_peek probe_packet_peek.c && ./probe_packet_peek
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <net/if.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <unistd.h>
#include <linux/if_ether.h>
#include <linux/if_packet.h>

static void row(const char *what, long rc) {
    int e = errno;
    if (rc >= 0)
        printf("%-56s rc=%ld\n", what, rc);
    else
        printf("%-56s rc=%ld errno=%d (%s)\n", what, rc, e, strerror(e));
}

static int lo_index(void) {
    int i = (int)if_nametoindex("lo");
    if (i == 0) perror("if_nametoindex(lo)");
    return i;
}

static int lo_up(void) {
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    struct ifreq ifr;
    memset(&ifr, 0, sizeof ifr);
    strcpy(ifr.ifr_name, "lo");
    if (ioctl(s, SIOCGIFFLAGS, &ifr) != 0) { close(s); return -1; }
    ifr.ifr_flags |= IFF_UP | IFF_RUNNING;
    int r = ioctl(s, SIOCSIFFLAGS, &ifr);
    close(s);
    return r;
}

static int pkt_socket(int proto) {
    int fd = socket(AF_PACKET, SOCK_DGRAM, htons((unsigned short)proto));
    if (fd < 0) { perror("socket(AF_PACKET,SOCK_DGRAM)"); return -1; }
    struct sockaddr_ll sa;
    memset(&sa, 0, sizeof sa);
    sa.sll_family = AF_PACKET;
    sa.sll_protocol = htons((unsigned short)proto);
    sa.sll_ifindex = lo_index();
    if (bind(fd, (struct sockaddr *)&sa, sizeof sa) != 0) perror("bind(AF_PACKET)");
    return fd;
}

/// Send one frame to `lo` from this socket, so the loopback receive path hands
/// it back to the same socket's queue. The payload is distinctive: two bytes of
/// its own, then an increasing byte.
static int send_one(int fd, unsigned char tag) {
    unsigned char payload[16];
    payload[0] = 0xde; payload[1] = 0xad; payload[2] = tag;
    memset(payload + 3, tag, sizeof payload - 3);
    struct sockaddr_ll sa;
    memset(&sa, 0, sizeof sa);
    sa.sll_family = AF_PACKET;
    sa.sll_protocol = htons(ETH_P_IP);
    sa.sll_ifindex = lo_index();
    sa.sll_halen = 6;
    int r = (int)sendto(fd, payload, sizeof payload, 0, (struct sockaddr *)&sa, sizeof sa);
    if (r < 0) perror("sendto(lo)");
    usleep(50000);
    return r;
}

int main(void) {
    if (unshare(CLONE_NEWUSER | CLONE_NEWNET) != 0) {
        printf("unshare: %d (%s)\n", errno, strerror(errno));
        return 1;
    }
    if (lo_up() != 0) { perror("lo up"); return 1; }

    unsigned char buf[2048], first[2048];
    struct iovec iov;
    struct msghdr msg;
    int fd;
    long n, m;

    /* The frame does come back: one sent, one received, same bytes. */
    fd = pkt_socket(ETH_P_ALL);
    send_one(fd, 0x11);
    n = recv(fd, first, sizeof first, 0);
    printf("   setup: one frame back, %ld bytes, first bytes %02x %02x %02x\n",
           n, n > 0 ? first[0] : 0, n > 1 ? first[1] : 0, n > 2 ? first[2] : 0);
    close(fd);

    /* A: a peek answers a count, and the next plain receive is the same bytes */
    fd = pkt_socket(ETH_P_ALL);
    send_one(fd, 0x22);
    n = recv(fd, buf, sizeof buf, MSG_PEEK);
    row("A1 recv(MSG_PEEK, 2048)", n);
    m = recv(fd, first, sizeof first, 0);
    row("A2 recv(plain) afterwards", m);
    printf("   A  same frame? %s\n",
           n == m && n > 0 && memcmp(buf, first, (size_t)n) == 0 ? "yes" : "NO");
    close(fd);

    /* B: peek + trunc through 8 bytes */
    fd = pkt_socket(ETH_P_ALL);
    send_one(fd, 0x33);
    iov.iov_base = buf; iov.iov_len = 8;
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    n = recvmsg(fd, &msg, MSG_PEEK | MSG_TRUNC);
    row("B1 recvmsg(MSG_PEEK|MSG_TRUNC, iov=8)", n);
    printf("   B  msg_flags=0x%x\n", msg.msg_flags);
    m = recv(fd, first, sizeof first, 0);
    printf("   B  peek left the frame? (plain %ld)\n", m);
    close(fd);

    /* C: trunc without the peek consumes and returns the full length */
    fd = pkt_socket(ETH_P_ALL);
    send_one(fd, 0x44);
    iov.iov_base = buf; iov.iov_len = 8;
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    n = recvmsg(fd, &msg, MSG_TRUNC);
    row("C1 recvmsg(MSG_TRUNC, iov=8)", n);
    printf("   C  msg_flags=0x%x\n", msg.msg_flags);
    m = recv(fd, first, sizeof first, MSG_DONTWAIT);
    printf("   C  consumed? (next plain %ld)\n", m);
    close(fd);

    /* D: a short plain receive */
    fd = pkt_socket(ETH_P_ALL);
    send_one(fd, 0x55);
    iov.iov_base = buf; iov.iov_len = 8;
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    n = recvmsg(fd, &msg, 0);
    row("D1 recvmsg(iov=8)", n);
    printf("   D  msg_flags=0x%x\n", msg.msg_flags);
    close(fd);

    /* E: a zero-length plain receive */
    fd = pkt_socket(ETH_P_ALL);
    send_one(fd, 0x66);
    iov.iov_base = buf; iov.iov_len = 0;
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    n = recvmsg(fd, &msg, 0);
    row("E1 recvmsg(iov=0)", n);
    printf("   E  msg_flags=0x%x\n", msg.msg_flags);
    m = recv(fd, first, sizeof first, MSG_DONTWAIT);
    printf("   E  consumed? (next plain %ld)\n", m);
    close(fd);

    /* F: a zero-length peek */
    fd = pkt_socket(ETH_P_ALL);
    send_one(fd, 0x77);
    iov.iov_base = buf; iov.iov_len = 0;
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    n = recvmsg(fd, &msg, MSG_PEEK);
    row("F1 recvmsg(MSG_PEEK, iov=0)", n);
    printf("   F  msg_flags=0x%x\n", msg.msg_flags);
    m = recv(fd, first, sizeof first, MSG_DONTWAIT);
    printf("   F  frame still there? (plain %ld)\n", m);
    close(fd);

    /* G: DONTWAIT peek on a queue holding a frame */
    fd = pkt_socket(ETH_P_ALL);
    send_one(fd, 0x88);
    n = recv(fd, buf, sizeof buf, MSG_PEEK | MSG_DONTWAIT);
    row("G1 recv(MSG_PEEK|MSG_DONTWAIT, 2048)", n);
    close(fd);
    return 0;
}
