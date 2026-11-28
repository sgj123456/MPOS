/* probe_sigpipe4.c - partial writes and zero-length writes. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t runs;
static void on_pipe(int s, siginfo_t *i, void *u) { (void)s;(void)i;(void)u; runs++; }
static void install(void) {
    struct sigaction sa; memset(&sa,0,sizeof sa);
    sa.sa_sigaction = on_pipe; sa.sa_flags = SA_SIGINFO;
    sigemptyset(&sa.sa_mask); sigaction(SIGPIPE, &sa, NULL); runs = 0;
}
static void report(const char *l, ssize_t n, int e) {
    printf("%-36s n=%7zd errno=%3d runs=%d\n", l, n, e, (int)runs);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);

    /* zero-length write to a readerless pipe */
    {
        int p[2]; pipe(p); close(p[0]);
        install();
        errno = 0; ssize_t n = write(p[1], "", 0); int e = errno;
        report("pipe zero-length, no reader", n, e);
        close(p[1]);
    }

    /* partial pipe write: leave room at entry, writer lands some of this
     * call, then the only reader closes. */
    {
        int p[2]; pipe(p);
        int fl = fcntl(p[1], F_GETFL, 0);
        fcntl(p[1], F_SETFL, fl | O_NONBLOCK);
        char chunk[4096]; memset(chunk, 'a', sizeof chunk);
        ssize_t total = 0, m;
        while ((m = write(p[1], chunk, sizeof chunk)) > 0) total += m;
        fcntl(p[1], F_SETFL, fl);
        /* Drain 300000 so there is 300000 of room: 300000 < 200000? no.
         * We want room < write size but > 0. Pipe capacity 65536: drain
         * 60000, leaving 5536 free. */
        char drain[60000];
        ssize_t d = read(p[0], drain, sizeof drain);
        printf("pipe: filled=%zd drained=%zd\n", total, d);
        install();
        pid_t pid = fork();
        if (pid == 0) {
            /* Read 1000 (making room), let the writer push that much of its
             * call, then close the read end. */
            char b[1000];
            usleep(100000);
            ssize_t got = read(p[0], b, sizeof b);
            (void)got;
            usleep(200000);
            close(p[0]);
            _exit(0);
        }
        close(p[0]);
        char big[200000]; memset(big, 'b', sizeof big);
        errno = 0;
        ssize_t n = write(p[1], big, sizeof big);
        int e = errno;
        report("pipe partial then reader close", n, e);
        waitpid(pid, NULL, 0);
        close(p[1]);
    }

    /* partial unix stream: 3 MB forces the send queue full before the peer's
     * read half goes away. */
    {
        int sv[2]; socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
        install();
        pid_t pid = fork();
        if (pid == 0) {
            char b[1000];
            usleep(100000);
            ssize_t got = read(sv[0], b, sizeof b);
            (void)got;
            usleep(200000);
            close(sv[0]);
            _exit(0);
        }
        close(sv[0]);
        size_t big_n = 3 * 1024 * 1024;
        char *big = malloc(big_n); memset(big, 'b', big_n);
        errno = 0;
        ssize_t n = write(sv[1], big, big_n);
        int e = errno;
        report("unix stream partial then close", n, e);
        waitpid(pid, NULL, 0);
        free(big); close(sv[1]);
    }

    /* writev on a readerless pipe: one signal? */
    {
        int p[2]; pipe(p); close(p[0]);
        install();
        struct iovec iov[2] = {
            { .iov_base = (void *)"ab", .iov_len = 2 },
            { .iov_base = (void *)"cd", .iov_len = 2 },
        };
        errno = 0; ssize_t n = writev(p[1], iov, 2); int e = errno;
        report("writev readerless pipe", n, e);
        close(p[1]);
    }

    return 0;
}
