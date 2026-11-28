/* recvmsg's data room: the caller's whole iovec chain, and a zero-length one.
 *
 * Item 72 named `recvmsg` with a zero-length data room as its own item, and the
 * kernel's receive side only ever fills the first non-empty iovec (`first_iovec`
 * in src/net/socket.rs). Before changing either, ask a current Linux what the
 * two shapes answer on the families this image reaches: UDP, TCP, AF_UNIX
 * stream and AF_UNIX datagram.
 *
 * Every answer is printed with the return value, the copy in each segment, the
 * syscall's errno and the `msg_flags` it wrote, so the pin can be built from
 * the table rather than from a sentence.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t fired;
static void on_alarm(int s) { (void)s; fired = 1; }

/* No SA_RESTART: a receive that the signal should end must see it. */
static void arm(int secs) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alarm;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0;
    sigaction(SIGALRM, &sa, NULL);
    fired = 0;
    alarm(secs);
}

static long now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1000L + ts.tv_nsec / 1000000L;
}

struct answer {
    ssize_t n;
    int err;
    int flags;
    socklen_t namelen;
    long ms;
};

/* Receive into a chain of `segs` segments, each `lens[i]` bytes long. The
 * buffers are the caller's; the chain is rebuilt per call so a case can use
 * any segmentation. */
static struct answer recv_chain(int fd, unsigned char bufs[][32], const size_t *lens,
                                int segs, int flags, struct sockaddr *name,
                                socklen_t *namelen) {
    struct iovec iov[8];
    struct msghdr msg;
    memset(&msg, 0, sizeof msg);
    for (int i = 0; i < segs; i++) {
        iov[i].iov_base = bufs[i];
        iov[i].iov_len = lens[i];
    }
    if (segs > 0) {
        msg.msg_iov = iov;
        msg.msg_iovlen = segs;
    }
    msg.msg_name = name;
    msg.msg_namelen = namelen ? *namelen : 0;

    struct answer a;
    long t0 = now_ms();
    errno = 0;
    a.n = recvmsg(fd, &msg, flags);
    a.err = errno;
    a.flags = msg.msg_flags;
    a.namelen = msg.msg_namelen;
    a.ms = now_ms() - t0;
    return a;
}

static void show(const char *what, struct answer a, unsigned char bufs[][32],
                 const size_t *lens, int segs) {
    if (a.n < 0) {
        printf("  %-44s = %zd (%s) after %ld ms, flags 0x%x\n", what, a.n,
               strerror(a.err), a.ms, a.flags);
        return;
    }
    printf("  %-44s = %zd after %ld ms, flags 0x%x", what, a.n, a.ms, a.flags);
    for (int i = 0; i < segs; i++) {
        printf(" [%d:", i);
        size_t n = lens[i] > 16 ? 16 : lens[i];
        for (size_t j = 0; j < n; j++) {
            unsigned char c = bufs[i][j];
            printf(c >= 32 && c < 127 ? "%c" : "\\x%02x", c);
        }
        printf("]");
    }
    puts("");
}

static size_t send_all(int fd, const void *data, size_t len) {
    ssize_t n = send(fd, data, len, 0);
    if (n < 0) {
        printf("    send: %s\n", strerror(errno));
        return 0;
    }
    return (size_t)n;
}

/* ---------------------------------------------------------------- UDP --- */

static int udp_receiver(struct sockaddr_in *out) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in a;
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    a.sin_port = 0;
    if (bind(fd, (struct sockaddr *)&a, sizeof a) < 0) { perror("bind"); exit(1); }
    socklen_t len = sizeof a;
    getsockname(fd, (struct sockaddr *)&a, &len);
    *out = a;
    return fd;
}

static int udp_sender(struct sockaddr_in to) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (connect(fd, (struct sockaddr *)&to, sizeof to) < 0) { perror("connect"); exit(1); }
    return fd;
}

