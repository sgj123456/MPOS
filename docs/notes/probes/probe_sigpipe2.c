/* probe_sigpipe2.c - isolate which broken-channel calls raise SIGPIPE. */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t runs;
static volatile sig_atomic_t last_code;

static void on_pipe(int sig, siginfo_t *si, void *uc) {
    (void)sig; (void)uc;
    runs++;
    last_code = si ? si->si_code : -1;
}

static void install(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_pipe;
    sa.sa_flags = SA_SIGINFO;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGPIPE, &sa, NULL);
    runs = 0; last_code = -999;
}

static void report(const char *label, ssize_t n, int err, int run_before) {
    printf("%-28s n=%2zd errno=%3d runs=%d (before=%d) code=%d\n",
           label, n, err, (int)runs, run_before, (int)last_code);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    int sv[2];
    int run0;

    /* stream, peer closed: write, then send in a fresh pair */
    install();
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv); close(sv[0]);
    errno = 0; ssize_t n = write(sv[1], "x", 1); int e = errno;
    report("stream write dead", n, e, 0);
    printf("   second write: "); errno = 0; n = write(sv[1], "x", 1); e = errno;
    report("stream write again", n, e, 0);
    close(sv[1]);

    install();
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv); close(sv[0]);
    errno = 0; n = send(sv[1], "x", 1, 0); e = errno;
    report("stream send dead", n, e, 0);
    close(sv[1]);

    /* seqpacket: write first in one pair, send first in another */
    install();
    socketpair(AF_UNIX, SOCK_SEQPACKET, 0, sv); close(sv[0]);
    errno = 0; n = write(sv[1], "x", 1); e = errno;
    report("seqpacket write dead", n, e, 0);
    printf("   then send: "); errno = 0; n = send(sv[1], "x", 1, 0); e = errno;
    report("seqpacket send after wr", n, e, 0);
    close(sv[1]);

    install();
    socketpair(AF_UNIX, SOCK_SEQPACKET, 0, sv); close(sv[0]);
    errno = 0; n = send(sv[1], "x", 1, 0); e = errno;
    report("seqpacket send dead", n, e, 0);
    printf("   again: "); errno = 0; n = send(sv[1], "x", 1, 0); e = errno;
    report("seqpacket send again", n, e, 0);
    close(sv[1]);

    /* seqpacket, MSG_NOSIGNAL, handler installed */
    install();
    socketpair(AF_UNIX, SOCK_SEQPACKET, 0, sv); close(sv[0]);
    errno = 0; n = send(sv[1], "x", 1, MSG_NOSIGNAL); e = errno;
    report("seqpacket send MSG_NOSIGNAL", n, e, 0);
    close(sv[1]);

    /* datagram: send first, then write (same socket), and the reverse */
    install();
    socketpair(AF_UNIX, SOCK_DGRAM, 0, sv); close(sv[0]);
    errno = 0; n = send(sv[1], "x", 1, 0); e = errno;
    report("dgram send dead", n, e, 0);
    printf("   then write: "); errno = 0; n = write(sv[1], "x", 1); e = errno;
    report("dgram write after send", n, e, 0);
    close(sv[1]);

    install();
    socketpair(AF_UNIX, SOCK_DGRAM, 0, sv); close(sv[0]);
    errno = 0; n = write(sv[1], "x", 1); e = errno;
    report("dgram write dead", n, e, 0);
    printf("   then send: "); errno = 0; n = send(sv[1], "x", 1, 0); e = errno;
    report("dgram send after write", n, e, 0);
    close(sv[1]);

    /* datagram: does a failed send/delivery path clear the peer? send to a
     * full peer? skip. Instead: connect a named dgram pair the normal way. */
    install();
    int a = socket(AF_UNIX, SOCK_DGRAM, 0);
    int b = socket(AF_UNIX, SOCK_DGRAM, 0);
    struct sockaddr_un { sa_family_t f; char p[108]; } addr;
    memset(&addr, 0, sizeof addr); addr.f = AF_UNIX;
    strcpy(addr.p, "/tmp/probe_sigpipe2.sock"); unlink(addr.p);
    bind(b, (struct sockaddr *)&addr, sizeof addr);
    connect(a, (struct sockaddr *)&addr, sizeof addr);
    close(b);
    errno = 0; n = send(a, "x", 1, 0); e = errno;
    report("named dgram send dead", n, e, 0);
    printf("   then write: "); errno = 0; n = write(a, "x", 1); e = errno;
    report("named dgram write after", n, e, 0);
    unlink(addr.p); close(a);

    /* unconnected stream/seqpacket/dgram: ENOTCONN, no signal */
    install();
    int s = socket(AF_UNIX, SOCK_STREAM, 0);
    errno = 0; n = write(s, "x", 1); e = errno;
    report("unconnected stream write", n, e, 0);
    close(s);
    s = socket(AF_UNIX, SOCK_SEQPACKET, 0);
    errno = 0; n = send(s, "x", 1, 0); e = errno;
    report("unconnected seqpkt send", n, e, 0);
    close(s);
    s = socket(AF_UNIX, SOCK_DGRAM, 0);
    errno = 0; n = send(s, "x", 1, 0); e = errno;
    report("unconnected dgram send", n, e, 0);
    close(s);

    return 0;
}
