/* probe_sigpipe.c - Linux's SIGPIPE-on-write rule, measured whole.
 *
 * Scenarios:
 *   A  pipe, default disposition          -> writer dies of SIGPIPE (13)
 *   B  pipe, SIG_IGN                      -> write -1 EPIPE, alive
 *   C  pipe, handler                      -> handler runs BEFORE write returns,
 *                                            then -1 EPIPE; si_code recorded
 *   D  pipe, SIGPIPE blocked              -> write -1 EPIPE, pending;
 *                                            unblock -> handler runs
 *   E  stream pair, peer closed, SIG_IGN  -> write/send/writev EPIPE
 *   F  seqpacket pair, peer closed        -> send/write -1 EPIPE, handler runs
 *   G  seqpacket pair, MSG_NOSIGNAL       -> -1 EPIPE, handler does NOT run
 *   H  connected dgram, peer closed       -> send ECONNREFUSED, no signal
 *   I  never-connected stream/seqpacket   -> ENOTCONN, no signal
 *   J  splice data to a broken pipe       -> EPIPE, handler runs?
 *   K  sendfile data to a broken pipe     -> EPIPE, handler runs?
 *   L  partial write then reader closes   -> count, no signal
 *   M  stream pair, peer SHUT_RD only     -> write EPIPE, signal
 *
 * Built with -pthread not needed; single-threaded, forked per scenario.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/sendfile.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t handler_runs;
static volatile sig_atomic_t handler_signo;
static volatile sig_atomic_t handler_code;

static void on_pipe(int sig, siginfo_t *si, void *uc) {
    (void)uc;
    handler_runs++;
    handler_signo = sig;
    handler_code = si ? si->si_code : -1;
}

static void install_handler(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_pipe;
    sa.sa_flags = SA_SIGINFO;
    sigemptyset(&sa.sa_mask);
    if (sigaction(SIGPIPE, &sa, NULL) != 0) { perror("sigaction"); exit(2); }
    handler_runs = 0;
    handler_signo = 0;
    handler_code = -999;
}

static void ignore_pipe(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = SIG_IGN;
    sigemptyset(&sa.sa_mask);
    if (sigaction(SIGPIPE, &sa, NULL) != 0) { perror("sigaction"); exit(2); }
}

static const char *code_name(int c) {
    static char buf[64];
    switch (c) {
    case SI_USER: return "SI_USER";
    case SI_KERNEL: return "SI_KERNEL";
    case SI_QUEUE: return "SI_QUEUE";
    case SI_TKILL: return "SI_TKILL";
    default: snprintf(buf, sizeof buf, "%d", c); return buf;
    }
}

static int pair_of_type(int type, int sv[2]) {
    return socketpair(AF_UNIX, type, 0, sv);
}

/* Run body in a forked child whose SIGPIPE is at its default disposition;
 * return the wait status. */
static int run_default_child(void (*body)(int fd), int fd) {
    pid_t pid = fork();
    if (pid == 0) {
        signal(SIGPIPE, SIG_DFL);
        body(fd);
        _exit(0);
    }
    int st = 0;
    waitpid(pid, &st, 0);
    return st;
}

static void child_pipe_write(int fd) {
    ssize_t n = write(fd, "x", 1);
    /* Only reached under SIG_IGN or a blocked signal. */
    printf("    (child survived write: n=%zd errno=%d)\n", n, errno);
}

static void child_stream_write(int fd) {
    ssize_t n = write(fd, "x", 1);
    printf("    (child survived write: n=%zd errno=%d)\n", n, errno);
}

static void scenario_a(void) {
    int p[2];
    pipe(p);
    close(p[0]);
    int st = run_default_child(child_pipe_write, p[1]);
    printf("A pipe default: exited=%d signaled=%d sig=%d\n",
           WIFEXITED(st), WIFSIGNALED(st),
           WIFSIGNALED(st) ? WTERMSIG(st) : 0);
    close(p[1]);
}

