/* Measure the AF_UNIX datagram answers on real Linux, to sort the no-std
 * program's claims into "holds on both machines" and "mpos's own answer".
 * Raw syscalls, so no libc wrapper can be blamed. */
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/syscall.h>

static int un(int ty) { return socket(AF_UNIX, ty, 0); }
static void says(const char *what, long rc, int e) {
    printf("%-58s rc=%ld errno=%d (%s)\n", what, rc, e, e ? strerror(e) : "ok");
}

int main(void) {
    struct sockaddr_un a; memset(&a, 0, sizeof a);
    a.sun_family = AF_UNIX; strcpy(a.sun_path, "/tmp/probe-un.sock");
    socklen_t alen = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + strlen(a.sun_path) + 1);
    unlink(a.sun_path);

    /* (a) listen on an UNBOUND vs a BOUND unix SEQPACKET socket. */
    int sp = un(SOCK_SEQPACKET);
    errno = 0; long r = listen(sp, 4);
    says("(a1) listen(unbound SEQPACKET)", r, errno);
    close(sp);

    sp = un(SOCK_SEQPACKET);
    errno = 0; r = bind(sp, (struct sockaddr *)&a, alen);
    says("(a2) bind(SEQPACKET)", r, errno);
    errno = 0; r = listen(sp, 4);
    says("(a3) listen(bound SEQPACKET)", r, errno);
    close(sp); unlink(a.sun_path);

    /* A receiver for the datagram claims. */
    int rs = un(SOCK_DGRAM);
    bind(rs, (struct sockaddr *)&a, alen);

    /* (d) recvfrom's addrlen for a sender that never bound. */
    int cs = un(SOCK_DGRAM);
    sendto(cs, "hello", 5, 0, (struct sockaddr *)&a, alen);
    char buf[16];
    struct sockaddr_un from; memset(&from, 0, sizeof from);
    socklen_t flen = sizeof from;
    errno = 0; r = recvfrom(rs, buf, sizeof buf, 0, (struct sockaddr *)&from, &flen);
    printf("(d) recvfrom(unbound sender): rc=%ld addrlen=%u\n", r, (unsigned)flen);

    /* (c) connect then a second connect, then an addressed sendto. */
    int c2 = un(SOCK_DGRAM);
    errno = 0; r = connect(c2, (struct sockaddr *)&a, alen);
    says("(c1) connect", r, errno);
    errno = 0; r = connect(c2, (struct sockaddr *)&a, alen);
    says("(c2) connect again, same address", r, errno);
    errno = 0; r = sendto(c2, "named", 5, 0, (struct sockaddr *)&a, alen);
    says("(c3) sendto with addr while connected", r, errno);
    struct sockaddr_un b; memset(&b, 0, sizeof b);
    b.sun_family = AF_UNIX; strcpy(b.sun_path, "/tmp/probe-un-other.sock");
    socklen_t blen = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + strlen(b.sun_path) + 1);
    /* The different destination has to *exist*, or resolution fails first. */
    int other_rs = un(SOCK_DGRAM);
    unlink(b.sun_path);
    bind(other_rs, (struct sockaddr *)&b, blen);
    errno = 0; r = sendto(c2, "other", 5, 0, (struct sockaddr *)&b, blen);
    says("(c4) sendto with a DIFFERENT addr while connected", r, errno);
    close(other_rs); unlink(b.sun_path);

    /* (e) a datagram aimed at a stream listener's name. */
    int sl = un(SOCK_STREAM);
    struct sockaddr_un s; memset(&s, 0, sizeof s);
    s.sun_family = AF_UNIX; strcpy(s.sun_path, "/tmp/probe-un-str.sock");
    unlink(s.sun_path);
    socklen_t slen = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + strlen(s.sun_path) + 1);
    bind(sl, (struct sockaddr *)&s, slen);
    listen(sl, 4);
    int fs = un(SOCK_DGRAM);
    errno = 0; r = sendto(fs, "nope", 4, 0, (struct sockaddr *)&s, slen);
    says("(e1) dgram sendto -> stream name", r, errno);
    errno = 0; r = connect(fs, (struct sockaddr *)&s, slen);
    says("(e2) dgram connect -> stream name", r, errno);

    unlink(a.sun_path); unlink(s.sun_path);
    return 0;
}