static void probe_udp(void) {
    puts("== UDP ==");
    struct sockaddr_in to;
    int rx = udp_receiver(&to);
    int tx = udp_sender(to);
    unsigned char bufs[8][32];
    size_t lens[8];
    struct sockaddr_in from;
    socklen_t fromlen;

    memset(bufs, '.', sizeof bufs);

    /* A: a chain wider than the datagram, every segment filled. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    lens[0] = 5; lens[1] = 5; lens[2] = 5;
    fromlen = sizeof from;
    struct answer a = recv_chain(rx, bufs, lens, 3, 0, (struct sockaddr *)&from, &fromlen);
    show("12 into 5+5+5", a, bufs, lens, 3);
    printf("    msg_name %s:%u len %u\n", inet_ntoa(from.sin_addr), ntohs(from.sin_port), a.namelen);

    /* B: the chain is shorter than the datagram. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    lens[0] = 4; lens[1] = 4; lens[2] = 2;
    a = recv_chain(rx, bufs, lens, 3, 0, NULL, NULL);
    show("12 into 4+4+2", a, bufs, lens, 3);

    /* C: same, with MSG_TRUNC asked for. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    a = recv_chain(rx, bufs, lens, 3, MSG_TRUNC, NULL, NULL);
    show("12 into 4+4+2, MSG_TRUNC", a, bufs, lens, 3);

    /* D: two zero-length iovecs are a data room of zero. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    send_all(tx, "MNOPQRSTUVWX", 12);
    lens[0] = 0; lens[1] = 0;
    a = recv_chain(rx, bufs, lens, 2, 0, NULL, NULL);
    show("12 into 0+0", a, bufs, lens, 2);
    lens[0] = 12;
    a = recv_chain(rx, bufs, lens, 1, 0, NULL, NULL);
    show("  queued after that", a, bufs, lens, 1);

    /* E: no iovec array at all. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    send_all(tx, "MNOPQRSTUVWX", 12);
    a = recv_chain(rx, bufs, lens, 0, 0, NULL, NULL);
    show("12 into no iovec", a, bufs, lens, 0);
    lens[0] = 12;
    a = recv_chain(rx, bufs, lens, 1, 0, NULL, NULL);
    show("  queued after that", a, bufs, lens, 1);

    /* F: a zero-length room on an empty queue, non-blocking. */
    lens[0] = 0;
    a = recv_chain(rx, bufs, lens, 1, MSG_DONTWAIT, NULL, NULL);
    show("empty, 0 bytes, DONTWAIT", a, bufs, lens, 1);

    /* G: zero-length room with MSG_TRUNC. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    send_all(tx, "MNOPQRSTUVWX", 12);
    a = recv_chain(rx, bufs, lens, 1, MSG_TRUNC, NULL, NULL);
    show("12 into 0, MSG_TRUNC", a, bufs, lens, 1);
    lens[0] = 12;
    a = recv_chain(rx, bufs, lens, 1, 0, NULL, NULL);
    show("  queued after that", a, bufs, lens, 1);

    /* H: msg_name is still written for a zero-length room. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    lens[0] = 0;
    fromlen = sizeof from;
    memset(&from, 0, sizeof from);
    a = recv_chain(rx, bufs, lens, 1, 0, (struct sockaddr *)&from, &fromlen);
    show("12 into 0, with msg_name", a, bufs, lens, 1);
    printf("    msg_name %s:%u len %u\n", inet_ntoa(from.sin_addr), ntohs(from.sin_port), a.namelen);

    /* I: an unreadable segment after a readable one. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    {
        struct iovec iov[2];
        struct msghdr msg;
        iov[0].iov_base = bufs[0];
        iov[0].iov_len = 4;
        iov[1].iov_base = (void *)1;
        iov[1].iov_len = 4;
        memset(&msg, 0, sizeof msg);
        msg.msg_iov = iov;
        msg.msg_iovlen = 2;
        errno = 0;
        ssize_t n = recvmsg(rx, &msg, MSG_DONTWAIT);
        printf("  %-44s = %zd (%s), flags 0x%x\n", "12 into 4+bad4", n,
               n < 0 ? strerror(errno) : "ok", msg.msg_flags);
        lens[0] = 12;
        memset(bufs[0], 0, 32);
        errno = 0;
        n = recvmsg(rx, &(struct msghdr){
            .msg_iov = (struct iovec[]){{bufs[0], 12}}, .msg_iovlen = 1}, MSG_DONTWAIT);
        printf("  %-44s = %zd (%s) [%.*s]\n", "  queued after that", n,
               n < 0 ? strerror(errno) : "ok", n > 0 ? (int)n : 0, bufs[0]);
    }

    /* J: more iovecs than Linux's IOV_MAX. */
    {
        static struct iovec many[1025];
        static unsigned char one;
        for (int i = 0; i < 1025; i++) { many[i].iov_base = &one; many[i].iov_len = 0; }
        struct msghdr msg;
        memset(&msg, 0, sizeof msg);
        msg.msg_iov = many;
        msg.msg_iovlen = 1025;
        errno = 0;
        ssize_t n = recvmsg(rx, &msg, MSG_DONTWAIT);
        printf("  %-44s = %zd (%s)\n", "iovlen 1025", n, n < 0 ? strerror(errno) : "ok");
        errno = 0;
        n = send(rx, &one, 0, 0);
        printf("  %-44s = %zd (%s)\n", "  a zero-length send", n, n < 0 ? strerror(errno) : "ok");
    }

    /* J2: the iovec array itself is unreadable. */
    {
        struct msghdr msg;
        memset(&msg, 0, sizeof msg);
        msg.msg_iov = (void *)1;
        msg.msg_iovlen = 2;
        errno = 0;
        ssize_t n = recvmsg(rx, &msg, MSG_DONTWAIT);
        printf("  %-44s = %zd (%s)\n", "unreadable iovec array", n,
               n < 0 ? strerror(errno) : "ok");
    }

    /* J3: a single unreadable data room: is the datagram taken? */
    {
        send_all(tx, "ABCDEFGHIJKL", 12);
        struct msghdr msg;
        memset(&msg, 0, sizeof msg);
        msg.msg_iov = (struct iovec[]){{(void *)1, 4}};
        msg.msg_iovlen = 1;
        errno = 0;
        ssize_t n = recvmsg(rx, &msg, MSG_DONTWAIT);
        printf("  %-44s = %zd (%s)\n", "12 into one bad segment", n,
               n < 0 ? strerror(errno) : "ok");
        lens[0] = 12;
        memset(bufs[0], 0, 32);
        errno = 0;
        n = recvmsg(rx, &(struct msghdr){
            .msg_iov = (struct iovec[]){{bufs[0], 12}}, .msg_iovlen = 1}, MSG_DONTWAIT);
        printf("  %-44s = %zd (%s) [%.*s]\n", "  queued after that", n,
               n < 0 ? strerror(errno) : "ok", n > 0 ? (int)n : 0, bufs[0]);
    }

    /* K: a peek over a chain does not consume. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    lens[0] = 5; lens[1] = 5;
    a = recv_chain(rx, bufs, lens, 2, MSG_PEEK, NULL, NULL);
    show("12 into 5+5, MSG_PEEK", a, bufs, lens, 2);
    lens[0] = 12;
    a = recv_chain(rx, bufs, lens, 1, 0, NULL, NULL);
    show("  queued after the peek", a, bufs, lens, 1);

    close(tx);
    close(rx);
}

/* ---------------------------------------------------------------- TCP --- */

static int tcp_pair(int *tx_out) {
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a;
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    a.sin_port = 0;
    if (bind(l, (struct sockaddr *)&a, sizeof a) < 0) { perror("bind"); exit(1); }
    if (listen(l, 1) < 0) { perror("listen"); exit(1); }
    socklen_t len = sizeof a;
    getsockname(l, (struct sockaddr *)&a, &len);
    int tx = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(tx, (struct sockaddr *)&a, sizeof a) < 0) { perror("connect"); exit(1); }
    int rx = accept(l, NULL, NULL);
    close(l);
    *tx_out = tx;
    return rx;
}

