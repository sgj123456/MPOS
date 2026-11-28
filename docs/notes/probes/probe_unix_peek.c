/* What MSG_PEEK answers on an AF_UNIX socket, in each of the three data shapes
 * this kernel serves: a SOCK_DGRAM pair (messages), a SOCK_SEQPACKET pair
 * (connected, also messages here), and a SOCK_STREAM pair (bytes).
 *
 * The questions are the ones a caller's code branches on:
 *
 *  - a short peek: does it cut the message (dgram) / the stream?
 *  - MSG_TRUNC: is the answer the message's own length, and is anything copied?
 *  - a zero-length peek: does it consume, and what does TRUNC answer?
 *  - an empty queue, non-blocking and blocking: EAGAIN, and EINTR on a signal.
 *  - recvmsg: msg_flags on a short peek (MSG_TRUNC set unasked?).
 *  - SO_PASSCRED: does a peek deliver SCM_CREDENTIALS, and does the read after
 *    it deliver them again?
 *  - SCM_RIGHTS: does a peek deliver the descriptors, and does a later read
 *    deliver them again or take them?
 *  - EOF on a stream: does a peek see 0?
 *
 * A sixth section repeats the two receive shapes through recvmsg with source
 * slots, because name reporting on a peek is its own question.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static void ck(const char *what, long got, long want)
{
    printf("%-58s got %ld want %ld %s\n", what, got, want,
           got == want ? "" : "  <-- DIFF");
}

static volatile int alarms;
static void on_alarm(int s) { (void)s; alarms++; }

static int pair_of(int type)
{
    int sv[2];
    if (socketpair(AF_UNIX, type, 0, sv)) { perror("socketpair"); exit(1); }
    return sv[0] == -1 ? -1 : sv[0];
}

static void drain(int a)
{
    char buf[64];
    while (recv(a, buf, sizeof buf, MSG_DONTWAIT) > 0) {}
}

static void dgram_section(void)
{
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, sv)) { perror("socketpair dgram"); exit(1); }
    char buf[64];
    printf("\n== SOCK_DGRAM pair ==\n");

    send(sv[0], "012345", 6, 0);
    memset(buf, 'x', sizeof buf);
    ssize_t n = recv(sv[1], buf, 3, MSG_PEEK);
    ck("dgram peek 3 of 6 -> count", n, 3);
    printf("   bytes: %.3s\n", buf);
    n = recv(sv[1], buf, 16, MSG_PEEK);
    ck("dgram peek 16 after short peek -> whole", n, 6);
    printf("   bytes: %.6s\n", buf);
    n = recv(sv[1], buf, 16, 0);
    ck("dgram read after peeks -> whole", n, 6);
    printf("   bytes: %.6s\n", buf);

    send(sv[0], "012345", 6, 0);
    memset(buf, 'x', sizeof buf);
    n = recv(sv[1], buf, 3, MSG_PEEK | MSG_TRUNC);
    ck("dgram peek 3|TRUNC -> own length", n, 6);
    printf("   bytes copied: %.3s\n", buf);
    n = recv(sv[1], buf, 16, 0);
    ck("dgram read after TRUNC peek -> whole", n, 6);

    send(sv[0], "012345", 6, 0);
    n = recv(sv[1], buf, 0, MSG_PEEK);
    ck("dgram zero-length peek -> 0", n, 0);
    n = recv(sv[1], buf, 0, MSG_PEEK | MSG_TRUNC);
    ck("dgram zero-length peek|TRUNC -> own length", n, 6);
    n = recv(sv[1], buf, 16, 0);
    ck("dgram read after zero peeks -> whole", n, 6);

    errno = 0;
    n = recv(sv[1], buf, 16, MSG_PEEK | MSG_DONTWAIT);
    ck("dgram empty peek|DONTWAIT -> -1", n, -1);
    printf("   errno %d (EAGAIN %d)\n", errno, EAGAIN);

    /* A short non-peek read, for the msg_flags comparison below. */
    send(sv[0], "abcdef", 6, 0);
    struct msghdr mh;
    struct iovec iov;
    char small[3];
    memset(&mh, 0, sizeof mh);
    iov.iov_base = small;
    iov.iov_len = 3;
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    n = recvmsg(sv[1], &mh, 0);
    ck("dgram short recvmsg -> 3", n, 3);
    printf("   msg_flags %#x (MSG_TRUNC %#x)\n", mh.msg_flags, MSG_TRUNC);
    drain(sv[1]);

    /* A short peek through recvmsg, the same queue shape. */
    send(sv[0], "abcdef", 6, 0);
    memset(&mh, 0, sizeof mh);
    iov.iov_base = small;
    iov.iov_len = 3;
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    n = recvmsg(sv[1], &mh, MSG_PEEK);
    ck("dgram short recvmsg|PEEK -> 3", n, 3);
    printf("   msg_flags %#x\n", mh.msg_flags);
    n = recv(sv[1], buf, 16, 0);
    ck("dgram read after short peek -> whole", n, 6);

    /* The source name on a peek, from a named peer. */
    send(sv[0], "named", 5, 0);
    memset(&mh, 0, sizeof mh);
    char one[8];
    struct sockaddr_un {
        unsigned short sun_family;
        char sun_path[108];
    } from;
    memset(&from, 0, sizeof from);
    iov.iov_base = one;
    iov.iov_len = sizeof one;
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    mh.msg_name = &from;
    mh.msg_namelen = sizeof from;
    n = recvmsg(sv[1], &mh, MSG_PEEK);
    ck("dgram named peek -> 5", n, 5);
    printf("   namelen %u family %u\n", mh.msg_namelen, from.sun_family);
    recv(sv[1], buf, 16, 0);
    close(sv[0]); close(sv[1]);
}