static void scenario_b(void) {
    int p[2];
    pipe(p);
    close(p[0]);
    ignore_pipe();
    errno = 0;
    ssize_t n = write(p[1], "x", 1);
    printf("B pipe SIG_IGN: n=%zd errno=%d\n", n, errno);
    close(p[1]);
}

static void scenario_c(void) {
    int p[2];
    pipe(p);
    close(p[0]);
    install_handler();
    errno = 0;
    ssize_t n = write(p[1], "x", 1);
    printf("C pipe handler: n=%zd errno=%d runs=%d signo=%d si_code=%s\n",
           n, errno, (int)handler_runs, (int)handler_signo,
           code_name(handler_code));
    close(p[1]);
}

static void scenario_d(void) {
    int p[2];
    pipe(p);
    close(p[0]);
    install_handler();
    sigset_t block, pending;
    sigemptyset(&block);
    sigaddset(&block, SIGPIPE);
    sigprocmask(SIG_BLOCK, &block, NULL);
    errno = 0;
    ssize_t n = write(p[1], "x", 1);
    sigpending(&pending);
    int was_pending = sigismember(&pending, SIGPIPE);
    int runs_before = (int)handler_runs;
    sigprocmask(SIG_UNBLOCK, &block, NULL);
    printf("D pipe blocked: n=%zd errno=%d pending=%d runs_before=%d runs_after=%d\n",
           n, errno, was_pending, runs_before, (int)handler_runs);
    close(p[1]);
}

static void scenario_e(void) {
    int sv[2];
    pair_of_type(SOCK_STREAM, sv);
    close(sv[0]);
    ignore_pipe();
    errno = 0;
    ssize_t n = write(sv[1], "x", 1);
    int e1 = errno;
    errno = 0;
    ssize_t s = send(sv[1], "x", 1, 0);
    int e2 = errno;
    struct iovec iov = { .iov_base = (void *)"x", .iov_len = 1 };
    struct msghdr mh;
    memset(&mh, 0, sizeof mh);
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    errno = 0;
    ssize_t v = sendmsg(sv[1], &mh, 0);
    int e3 = errno;
    errno = 0;
    ssize_t m = send(sv[1], "x", 1, MSG_NOSIGNAL);
    int e4 = errno;
    printf("E stream dead peer SIG_IGN: write=%zd/%d send=%zd/%d sendmsg=%zd/%d nosignal=%zd/%d\n",
           n, e1, s, e2, v, e3, m, e4);
    close(sv[1]);
}

static void scenario_f(void) {
    int sv[2];
    pair_of_type(SOCK_SEQPACKET, sv);
    close(sv[0]);
    install_handler();
    errno = 0;
    ssize_t s = send(sv[1], "x", 1, 0);
    int e1 = errno;
    int runs_send = (int)handler_runs;
    errno = 0;
    ssize_t w = write(sv[1], "x", 1);
    int e2 = errno;
    printf("F seqpacket dead peer handler: send=%zd/%d runs_after_send=%d write=%zd/%d runs=%d\n",
           s, e1, runs_send, w, e2, (int)handler_runs);
    close(sv[1]);
}

static void scenario_g(void) {
    int sv[2];
    pair_of_type(SOCK_SEQPACKET, sv);
    close(sv[0]);
    install_handler();
    errno = 0;
    ssize_t n = send(sv[1], "x", 1, MSG_NOSIGNAL);
    int e = errno;
    printf("G seqpacket MSG_NOSIGNAL: n=%zd errno=%d runs=%d\n",
           n, e, (int)handler_runs);
    close(sv[1]);
}

static void scenario_h(void) {
    int sv[2];
    pair_of_type(SOCK_DGRAM, sv);
    close(sv[0]);
    install_handler();
    errno = 0;
    ssize_t n = send(sv[1], "x", 1, 0);
    int e = errno;
    printf("H dgram dead peer: n=%zd errno=%d (ECONNREFUSED=%d) runs=%d\n",
           n, e, ECONNREFUSED, (int)handler_runs);
    errno = 0;
    ssize_t w = write(sv[1], "x", 1);
    int e2 = errno;
    printf("H dgram dead peer write: n=%zd errno=%d\n", w, e2);
    close(sv[1]);
}

