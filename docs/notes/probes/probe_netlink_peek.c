// What does Linux's netlink receive hand a caller that asks to look without
// taking, or to be told the message's own length?
//
// `docs/uapi/` §5.2's item 76 left the family named - "`NETLINK`, `AF_PACKET`
// and vsock peeks" - and this kernel's netlink door ignores the flag word
// entirely: `recvfrom` there pops the front answer whatever `MSG_PEEK` says,
// and copies `min(len, msg.len())` whatever `MSG_TRUNC` says. Both are
// measured here on a current host, one row per door, over a `RTM_GETLINK`
// dump on a `NETLINK_ROUTE` socket - a dump so that the queue holds several
// messages and "was the front one taken?" is answered by *which* message the
// next plain receive returns, not by an empty-queue `EAGAIN` alone.
//
//   A  `recvmsg(MSG_PEEK)` full buffer: count, then a plain receive
//   B  `MSG_PEEK|MSG_TRUNC` through an 8-byte buffer: the return vs the copy
//   C  `MSG_TRUNC` without the peek, through 8 bytes: return, consume, msg_flags
//   D  a short plain receive through 8 bytes: return and msg_flags
//   E  a zero-length buffer, `MSG_PEEK`: return, and is the front still there?
//   F  a zero-length buffer, plain: return, and was the front consumed?
//   G  `recvfrom(MSG_PEEK)` (the door without `msg_flags`)
//   H  `MSG_DONTWAIT` on an empty queue after the dump is drained
//
//   cc -O0 -o probe_netlink_peek probe_netlink_peek.c && ./probe_netlink_peek
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>

static void row(const char *what, long rc) {
    int e = errno;
    if (rc >= 0)
        printf("%-58s rc=%ld\n", what, rc);
    else
        printf("%-58s rc=%ld errno=%d (%s)\n", what, rc, e, strerror(e));
}

static int nl_socket(void) {
    int fd = socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE);
    if (fd < 0) {
        perror("socket(AF_NETLINK)");
        return -1;
    }
    struct sockaddr_nl sa;
    memset(&sa, 0, sizeof sa);
    sa.nl_family = AF_NETLINK;
    sa.nl_pid = (unsigned)getpid();
    if (bind(fd, (struct sockaddr *)&sa, sizeof sa) != 0)
        perror("bind");
    return fd;
}

/// Queue the answers to one `RTM_GETLINK` dump. Returns 0 on success.
static int queue_dump(int fd) {
    struct {
        struct nlmsghdr hdr;
        struct ifinfomsg ifi;
    } req;
    memset(&req, 0, sizeof req);
    req.hdr.nlmsg_len = sizeof req;
    req.hdr.nlmsg_type = RTM_GETLINK;
    req.hdr.nlmsg_flags = NLM_F_REQUEST | NLM_F_DUMP;
    req.hdr.nlmsg_seq = 1;
    req.ifi.ifi_family = AF_UNSPEC;
    if (send(fd, &req, sizeof req, 0) < 0) {
        perror("send dump");
        return -1;
    }
    return 0;
}

/// A plain receive that says which message it got (seq is always 1 for a dump,
/// so the *message type* and length are the identity here) and how many bytes.
static long plain_recv(int fd, char *out, size_t len) {
    return recv(fd, out, len, 0);
}

static unsigned short msg_type(const char *p, size_t n) {
    if (n < sizeof(struct nlmsghdr)) return 0;
    struct nlmsghdr h;
    memcpy(&h, p, sizeof h);
    return h.nlmsg_type;
}