static void seqpacket_section(void)
{
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_SEQPACKET, 0, sv)) { perror("socketpair seqpacket"); exit(1); }
    char buf[64];
    printf("\n== SOCK_SEQPACKET pair ==\n");
    send(sv[0], "012345", 6, 0);
    ssize_t n = recv(sv[1], buf, 3, MSG_PEEK);
    ck("seqpacket peek 3 of 6 -> 3", n, 3);
    n = recv(sv[1], buf, 16, MSG_PEEK);
    ck("seqpacket peek 16 -> whole", n, 6);
    n = recv(sv[1], buf, 3, MSG_PEEK | MSG_TRUNC);
    ck("seqpacket peek 3|TRUNC -> own length", n, 6);
    n = recv(sv[1], buf, 16, 0);
    ck("seqpacket read after peeks -> whole", n, 6);
    close(sv[0]); close(sv[1]);
}

static void stream_section(void)
{
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv)) { perror("socketpair stream"); exit(1); }
    char buf[64];
    printf("\n== SOCK_STREAM pair ==\n");

    write(sv[0], "0123456789", 10);
    memset(buf, 'x', sizeof buf);
    ssize_t n = recv(sv[1], buf, 3, MSG_PEEK);
    ck("stream peek 3 of 10 -> 3", n, 3);
    printf("   bytes: %.3s\n", buf);
    n = recv(sv[1], buf, 16, MSG_PEEK);
    ck("stream peek 16 -> 10", n, 10);
    n = recv(sv[1], buf, 0, MSG_PEEK);
    ck("stream zero-length peek -> 0", n, 0);
    n = recv(sv[1], buf, 16, 0);
    ck("stream read after peeks -> 10", n, 10);

    write(sv[0], "0123456789", 10);
    memset(buf, 'x', sizeof buf);
    n = recv(sv[1], buf, 3, MSG_PEEK | MSG_TRUNC);
    ck("stream peek 3|TRUNC behaves like a plain peek", n, 3);
    printf("   bytes copied: %.3s\n", buf);
    n = recv(sv[1], buf, 16, MSG_PEEK);
    ck("stream peek after TRUNC peek -> whole", n, 10);
    n = recv(sv[1], buf, 100, MSG_PEEK | MSG_TRUNC);
    printf("stream peek 100|TRUNC -> %zd\n", n);
    n = recv(sv[1], buf, 16, 0);
    ck("stream read after TRUNC peeks -> 10", n, 10);

    /* A non-peek MSG_TRUNC: the count, and what it does to the queue. */
    write(sv[0], "0123456789", 10);
    n = recv(sv[1], buf, 3, MSG_TRUNC);
    printf("stream non-peek 3|TRUNC -> %zd\n", n);
    n = recv(sv[1], buf, 16, MSG_DONTWAIT);
    printf("stream queue after non-peek 3|TRUNC -> %zd (EAGAIN? %d)\n", n, errno);
    write(sv[0], "0123456789", 10);
    n = recv(sv[1], buf, 100, MSG_TRUNC);
    printf("stream non-peek 100|TRUNC -> %zd\n", n);
    errno = 0;
    n = recv(sv[1], buf, 16, MSG_DONTWAIT);
    printf("stream queue after non-peek 100|TRUNC -> %zd (errno %d)\n", n, errno);

    errno = 0;
    n = recv(sv[1], buf, 16, MSG_PEEK | MSG_DONTWAIT);
    ck("stream empty peek|DONTWAIT -> -1", n, -1);
    printf("   errno %d (EAGAIN %d)\n", errno, EAGAIN);

    /* A short peek through recvmsg, and the flags it reports. */
    write(sv[0], "abcdefghij", 10);
    struct msghdr mh;
    struct iovec iov;
    char small[3];
    memset(&mh, 0, sizeof mh);
    iov.iov_base = small;
    iov.iov_len = 3;
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    n = recvmsg(sv[1], &mh, MSG_PEEK);
    ck("stream short recvmsg|PEEK -> 3", n, 3);
    printf("   msg_flags %#x\n", mh.msg_flags);
    n = recv(sv[1], buf, 16, 0);
    ck("stream read after short peek -> 10", n, 10);

    /* EOF: a peek at the end answers 0, like a read. */
    shutdown(sv[0], SHUT_WR);
    n = recv(sv[1], buf, 16, MSG_PEEK);
    ck("stream peek at EOF -> 0", n, 0);
    n = recv(sv[1], buf, 16, 0);
    ck("stream read at EOF -> 0", n, 0);

    close(sv[0]); close(sv[1]);
}

