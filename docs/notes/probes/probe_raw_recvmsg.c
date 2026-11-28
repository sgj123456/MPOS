// What does Linux hand a raw socket's receive doors, measured on a host that
// holds CAP_NET_RAW?
//
// `docs/uapi/` §5.1 item 73 left two receive shapes named rather than claimed,
// and both of them are this family's: a **raw** socket's zero-length data room
// kept the `EINVAL` it had always given, and its `MSG_PEEK` kept `EOPNOTSUPP`,
// because the host that contract was measured on holds no `CAP_NET_RAW` and the
// probe could not open the door at all. This program opens it: it unshares a
// user namespace (which hands the caller the whole capability set inside it)
// and a network namespace of its own (whose owner is that user namespace, so
// `ns_capable(CAP_NET_RAW)` is true there), brings `lo` up, and sends itself
// ICMP echo *replies* on the loopback - a type the kernel's own ICMP path does
// not answer, so one send is exactly one packet on the raw socket's queue.
//
// Every row below is one queued packet and one door:
//
//   A  a zero-length data room, blocking, packet queued
//   B  was that packet consumed, or only looked at?
//   C  a zero-length data room with `MSG_DONTWAIT`, queue empty
//   D  a zero-length data room, blocking, queue empty (a signal ends it)
//   E  no iovec at all (`msg_iovlen = 0`)
//   F  a 4-byte segment against a 36-byte packet
//   G  the same 4-byte segment with `MSG_TRUNC` asked for
//   H  `MSG_PEEK` through a full-size segment
//   I  `MSG_PEEK` through a zero-length room
//   J  a chain (4 + 4 + 28) against the 36-byte packet
//   K  a chain whose second segment is unwritable
//   L  `msg_iovlen` one past `UIO_MAXIOV`
//   M  the sender's name in `msg_name`
//   N  `IP_RECVTTL` with a buffer that truncates the packet
//
//   cc -O0 -o probe_raw_recvmsg probe_raw_recvmsg.c && ./probe_raw_recvmsg
#define _GNU_SOURCE
#include <errno.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <poll.h>
#include <linux/if.h>
#include <unistd.h>

#define IOV_MAX_SEEN 1024

static int raw_fd = -1;

/// One queued packet: 20 bytes of IPv4 header + 16 of ICMP.
#define PKT 36

static void row(const char *what, long rc) {
    int e = errno;
    if (rc >= 0) {
        printf("  %-64s -> %ld\n", what, rc);
    } else {
        printf("  %-64s -> -1 errno %d (%s)\n", what, e, strerror(e));
    }
    fflush(stdout);
}

static unsigned short cksum(const void *buf, int len) {
    const unsigned short *p = buf;
    unsigned int sum = 0;
    for (; len > 1; len -= 2)
        sum += *p++;
    if (len == 1)
        sum += *(const unsigned char *)p;
    while (sum >> 16)
        sum = (sum & 0xffff) + (sum >> 16);
    return ~sum;
}

/// Bring `lo` up inside the network namespace this probe unshared.
static void lo_up(void) {
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    struct ifreq ifr;
    memset(&ifr, 0, sizeof ifr);
    strcpy(ifr.ifr_name, "lo");
    ifr.ifr_flags = IFF_UP | IFF_RUNNING;
    if (ioctl(s, SIOCSIFFLAGS, &ifr) != 0)
        row("bring lo up", -1);
    close(s);
}

/// Queue exactly one packet: an ICMP echo *reply*, a type the kernel's ICMP
/// input does not answer, so the send is not followed by a second packet.
static void queue_one(void) {
    unsigned char icmp[16];
    memset(icmp, 0, sizeof icmp);
    icmp[0] = 0; /* echo reply */
    icmp[1] = 0;
    icmp[4] = 0xBE; /* id */
    icmp[5] = 0xEF;
    icmp[6] = 0x00; /* seq */
    icmp[7] = 0x01;
    for (int i = 8; i < 16; i++)
        icmp[i] = 'A' + (i - 8);
    unsigned short c = cksum(icmp, sizeof icmp);
    icmp[2] = c >> 8;
    icmp[3] = c & 0xff;
    struct sockaddr_in to;
    memset(&to, 0, sizeof to);
    to.sin_family = AF_INET;
    to.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    long n = sendto(raw_fd, icmp, sizeof icmp, 0, (struct sockaddr *)&to, sizeof to);
    if (n != sizeof icmp)
        row("  sendto one echo reply", n);
}

