// What Linux answers when the queued-signal limit is reached.
//
// The repo's claim (src/sched/signal.rs): a full per-task ring drops the extra
// copy silently, where Linux's per-user RLIMIT_SIGPENDING makes `sigqueue`
// return EAGAIN. This measures the shape: which call reports it, at what count,
// and whether the count follows the limit rather than a fixed ring.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

static void raise_soft(int want) {
    struct rlimit rl;
    getrlimit(RLIMIT_SIGPENDING, &rl);
    rl.rlim_cur = (rlim_t)want;
    if (setrlimit(RLIMIT_SIGPENDING, &rl) != 0)
        perror("setrlimit");
}

int main(int argc, char **argv) {
    struct rlimit rl;
    getrlimit(RLIMIT_SIGPENDING, &rl);
    printf("RLIMIT_SIGPENDING soft=%ld hard=%ld\n", (long)rl.rlim_cur, (long)rl.rlim_max);
    if (argc > 1)
        raise_soft(atoi(argv[1]));
    getrlimit(RLIMIT_SIGPENDING, &rl);
    printf("after: soft=%ld\n", (long)rl.rlim_cur);

    sigset_t block, pend;
    sigemptyset(&block);
    sigaddset(&block, SIGRTMIN);
    sigaddset(&block, SIGRTMIN + 1);
    sigaddset(&block, SIGRTMIN + 2);
    sigaddset(&block, SIGUSR1);
    if (sigprocmask(SIG_BLOCK, &block, NULL) != 0)
        perror("sigprocmask");

    // 1) sigqueue until it refuses.
    union sigval v;
    int n = 0;
    for (;;) {
        v.sival_int = n;
        if (sigqueue(getpid(), SIGRTMIN, v) == -1) {
            printf("sigqueue(SIGRTMIN) refused at n=%d errno=%d (%s)\n", n, errno,
                   strerror(errno));
            break;
        }
        n++;
        if (n > 200000) {
            printf("sigqueue never refused (n>200000)\n");
            break;
        }
    }
    sigpending(&pend);
    printf("SIGRTMIN pending after: %d\n", sigismember(&pend, SIGRTMIN));

    // 2) kill of a real-time signal at the same point - does it report EAGAIN?
    errno = 0;
    int k = kill(getpid(), SIGRTMIN + 1);
    printf("kill(SIGRTMIN+1) at the limit: ret=%d errno=%d (%s)\n", k, errno,
           strerror(errno));

    // 3) A standard signal at the same point (coalesces, no queue cost).
    errno = 0;
    int s = kill(getpid(), SIGUSR1);
    printf("kill(SIGUSR1) at the limit: ret=%d errno=%d (%s)\n", s, errno,
           strerror(errno));

    // 4) Is the count per user or per task? A second task of the same user
    //    queues its own SIGRTMIN+2 while this one holds the limit.
    pid_t kid = fork();
    if (kid == 0) {
        sigset_t b2;
        sigemptyset(&b2);
        sigaddset(&b2, SIGRTMIN + 2);
        sigprocmask(SIG_BLOCK, &b2, NULL);
        union sigval cv;
        cv.sival_int = 0;
        errno = 0;
        int r = sigqueue(getpid(), SIGRTMIN + 2, cv);
        printf("child sigqueue: ret=%d errno=%d (%s)\n", r, errno, strerror(errno));
        _exit(0);
    }
    int st;
    waitpid(kid, &st, 0);
    return 0;
}
