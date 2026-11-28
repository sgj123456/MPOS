// One scenario per process, from argv, so no cross-scenario leakage.
// usage: probe7 <limit> <k> <j>
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <unistd.h>

static void block_(int sig) {
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, sig);
    sigprocmask(SIG_BLOCK, &s, NULL);
}

static int drain(int sig) {
    sigset_t one;
    sigemptyset(&one);
    sigaddset(&one, sig);
    struct timespec zero = {0, 0};
    int got = 0;
    for (;;) {
        siginfo_t info;
        if (sigtimedwait(&one, &info, &zero) == -1)
            return got;
        got++;
    }
}

int main(int argc, char **argv) {
    long limit = atol(argv[1]);
    int k = atoi(argv[2]);
    int j = atoi(argv[3]);
    struct rlimit rl = {(rlim_t)limit, (rlim_t)limit};
    if (setrlimit(RLIMIT_SIGPENDING, &rl) != 0)
        perror("setrlimit");
    block_(SIGRTMIN);
    block_(SIGRTMIN + 1);
    union sigval v = {.sival_int = 0};
    int q = 0;
    for (int i = 0; i < k; i++)
        if (sigqueue(getpid(), SIGRTMIN, v) == 0)
            q++;
    int refusals = 0;
    for (int i = 0; i < j; i++) {
        errno = 0;
        if (sigqueue(getpid(), SIGRTMIN + 1, v) == -1)
            refusals++;
    }
    int sq = drain(SIGRTMIN + 1);
    int s0 = drain(SIGRTMIN);
    printf("limit=%ld k=%d(q=%d) j=%d -> sigqueue-target=%d refusals=%d sigrtmin=%d\n",
           limit, k, q, j, sq, refusals, s0);
    return 0;
}