int main(void) {
    printf("== netlink: recvfrom / recvmsg over a RTM_GETLINK dump ==\n");
    char buf[8192], first[8192], second[8192];
    int fd;
    long n, m;

    /* A: a peek answers a count, and the next plain receive is the same one */
    fd = nl_socket(); queue_dump(fd);
    n = recv(fd, first, sizeof first, MSG_PEEK);
    row("A1 recv(MSG_PEEK, 8192)", n);
    m = plain_recv(fd, second, sizeof second);
    row("A2 recv(plain) afterwards", m);
    printf("   A  same message? %s (type %u vs %u, len %ld vs %ld)\n",
           n == m && memcmp(first, second, (size_t)n) == 0 ? "yes" : "NO",
           msg_type(first, (size_t)n), msg_type(second, (size_t)m), n, m);
    close(fd);

    /* B: peek + trunc through 8 bytes: the return is the message's own length */
    fd = nl_socket(); queue_dump(fd);
    struct iovec iov = { .iov_base = buf, .iov_len = 8 };
    struct msghdr msg;
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    n = recvmsg(fd, &msg, MSG_PEEK | MSG_TRUNC);
    row("B1 recvmsg(MSG_PEEK|MSG_TRUNC, iov=8)", n);
    printf("   B  msg_flags=0x%x\n", msg.msg_flags);
    m = plain_recv(fd, second, sizeof second);
    printf("   B  peek left the front? %s (plain %ld, type %u)\n",
           m == n && msg_type(second, (size_t)m) == msg_type(buf, 8) ? "yes" : "check",
           m, msg_type(second, (size_t)m));
    close(fd);

    /* C: trunc without peek consumes and returns the full length */
    fd = nl_socket(); queue_dump(fd);
    memset(&msg, 0, sizeof msg);
    iov.iov_base = buf; iov.iov_len = 8;
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    n = recvmsg(fd, &msg, MSG_TRUNC);
    row("C1 recvmsg(MSG_TRUNC, iov=8)", n);
    printf("   C  msg_flags=0x%x\n", msg.msg_flags);
    m = plain_recv(fd, second, sizeof second);
    printf("   C  was it consumed? (next plain %ld, type %u)\n", m, msg_type(second, (size_t)m));
    close(fd);

    /* D: a short plain receive */
    fd = nl_socket(); queue_dump(fd);
    memset(&msg, 0, sizeof msg);
    iov.iov_base = buf; iov.iov_len = 8;
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    n = recvmsg(fd, &msg, 0);
    row("D1 recvmsg(iov=8)", n);
    printf("   D  msg_flags=0x%x\n", msg.msg_flags);
    m = plain_recv(fd, second, sizeof second);
    printf("   D  consumed? (next plain %ld)\n", m);
    close(fd);

    /* E: a zero-length peek */
    fd = nl_socket(); queue_dump(fd);
    memset(&msg, 0, sizeof msg);
    iov.iov_base = buf; iov.iov_len = 0;
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    n = recvmsg(fd, &msg, MSG_PEEK);
    row("E1 recvmsg(MSG_PEEK, iov=0)", n);
    printf("   E  msg_flags=0x%x\n", msg.msg_flags);
    m = plain_recv(fd, second, sizeof second);
    printf("   E  front still there? (plain %ld)\n", m);
    close(fd);

    /* F: a zero-length plain receive */
    fd = nl_socket(); queue_dump(fd);
    memset(&msg, 0, sizeof msg);
    iov.iov_base = buf; iov.iov_len = 0;
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    n = recvmsg(fd, &msg, 0);
    row("F1 recvmsg(iov=0)", n);
    printf("   F  msg_flags=0x%x\n", msg.msg_flags);
    m = plain_recv(fd, second, sizeof second);
    printf("   F  consumed? (next plain %ld)\n", m);
    close(fd);

    /* G: recvfrom's peek, through a buffer that fits */
    fd = nl_socket(); queue_dump(fd);
    n = recvfrom(fd, buf, sizeof buf, MSG_PEEK, NULL, NULL);
    row("G1 recvfrom(MSG_PEEK, 8192)", n);
    m = plain_recv(fd, second, sizeof second);
    printf("   G  same message? %s (plain %ld)\n",
           m == n && memcmp(buf, second, (size_t)n) == 0 ? "yes" : "NO", m);
    close(fd);

    /* H: drain the dump, then DONTWAIT */
    fd = nl_socket(); queue_dump(fd);
    int rounds = 0;
    while ((n = recv(fd, buf, sizeof buf, MSG_DONTWAIT)) > 0) rounds++;
    n = recv(fd, buf, sizeof buf, MSG_DONTWAIT);
    row("H1 recv(MSG_DONTWAIT) on the drained queue", n);
    printf("   H  messages drained: %d\n", rounds);
    close(fd);
    return 0;
}
