// What a pid namespace's init is protected from, and what its death takes with it.
//
// Run as `unshare -Ur <probe>`: the user namespace first, so `CLONE_NEWPID` is
// permitted, and the pid namespace from inside the program - an *unshared* pid
// namespace renumbers the children of the caller, which is why the init here is
// a forked child and the process asking the questions stayed outside.
//
// Five questions, and the answers have to be measured rather than read: SIG_DFL
// signals are the ones a namespace's init ignores, `force` is what an ancestor
// namespace may do, and whether the call *reports* the refusal or simply does
// nothing decides what a program can branch on.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void ms(int n) {
    struct timespec ts = {n / 1000, (n % 1000) * 1000000L};
    nanosleep(&ts, NULL);
}

static int alive(pid_t p) { return kill(p, 0) == 0; }

int main(void) {
    int live[2];   // worker holds the write end; its death is end-of-file here
    int said[2];   // the worker's report
    if (pipe(live) != 0 || pipe(said) != 0) {
        perror("pipe");
        return 2;
    }
    if (unshare(CLONE_NEWPID) != 0) {
        perror("unshare(CLONE_NEWPID)");
        return 2;
    }
    pid_t init = fork();
    if (init == 0) {
        printf("init: my pid inside the namespace is %d\n", (int)getpid());
        close(live[0]);
        close(said[0]);
        pid_t worker = fork();
        if (worker == 0) {
            // The worker is the *sibling* that tries to kill the init, and the
            // pipe end that reports whether it outlived it.
            printf("worker: my pid inside the namespace is %d\n", (int)getpid());
            int ik = kill(1, SIGKILL);
            int it = kill(1, SIGTERM);
            char buf[64];
            int n = snprintf(buf, sizeof buf, "%d %d %d\n", ik, errno, it);
            if (write(said[1], buf, n) < 0) {
                _exit(3);
            }
            close(said[1]);
            for (;;) {
                ms(1000);
            }
        }
        // The init never installs a handler and never exits by itself: what
        // happens to it is what the caller outside does.
        for (;;) {
            ms(1000);
        }
    }
    close(said[1]);
    close(live[1]);
    char buf[64];
    int n = read(said[0], buf, sizeof buf - 1);
    buf[n > 0 ? n : 0] = 0;
    printf("from inside the namespace: kill(1, SIGKILL) -> %s, kill(1, SIGTERM) -> %s\n",
           buf[0] == '0' ? "succeeded (the call)" : "failed",
           strstr(buf, " 0 ") ? "succeeded (the call)" : "failed");
    printf("  the report in full: %s", buf);
    ms(200);
    printf("the init is alive after both: %s\n", alive(init) ? "yes" : "no");

    // From the *ancestor* namespace: a SIG_DFL signal is not a forced one.
    int r = kill(init, SIGTERM);
    ms(300);
    printf("from the ancestor: kill(init, SIGTERM) -> %d, and the init %s\n", r,
           alive(init) ? "is alive (ignored)" : "died");

    fcntl(live[0], F_SETFL, O_NONBLOCK);
    char c;
    int eof = read(live[0], &c, 1) == 0;
    printf("the worker outlived that: %s\n", eof ? "no" : "yes");

    r = kill(init, SIGKILL);
    int st = 0;
    waitpid(init, &st, 0);
    printf("from the ancestor: kill(init, SIGKILL) -> %d, and the init %s\n", r,
           alive(init) ? "still alive?!" : "died");
    ms(500);
    // The worker's write end: end-of-file is the zap having reached it.
    int again = read(live[0], &c, 1);
    printf("and the worker after the init's death: read -> %d (%s)\n", again,
           again == 0 ? "end of file: it was killed too"
                      : (again < 0 && (errno == EAGAIN || errno == EWOULDBLOCK))
                            ? "still open: it survived"
                            : "unexpected");
    return 0;
}
