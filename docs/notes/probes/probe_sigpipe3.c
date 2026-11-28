/* probe_sigpipe3.c - TCP and partial-pipe SIGPIPE shapes. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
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
    (void)sig; (void)uc; runs++; last_code = si ? si->si_code : -1;
}
static void install(void) {
    struct sigaction sa; memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_pipe; sa.sa_flags = SA_SIGINFO;
    sigemptyset(&sa.sa_mask); sigaction(SIGPIPE, &sa, NULL);
    runs = 0; last_code = -999;
}

static void report(const char *label, ssize_t n, int err) {
    printf("%-34s n=%4zd errno=%3d runs=%d code=%d\n",
           label, n, err, (int)runs, (int)last_code);
}

/* A listener, a client connection accepted, then the server closes with a
 * reset. */
static int tcp_pair_reset(int *client, int *server) {
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a; memset(&a, 0, sizeof a);
    a.sin_family = AF_INET; a.sin_addr.s_addr = htonl(INADDR_LOOPBACK); a.sin_port = 0;
    if (bind(l, (struct sockaddr *)&a, sizeof a) || listen(l, 1)) { perror("bind/listen"); return -1; }
    socklen_t al = sizeof a; getsockname(l, (struct sockaddr *)&a, &al);
    int c = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(c, (struct sockaddr *)&a, sizeof a)) { perror("connect"); return -1; }
    int s = accept(l, NULL, NULL);
    close(l);
    *client = c; *server = s;
    return 0;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    int c, s;

    /* send on a listener */
    install();
    int l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a; memset(&a, 0, sizeof a);
    a.sin_family = AF_INET; a.sin_addr.s_addr = htonl(INADDR_LOOPBACK); a.sin_port = 0;
    bind(l, (struct sockaddr *)&a, sizeof a); listen(l, 1);
    errno = 0; ssize_t n = send(l, "x", 1, 0); int e = errno;
    report("tcp send on listener", n, e);
    printf("   MSG_NOSIGNAL: ");
    int runs0 = (int)runs;
    errno = 0; n = send(l, "x", 1, MSG_NOSIGNAL); e = errno;
    report("tcp send listener MSG_NOSIGNAL", n, e);
    printf("   (runs before nosignal=%d)\n", runs0);
    close(l);

    /* write on a reset connection */
    if (tcp_pair_reset(&c, &s) == 0) {
        struct linger lg = { .l_onoff = 1, .l_linger = 0 };
        setsockopt(s, SOL_SOCKET, SO_LINGER, &lg, sizeof lg);
        close(s);          /* RST */
        usleep(50000);
        install();
        errno = 0; n = write(c, "x", 1); e = errno;
        report("write after peer RST", n, e);
        printf("   again: ");
        errno = 0; n = write(c, "x", 1); e = errno;
        report("write after RST again", n, e);
        close(c);
    }

    /* write on a connection whose peer shut down its read side: Linux sends
     * FIN? No: shutdown(SHUT_RD) is local. A peer that close()d orderly leaves
     * our write legal (half-close), so no test here. */

    /* ---- pipe partial then reader closes -------------------------------- */
    {
        int p[2]; pipe(p);
        /* fill it with O_NONBLOCK */
        int fl = fcntl(p[1], F_GETFL, 0);
        fcntl(p[1], F_SETFL, fl | O_NONBLOCK);
        char chunk[4096]; memset(chunk, 'a', sizeof chunk);
        ssize_t total = 0, m;
        while ((m = write(p[1], chunk, sizeof chunk)) > 0) total += m;
        fcntl(p[1], F_SETFL, fl);
        printf("pipe filled=%zd\n", total);

        install();
        /* Child: read 1000, then close the read end. Parent keeps only the
         * write end, so readers hits zero while the writer is blocked. */
        pid_t pid = fork();
        if (pid == 0) {
            char b[1000];
            /* Wait for the writer to be blocked, then take a little and go. */
            usleep(100000);
            ssize_t got = read(p[0], b, sizeof b);
            (void)got;
            usleep(50000);
            close(p[0]);
            _exit(0);
        }
        close(p[0]);
        char big[200000]; memset(big, 'b', sizeof big);
        errno = 0;
        n = write(p[1], big, sizeof big);
        e = errno;
        report("pipe partial then reader close", n, e);
        printf("   (filled=%zd, wrote=%zd)\n", total, n);
        waitpid(pid, NULL, 0);
        close(p[1]);
    }

    /* ---- unix stream partial then peer closes --------------------------- */
    {
        int sv[2]; socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
        install();
        pid_t pid = fork();
        if (pid == 0) {
            char b[1000];
            usleep(100000);
            ssize_t got = read(sv[0], b, sizeof b);
            (void)got;
            usleep(50000);
            close(sv[0]);
            _exit(0);
        }
        close(sv[0]);
        char big[200000]; memset(big, 'b', sizeof big);
        errno = 0;
        n = write(sv[1], big, sizeof big);
        e = errno;
        report("unix stream partial then close", n, e);
        waitpid(pid, NULL, 0);
        close(sv[1]);
    }

    return 0;
}
