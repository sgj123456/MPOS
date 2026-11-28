/* Measure what Linux does with a *data-less* SCM_RIGHTS message on a stream
 * socketpair - the one delivery mpos was fixed to make instead of parking.
 * An alarm bounds the blocking read, so a Linux that parks prints that rather
 * than hanging this probe. */
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <signal.h>
#include <sys/socket.h>
#include <sys/syscall.h>

static volatile sig_atomic_t fired;

static void on_alarm(int s) { (void)s; fired = 1; }

static void send_bare_fd(int sock, int fd) {
    char cbuf[CMSG_SPACE(sizeof(int))];
    memset(cbuf, 0, sizeof cbuf);
    struct cmsghdr *c = (struct cmsghdr *)cbuf;
    c->cmsg_len = CMSG_LEN(sizeof(int));
    c->cmsg_level = SOL_SOCKET;
    c->cmsg_type = SCM_RIGHTS;
    memcpy(CMSG_DATA(c), &fd, sizeof fd);

    struct iovec iov = { .iov_base = (void *)"", .iov_len = 0 };
    struct msghdr msg;
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf;
    msg.msg_controllen = sizeof cbuf;

    long r = sendmsg(sock, &msg, 0);
    printf("sendmsg(no bytes, 1 fd) = %ld errno=%d (%s)\n", r, errno,
           errno ? strerror(errno) : "ok");
}

int main(void) {
    int sp[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sp)) { perror("socketpair"); return 1; }
    int p[2];
    if (pipe(p)) { perror("pipe"); return 1; }
    write(p[1], "Z", 1);

    send_bare_fd(sp[0], p[0]);

    /* (a) non-blocking: is a record queued at all? */
    char buf[8];
    char rcbuf[CMSG_SPACE(sizeof(int))];
    struct iovec iov = { .iov_base = buf, .iov_len = sizeof buf };
    struct msghdr msg;
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    msg.msg_control = rcbuf;
    msg.msg_controllen = sizeof rcbuf;
    errno = 0;
    long r = recvmsg(sp[1], &msg, MSG_DONTWAIT);
    printf("recvmsg(DONTWAIT) = %ld errno=%d (%s) controllen=%zu flags=0x%x\n",
           r, errno, errno ? strerror(errno) : "ok", (size_t)msg.msg_controllen,
           msg.msg_flags);
    if (r >= 0 && msg.msg_controllen >= CMSG_LEN(sizeof(int))) {
        int got;
        memcpy(&got, CMSG_DATA((struct cmsghdr *)rcbuf), sizeof got);
        char probe[4];
        ssize_t n = read(got, probe, sizeof probe);
        printf("  the delivered fd reads %zd byte(s), first=%c\n", n,
               n > 0 ? probe[0] : '?');
    }

    /* (b) blocking, bounded: the shape the no-std program pinned. */
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alarm;
    sigaction(SIGALRM, &sa, NULL);
    alarm(2);
    struct iovec iov2 = { .iov_base = buf, .iov_len = sizeof buf };
    struct msghdr msg2;
    memset(&msg2, 0, sizeof msg2);
    msg2.msg_iov = &iov2;
    msg2.msg_iovlen = 1;
    msg2.msg_control = rcbuf;
    msg2.msg_controllen = sizeof rcbuf;
    errno = 0;
    r = recvmsg(sp[1], &msg2, 0);
    alarm(0);
    printf("recvmsg(blocking) = %ld errno=%d (%s)%s\n", r, errno,
           errno ? strerror(errno) : "ok", fired ? "  [the alarm fired: it parked]" : "");
    return 0;
}