static void probe_tcp(void) {
    puts("== TCP ==");
    int tx;
    int rx = tcp_pair(&tx);
    unsigned char bufs[8][32];
    size_t lens[8];
    memset(bufs, '.', sizeof bufs);

    /* A: all queued bytes into a wider chain. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    lens[0] = 5; lens[1] = 5; lens[2] = 5;
    struct answer a = recv_chain(rx, bufs, lens, 3, 0, NULL, NULL);
    show("12 into 5+5+5", a, bufs, lens, 3);

    /* B: a chain shorter than what is queued. */
    send_all(tx, "ABCDEFGHIJKLMNOPQRST", 20);
    lens[0] = 4; lens[1] = 4; lens[2] = 2;
    a = recv_chain(rx, bufs, lens, 3, 0, NULL, NULL);
    show("20 into 4+4+2", a, bufs, lens, 3);
    lens[0] = 32;
    a = recv_chain(rx, bufs, lens, 1, 0, NULL, NULL);
    show("  queued after that", a, bufs, lens, 1);

    /* C: a zero-length room with data queued. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    lens[0] = 0; lens[1] = 0;
    a = recv_chain(rx, bufs, lens, 2, 0, NULL, NULL);
    show("12 into 0+0", a, bufs, lens, 2);
    lens[0] = 12;
    a = recv_chain(rx, bufs, lens, 1, 0, NULL, NULL);
    show("  queued after that", a, bufs, lens, 1);

    /* D: zero-length room on an empty stream, non-blocking. */
    lens[0] = 0;
    a = recv_chain(rx, bufs, lens, 1, MSG_DONTWAIT, NULL, NULL);
    show("empty, 0 bytes, DONTWAIT", a, bufs, lens, 1);

    /* E: zero-length room on an empty stream, blocking, signal-ended. */
    arm(1);
    a = recv_chain(rx, bufs, lens, 1, 0, NULL, NULL);
    alarm(0);
    show("empty, 0 bytes, blocking", a, bufs, lens, 1);
    printf("    signal %s\n", fired ? "fired" : "did not fire");

    /* F: MSG_TRUNC over a chain: count it would copy, copy nothing. */
    send_all(tx, "ABCDEFGHIJKLMNOPQRST", 20);
    memset(bufs, '.', sizeof bufs);
    lens[0] = 4; lens[1] = 4; lens[2] = 2;
    a = recv_chain(rx, bufs, lens, 3, MSG_TRUNC, NULL, NULL);
    show("20 into 4+4+2, MSG_TRUNC", a, bufs, lens, 3);
    lens[0] = 32;
    a = recv_chain(rx, bufs, lens, 1, 0, NULL, NULL);
    show("  queued after that", a, bufs, lens, 1);

    /* G: a peek over a chain. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    lens[0] = 5; lens[1] = 5;
    a = recv_chain(rx, bufs, lens, 2, MSG_PEEK, NULL, NULL);
    show("12 into 5+5, MSG_PEEK", a, bufs, lens, 2);
    lens[0] = 12;
    a = recv_chain(rx, bufs, lens, 1, 0, NULL, NULL);
    show("  queued after the peek", a, bufs, lens, 1);

    /* H: an unreadable segment after a readable one. */
    send_all(tx, "ABCDEFGHIJKL", 12);
    {
        struct iovec iov[2];
        struct msghdr msg;
        iov[0].iov_base = bufs[0];
        iov[0].iov_len = 4;
        iov[1].iov_base = (void *)1;
        iov[1].iov_len = 8;
        memset(&msg, 0, sizeof msg);
        msg.msg_iov = iov;
        msg.msg_iovlen = 2;
        errno = 0;
        ssize_t n = recvmsg(rx, &msg, MSG_DONTWAIT);
        printf("  %-44s = %zd (%s), flags 0x%x\n", "12 into 4+bad8", n,
               n < 0 ? strerror(errno) : "ok", msg.msg_flags);
        lens[0] = 12;
        memset(bufs[0], 0, 32);
        errno = 0;
        n = recvmsg(rx, &(struct msghdr){
            .msg_iov = (struct iovec[]){{bufs[0], 12}}, .msg_iovlen = 1}, MSG_DONTWAIT);
        printf("  %-44s = %zd (%s) [%.*s]\n", "  queued after that", n,
               n < 0 ? strerror(errno) : "ok", n > 0 ? (int)n : 0, bufs[0]);
    }

    close(tx);
    close(rx);
}