static void wait_readable(void) {
    struct pollfd p = {raw_fd, POLLIN, 0};
    for (int i = 0; i < 200; i++) {
        int r = poll(&p, 1, 50);
        if (r > 0 && (p.revents & POLLIN))
            return;
    }
    printf("  !! nothing ever became readable\n");
    fflush(stdout);
}

/// Bytes still queued, as `FIONREAD` counts them.
static int queued(void) {
    int n = 0;
    if (ioctl(raw_fd, FIONREAD, &n) != 0)
        return -1;
    return n;
}

static volatile sig_atomic_t alarmed;

static void on_alrm(int sig) {
    (void)sig;
    alarmed = 1;
}

/// One `recvmsg`, its answer in full: the return, `msg_flags`, and whether the
/// queue still holds anything afterwards.
static long recvmsg_shape(const char *what, struct iovec *iov, int iovlen,
                          int flags, int control) {
    unsigned char cbuf[64];
    struct msghdr hdr;
    struct sockaddr_in name;
    memset(&hdr, 0, sizeof hdr);
    memset(&name, 0, sizeof name);
    hdr.msg_iov = iov;
    hdr.msg_iovlen = iovlen;
    hdr.msg_name = &name;
    hdr.msg_namelen = sizeof name;
    if (control) {
        hdr.msg_control = cbuf;
        hdr.msg_controllen = sizeof cbuf;
    }
    errno = 0;
    long n = recvmsg(raw_fd, &hdr, flags);
    int e = errno;
    int left = queued();
    printf("  %-52s -> %ld", what, n);
    if (n < 0)
        printf(" errno %d (%s)", e, strerror(e));
    else
        printf(" flags=0x%x", hdr.msg_flags);
    printf(", queue=%d", left);
    if (control)
        printf(", controllen=%u", hdr.msg_controllen);
    printf("\n");
    fflush(stdout);
    return n;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("=== probe_raw_recvmsg: uid %d, CAP_NET_RAW from a user ns ===\n", getuid());
    fflush(stdout);
    if (syscall(SYS_unshare, CLONE_NEWUSER | CLONE_NEWNET) != 0) {
        row("unshare(CLONE_NEWUSER|CLONE_NEWNET)", -1);
        return 1;
    }
    lo_up();
    raw_fd = socket(AF_INET, SOCK_RAW, IPPROTO_ICMP);
    if (raw_fd < 0) {
        row("socket(AF_INET, SOCK_RAW, IPPROTO_ICMP)", raw_fd);
        return 1;
    }
    printf("--- the packet this door is handed ---\n");
    queue_one();
    wait_readable();
    unsigned char whole[512];
    struct iovec all = {whole, sizeof whole};
    recvmsg_shape("a full-size segment first", &all, 1, 0, 0);

    printf("--- A: a zero-length data room, packet queued ---\n");
    queue_one();
    wait_readable();
    unsigned char scratch[64];
    struct iovec zero = {scratch, 0};
    recvmsg_shape("recvmsg, one segment of length 0", &zero, 1, 0, 0);

    printf("--- B: was it consumed? ---\n");
    recvmsg_shape("the next receive, MSG_DONTWAIT, full segment", &all, 1,
                  MSG_DONTWAIT, 0);

    printf("--- C: a zero-length room, MSG_DONTWAIT, queue empty ---\n");
    recvmsg_shape("recvmsg, zero-length, MSG_DONTWAIT", &zero, 1, MSG_DONTWAIT,
                  0);

    printf("--- D: a zero-length room, blocking, queue empty ---\n");
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alrm;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0; /* no SA_RESTART: the wait must end, not resume */
    sigaction(SIGALRM, &sa, NULL);
    alarm(1);
    struct iovec none = {NULL, 0};
    errno = 0;
    long n = recvmsg(raw_fd, &(struct msghdr){.msg_iov = &none, .msg_iovlen = 1}, 0);
    row("recvmsg, zero-length, blocking (1s alarm)", n);
    alarm(0);

    printf("--- E: no iovec at all ---\n");
    queue_one();
    wait_readable();
    errno = 0;
    n = recvmsg(raw_fd, &(struct msghdr){.msg_iov = NULL, .msg_iovlen = 0}, 0);
    row("recvmsg, msg_iovlen = 0", n);
    recvmsg_shape("  then a full segment, MSG_DONTWAIT", &all, 1, MSG_DONTWAIT, 0);

    printf("--- F: a 4-byte segment against the 36-byte packet ---\n");
    queue_one();
    wait_readable();
    struct iovec four = {scratch, 4};
    recvmsg_shape("recvmsg, 4-byte segment", &four, 1, 0, 0);

    printf("--- G: the same, with MSG_TRUNC asked for ---\n");
    queue_one();
    wait_readable();
    recvmsg_shape("recvmsg, 4-byte segment, MSG_TRUNC", &four, 1, MSG_TRUNC, 0);

    printf("--- H: MSG_PEEK through a full-size segment ---\n");
    queue_one();
    wait_readable();
    recvmsg_shape("recvmsg, MSG_PEEK, full segment", &all, 1, MSG_PEEK, 0);
    recvmsg_shape("  again, MSG_PEEK", &all, 1, MSG_PEEK, 0);
    recvmsg_shape("  then an ordinary receive", &all, 1, 0, 0);
    recvmsg_shape("  then one more, MSG_DONTWAIT", &all, 1, MSG_DONTWAIT, 0);

    printf("--- I: MSG_PEEK through a zero-length room ---\n");
    queue_one();
    wait_readable();
    recvmsg_shape("recvmsg, MSG_PEEK, zero-length", &zero, 1, MSG_PEEK, 0);
    recvmsg_shape("  then an ordinary receive", &all, 1, MSG_DONTWAIT, 0);

    printf("--- O: a zero-length room with MSG_TRUNC asked for ---\n");
    queue_one();
    wait_readable();
    recvmsg_shape("recvmsg, zero-length, MSG_TRUNC", &zero, 1, MSG_TRUNC, 0);
    recvmsg_shape("  the next receive, MSG_DONTWAIT, full segment", &all, 1,
                  MSG_DONTWAIT, 0);

    printf("--- P: MSG_PEEK + MSG_TRUNC + a zero-length room ---\n");
    queue_one();
    wait_readable();
    recvmsg_shape("recvmsg, MSG_PEEK|MSG_TRUNC, zero-length", &zero, 1,
                  MSG_PEEK | MSG_TRUNC, 0);
    recvmsg_shape("  then an ordinary receive", &all, 1, MSG_DONTWAIT, 0);

    printf("--- J: a chain (4 + 4 + 28) ---\n");
    queue_one();
    wait_readable();
    unsigned char a[4], b[4], c[28];
    struct iovec chain[3] = {{a, 4}, {b, 4}, {c, 28}};
    errno = 0;
    struct msghdr h3;
    memset(&h3, 0, sizeof h3);
    h3.msg_iov = chain;
    h3.msg_iovlen = 3;
    long cn = recvmsg(raw_fd, &h3, 0);
    printf("  chain 4+4+28                                -> %ld", cn);
    if (cn >= 0) {
        printf(" [%02x %02x %02x %02x | %02x %02x %02x %02x |", a[0], a[1], a[2],
               a[3], b[0], b[1], b[2], b[3]);
        for (int i = 0; i < 12; i++)
            printf(" %02x", c[i]);
        printf(" ...]");
    }
    printf("\n");
    fflush(stdout);

    printf("--- K: a chain whose second segment is unwritable ---\n");
    queue_one();
    wait_readable();
    long page = sysconf(_SC_PAGESIZE);
    char *guard = mmap(NULL, page, PROT_READ | PROT_WRITE,
                       MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    mprotect(guard, page, PROT_NONE);
    unsigned char head[4];
    struct iovec bad[2] = {{head, 4}, {guard, 4}};
    errno = 0;
    struct msghdr h4;
    memset(&h4, 0, sizeof h4);
    h4.msg_iov = bad;
    h4.msg_iovlen = 2;
    long bn = recvmsg(raw_fd, &h4, 0);
    row("chain 4 + PROT_NONE", bn);
    recvmsg_shape("  the next receive, MSG_DONTWAIT, full segment", &all, 1,
                  MSG_DONTWAIT, 0);

    printf("--- L: msg_iovlen one past UIO_MAXIOV ---\n");
    static struct iovec many[IOV_MAX_SEEN + 2];
    for (int i = 0; i < IOV_MAX_SEEN + 2; i++) {
        many[i].iov_base = scratch;
        many[i].iov_len = 0;
    }
    queue_one();
    wait_readable();
    struct msghdr h5;
    memset(&h5, 0, sizeof h5);
    h5.msg_iov = many;
    h5.msg_iovlen = IOV_MAX_SEEN + 1;
    errno = 0;
    long ln = recvmsg(raw_fd, &h5, 0);
    row("recvmsg, 1025 segments of length 0", ln);
    recvmsg_shape("  the next receive, MSG_DONTWAIT, full segment", &all, 1,
                  MSG_DONTWAIT, 0);

    printf("--- M: the sender's name in msg_name ---\n");
    queue_one();
    wait_readable();
    struct msghdr h6;
    struct sockaddr_in nm;
    memset(&h6, 0, sizeof h6);
    memset(&nm, 0, sizeof nm);
    h6.msg_iov = &all;
    h6.msg_iovlen = 1;
    h6.msg_name = &nm;
    h6.msg_namelen = sizeof nm;
    errno = 0;
    n = recvmsg(raw_fd, &h6, 0);
    char ip[64];
    inet_ntop(AF_INET, &nm.sin_addr, ip, sizeof ip);
    printf("  msg_name                                      -> %s:%d (namelen=%u)\n",
           n >= 0 ? ip : "-", ntohs(nm.sin_port), h6.msg_namelen);
    fflush(stdout);

    printf("--- N: IP_RECVTTL with a buffer that truncates ---\n");
    int one = 1;
    if (setsockopt(raw_fd, IPPROTO_IP, IP_RECVTTL, &one, sizeof one) != 0)
        row("setsockopt(IP_RECVTTL)", -1);
    queue_one();
    wait_readable();
    struct msghdr h7;
    struct {struct cmsghdr h; int ttl;} ctl;
    memset(&h7, 0, sizeof h7);
    h7.msg_iov = &four;
    h7.msg_iovlen = 1;
    h7.msg_control = &ctl;
    h7.msg_controllen = sizeof ctl;
    errno = 0;
    n = recvmsg(raw_fd, &h7, 0);
    printf("  recvmsg, 4-byte segment + control room        -> %ld", n);
    if (n >= 0) {
        printf(" flags=0x%x controllen=%u cmsg_len=%u level=%d type=%d ttl=%d",
               h7.msg_flags, h7.msg_controllen, ctl.h.cmsg_len, ctl.h.cmsg_level,
               ctl.h.cmsg_type, ctl.ttl);
        printf("  raw:");
        for (unsigned i = 0; i < h7.msg_controllen && i < 32; i++)
            printf(" %02x", ((unsigned char *)&ctl)[i]);
    }
    printf("\n");
    fflush(stdout);
    recvmsg_shape("  then an ordinary receive (is a packet left?)", &all, 1,
                  MSG_DONTWAIT, 0);

    printf("--- done ---\n");
    close(raw_fd);
    return 0;
}