/* A blocking peek on an empty queue, ended by SIGALRM. */
static void blocking_section(void)
{
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, sv)) { perror("socketpair"); exit(1); }
    char buf[8];
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alarm;
    sigaction(SIGALRM, &sa, NULL);
    alarm(1);
    errno = 0;
    ssize_t n = recv(sv[1], buf, sizeof buf, MSG_PEEK);
    alarm(0);
    printf("\n== blocking peek, empty queue ==\n");
    ck("dgram empty blocking peek -> -1", n, -1);
    printf("   errno %d (EINTR %d), alarms %d\n", errno, EINTR, alarms);
    send(sv[0], "later", 5, 0);
    n = recv(sv[1], buf, sizeof buf, 0);
    ck("the message is still there after EINTR", n, 5);
    close(sv[0]); close(sv[1]);
}

/* SO_PASSCRED on a datagram pair: does a peek carry the credentials, and does
 * the read after it carry them again? */
static void passcred_section(void)
{
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, sv)) { perror("socketpair"); exit(1); }
    int one = 1;
    setsockopt(sv[1], SOL_SOCKET, SO_PASSCRED, &one, sizeof one);
    char buf[8];
    struct iovec iov = { .iov_base = buf, .iov_len = sizeof buf };
    char ctrl[CMSG_SPACE(sizeof(struct ucred))];
    struct msghdr mh;
    struct ucred {
        pid_t pid; uid_t uid; gid_t gid;
    } cred;
    printf("\n== SO_PASSCRED, datagram peek ==\n");
    send(sv[0], "cred", 4, 0);
    memset(&mh, 0, sizeof mh);
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    mh.msg_control = ctrl;
    mh.msg_controllen = sizeof ctrl;
    ssize_t n = recvmsg(sv[1], &mh, MSG_PEEK);
    ck("dgram peek with PASSCRED -> 4", n, 4);
    printf("   controllen %zu, flags %#x\n", mh.msg_controllen, mh.msg_flags);
    if (mh.msg_controllen >= CMSG_LEN(sizeof cred)) {
        struct cmsghdr *c = CMSG_FIRSTHDR(&mh);
        memcpy(&cred, CMSG_DATA(c), sizeof cred);
        printf("   cmsg level %d type %d pid %d\n", c->cmsg_level, c->cmsg_type, cred.pid);
    }
    memset(&mh, 0, sizeof mh);
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    mh.msg_control = ctrl;
    mh.msg_controllen = sizeof ctrl;
    n = recvmsg(sv[1], &mh, 0);
    ck("dgram read after peek with PASSCRED -> 4", n, 4);
    printf("   controllen %zu\n", mh.msg_controllen);

    /* The same on a stream pair. */
    int st[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, st)) { perror("socketpair stream"); exit(1); }
    setsockopt(st[1], SOL_SOCKET, SO_PASSCRED, &one, sizeof one);
    write(st[0], "cred", 4);
    memset(&mh, 0, sizeof mh);
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    mh.msg_control = ctrl;
    mh.msg_controllen = sizeof ctrl;
    n = recvmsg(st[1], &mh, MSG_PEEK);
    ck("stream peek with PASSCRED -> 4", n, 4);
    printf("   controllen %zu\n", mh.msg_controllen);
    memset(&mh, 0, sizeof mh);
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    mh.msg_control = ctrl;
    mh.msg_controllen = sizeof ctrl;
    n = recvmsg(st[1], &mh, 0);
    ck("stream read after peek with PASSCRED -> 4", n, 4);
    printf("   controllen %zu\n", mh.msg_controllen);
    close(sv[0]); close(sv[1]); close(st[0]); close(st[1]);
}

/* SCM_RIGHTS on both pair shapes: what a peek does with the descriptors, and
 * whether the read after it still gets them. */