/* ------------------------------------------------------------- AF_UNIX --- */

static void probe_unix(int type, const char *label) {
    printf("== AF_UNIX %s ==\n", label);
    int sv[2];
    if (socketpair(AF_UNIX, type, 0, sv) < 0) { perror("socketpair"); exit(1); }
    int rx = sv[0], tx = sv[1];
    unsigned char bufs[8][32];
    size_t lens[8];
    memset(bufs, '.', sizeof bufs);

    send_all(tx, "ABCDEFGHIJKL", 12);
    lens[0] = 5; lens[1] = 5; lens[2] = 5;
    struct answer a = recv_chain(rx, bufs, lens, 3, 0, NULL, NULL);
    show("12 into 5+5+5", a, bufs, lens, 3);

    send_all(tx, "ABCDEFGHIJKL", 12);
    lens[0] = 4; lens[1] = 4; lens[2] = 2;
    a = recv_chain(rx, bufs, lens, 3, 0, NULL, NULL);
    show("12 into 4+4+2", a, bufs, lens, 3);
    lens[0] = 12;
    a = recv_chain(rx, bufs, lens, 1, MSG_DONTWAIT, NULL, NULL);
    show("  queued after that", a, bufs, lens, 1);

    send_all(tx, "ABCDEFGHIJKL", 12);
    lens[0] = 0; lens[1] = 0;
    a = recv_chain(rx, bufs, lens, 2, 0, NULL, NULL);
    show("12 into 0+0", a, bufs, lens, 2);
    lens[0] = 12;
    a = recv_chain(rx, bufs, lens, 1, MSG_DONTWAIT, NULL, NULL);
    show("  queued after that", a, bufs, lens, 1);

    lens[0] = 0;
    a = recv_chain(rx, bufs, lens, 1, MSG_DONTWAIT, NULL, NULL);
    show("empty, 0 bytes, DONTWAIT", a, bufs, lens, 1);

    /* A zero-length stream receive on an empty queue, blocking. */
    if (type == SOCK_STREAM) {
        arm(1);
        a = recv_chain(rx, bufs, lens, 1, 0, NULL, NULL);
        alarm(0);
        show("empty, 0 bytes, blocking", a, bufs, lens, 1);
        printf("    signal %s\n", fired ? "fired" : "did not fire");
    }

    if (type == SOCK_STREAM) {
        send_all(tx, "ABCDEFGHIJKLMNOPQRST", 20);
        memset(bufs, '.', sizeof bufs);
        lens[0] = 4; lens[1] = 4; lens[2] = 2;
        a = recv_chain(rx, bufs, lens, 3, MSG_TRUNC, NULL, NULL);
        show("20 into 4+4+2, MSG_TRUNC", a, bufs, lens, 3);
        lens[0] = 32;
        a = recv_chain(rx, bufs, lens, 1, 0, NULL, NULL);
        show("  queued after that", a, bufs, lens, 1);

        /* sendmsg's side of the iovec-count rule. */
        {
            static struct iovec many[1025];
            static unsigned char one;
            for (int i = 0; i < 1025; i++) { many[i].iov_base = &one; many[i].iov_len = 0; }
            struct msghdr msg;
            memset(&msg, 0, sizeof msg);
            msg.msg_iov = many;
            msg.msg_iovlen = 1025;
            errno = 0;
            ssize_t n = sendmsg(tx, &msg, 0);
            printf("  %-44s = %zd (%s)\n", "sendmsg iovlen 1025", n,
                   n < 0 ? strerror(errno) : "ok");
        }
    }

    close(tx);
    close(rx);
}

int main(void) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    printf("pid %d, iov_max %ld\n", getpid(), sysconf(_SC_IOV_MAX));
    probe_udp();
    probe_tcp();
    probe_unix(SOCK_STREAM, "stream");
    probe_unix(SOCK_DGRAM, "datagram");
    return 0;
}