static void scenario_i(void) {
    int s = socket(AF_UNIX, SOCK_STREAM, 0);
    install_handler();
    errno = 0;
    ssize_t n = write(s, "x", 1);
    int e = errno;
    int runs_stream = (int)handler_runs;
    close(s);
    int q = socket(AF_UNIX, SOCK_SEQPACKET, 0);
    errno = 0;
    ssize_t m = send(q, "x", 1, 0);
    int e2 = errno;
    printf("I unconnected: stream write=%zd/%d runs=%d seqpacket send=%zd/%d (ENOTCONN=%d) runs=%d\n",
           n, e, runs_stream, m, e2, ENOTCONN, (int)handler_runs);
    close(q);
}

static void scenario_j(void) {
    int in[2], out[2];
    pipe(in);
    pipe(out);
    write(in[1], "hello", 5);
    close(in[1]);
    close(out[0]);
    install_handler();
    errno = 0;
    ssize_t n = splice(in[0], NULL, out[1], NULL, 5, 0);
    int e = errno;
    printf("J splice to broken pipe: n=%zd errno=%d runs=%d\n",
           n, e, (int)handler_runs);
    close(in[0]);
    close(out[1]);
}

static void scenario_k(void) {
    int out[2];
    pipe(out);
    close(out[0]);
    int src = open("/etc/hostname", O_RDONLY);
    if (src < 0) { printf("K skipped: no /etc/hostname\n"); close(out[1]); return; }
    install_handler();
    errno = 0;
    ssize_t n = sendfile(out[1], src, NULL, 16);
    int e = errno;
    printf("K sendfile to broken pipe: n=%zd errno=%d runs=%d\n",
           n, e, (int)handler_runs);
    close(src);
    close(out[1]);
}

static void scenario_l(void) {
    int p[2];
    pipe(p);
    install_handler();
    /* Fill the pipe until a nonblocking write would block. */
    int flags = fcntl(p[1], F_GETFL, 0);
    fcntl(p[1], F_SETFL, flags | O_NONBLOCK);
    char chunk[4096];
    memset(chunk, 'a', sizeof chunk);
    ssize_t total = 0, n;
    while ((n = write(p[1], chunk, sizeof chunk)) > 0) total += n;
    fcntl(p[1], F_SETFL, flags);
    /* A reader takes 1000 bytes, then closes: a blocking write of 2000 bytes
     * lands 1000 (partial) and must not raise the signal. */
    pid_t pid = fork();
    if (pid == 0) {
        char buf[1000];
        ssize_t got = read(p[0], buf, sizeof buf);
        (void)got;
        _exit(0);
    }
    waitpid(pid, NULL, 0);
    close(p[0]);
    errno = 0;
    char big[2000];
    memset(big, 'b', sizeof big);
    n = write(p[1], big, sizeof big);
    int e = errno;
    printf("L partial (filled=%zd): n=%zd errno=%d runs=%d\n",
           total, n, e, (int)handler_runs);
    close(p[1]);
}

static void scenario_m(void) {
    int sv[2];
    pair_of_type(SOCK_STREAM, sv);
    install_handler();
    shutdown(sv[0], SHUT_RD);
    errno = 0;
    ssize_t n = write(sv[1], "x", 1);
    int e = errno;
    printf("M peer SHUT_RD: n=%zd errno=%d runs=%d\n",
           n, e, (int)handler_runs);
    close(sv[0]);
    close(sv[1]);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("probe_sigpipe on Linux %s\n", "current");
    scenario_a();
    scenario_b();
    scenario_c();
    scenario_d();
    scenario_e();
    scenario_f();
    scenario_g();
    scenario_h();
    scenario_i();
    scenario_j();
    scenario_k();
    scenario_l();
    scenario_m();
    printf("probe_sigpipe done\n");
    return 0;
}