static void scm_section(void)
{
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, sv)) { perror("socketpair"); exit(1); }
    int p[2];
    if (pipe(p)) { perror("pipe"); exit(1); }
    write(p[1], "Z", 1);
    char c = 'm';
    struct iovec iov = { .iov_base = &c, .iov_len = 1 };
    char ctrl[CMSG_SPACE(sizeof(int))];
    struct msghdr mh;
    memset(&mh, 0, sizeof mh);
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    mh.msg_control = ctrl;
    mh.msg_controllen = sizeof ctrl;
    struct cmsghdr *cm = CMSG_FIRSTHDR(&mh);
    cm->cmsg_level = SOL_SOCKET;
    cm->cmsg_type = SCM_RIGHTS;
    cm->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(cm), &p[0], sizeof(int));
    mh.msg_controllen = cm->cmsg_len;
    ssize_t n = sendmsg(sv[0], &mh, 0);
    printf("\n== SCM_RIGHTS, datagram peek ==\n");
    ck("sendmsg with one fd -> 1", n, 1);

    char got = 0;
    struct iovec gi = { .iov_base = &got, .iov_len = 1 };
    char gctrl[CMSG_SPACE(sizeof(int))];
    struct msghdr gm;
    memset(&gm, 0, sizeof gm);
    gm.msg_iov = &gi;
    gm.msg_iovlen = 1;
    gm.msg_control = gctrl;
    gm.msg_controllen = sizeof gctrl;
    n = recvmsg(sv[1], &gm, MSG_PEEK);
    ck("dgram peek -> 1", n, 1);
    printf("   controllen %zu\n", gm.msg_controllen);
    int peeked = -1;
    if (gm.msg_controllen >= CMSG_LEN(sizeof(int))) {
        struct cmsghdr *c = CMSG_FIRSTHDR(&gm);
        memcpy(&peeked, CMSG_DATA(c), sizeof(int));
        printf("   peeked fd %d (valid? %ld)\n", peeked,
               peeked >= 0 ? (long)fcntl(peeked, F_GETFD) : -1L);
    }
    memset(&gm, 0, sizeof gm);
    gi.iov_base = &got;
    gi.iov_len = 1;
    gm.msg_iov = &gi;
    gm.msg_iovlen = 1;
    gm.msg_control = gctrl;
    gm.msg_controllen = sizeof gctrl;
    n = recvmsg(sv[1], &gm, 0);
    ck("dgram read after peek -> 1", n, 1);
    printf("   controllen %zu\n", gm.msg_controllen);
    if (gm.msg_controllen >= CMSG_LEN(sizeof(int))) {
        struct cmsghdr *c = CMSG_FIRSTHDR(&gm);
        int fd = -1;
        memcpy(&fd, CMSG_DATA(c), sizeof fd);
        char z = 0;
        long r = read(fd, &z, 1);
        printf("   read fd %d -> %ld byte '%c'\n", fd, r, z);
        close(fd);
    }

    /* The same on a stream pair. */
    int st[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, st)) { perror("socketpair stream"); exit(1); }
    memset(&mh, 0, sizeof mh);
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    mh.msg_control = ctrl;
    mh.msg_controllen = CMSG_LEN(sizeof(int));
    printf("\n== SCM_RIGHTS, stream peek ==\n");
    n = sendmsg(st[0], &mh, 0);
    ck("stream sendmsg with one fd -> 1", n, 1);
    memset(&gm, 0, sizeof gm);
    gi.iov_base = &got;
    gi.iov_len = 1;
    gm.msg_iov = &gi;
    gm.msg_iovlen = 1;
    gm.msg_control = gctrl;
    gm.msg_controllen = sizeof gctrl;
    n = recvmsg(st[1], &gm, MSG_PEEK);
    ck("stream peek -> 1", n, 1);
    printf("   controllen %zu\n", gm.msg_controllen);
    memset(&gm, 0, sizeof gm);
    gm.msg_iov = &gi;
    gm.msg_iovlen = 1;
    gm.msg_control = gctrl;
    gm.msg_controllen = sizeof gctrl;
    n = recvmsg(st[1], &gm, 0);
    ck("stream read after peek -> 1", n, 1);
    printf("   controllen %zu\n", gm.msg_controllen);
    if (gm.msg_controllen >= CMSG_LEN(sizeof(int))) {
        struct cmsghdr *c = CMSG_FIRSTHDR(&gm);
        int fd = -1;
        memcpy(&fd, CMSG_DATA(c), sizeof fd);
        char z = 0;
        long r = read(fd, &z, 1);
        printf("   read fd %d -> %ld byte '%c'\n", fd, r, z);
        close(fd);
    }
    close(sv[0]); close(sv[1]); close(st[0]); close(st[1]);
    close(p[0]); close(p[1]);
}

int main(void)
{
    setvbuf(stdout, NULL, _IONBF, 0);
    dgram_section();
    seqpacket_section();
    stream_section();
    blocking_section();
    passcred_section();
    scm_section();
    return 0;
}
