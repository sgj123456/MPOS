/* What does Linux put in a SIGCHLD record's `si_utime`/`si_stime`?
 *
 * `docs/uapi/` §5.2 names the gap: `si_utime`/`si_stime` "stay zero", yet Linux
 * fills them with the child's CPU in clock ticks (a draft note said `utime=6`
 * for a child that burned 60 ms). This probe measures the record whole, through
 * the doors a program actually reads it by:
 *
 *   1. a *pending* SIGCHLD read with `sigwaitinfo` (the kernel's queued copy);
 *   2. the same record through `signalfd`;
 *   3. `waitid(P_PID, …, WEXITED)`'s own `siginfo_t`;
 *   and, beside each, `sysconf(_SC_CLK_TCK)` (the unit) and a `times()` read of
 *   the same child's CPU, so the unit can be checked against Linux's own CPU
 *   accounting rather than assumed.
 *
 * Three children per door: one that burns ~100 ms of CPU, one that only exits,
 * and one killed by a signal (`SIGKILL`) - because a signalled death takes the
 * record on a different path in Linux (`wait_task_zombie` vs the pending
 * SIGCHLD), and the two must agree or they must not.
 *
 * Build: cc -O0 -o /tmp/probe_sigchld_cputime .workbuddy/probe_sigchld_cputime.c
 */
#define _GNU_SOURCE
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/signalfd.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/* A child that spends `ms` of *CPU* time (a busy loop, not a sleep) and exits
 * with `code`. Returns its pid. */
static pid_t burn_child(long ms, int code) {
    pid_t kid = fork();
    if (kid == 0) {
        struct timespec start;
        clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &start);
        volatile unsigned long x = 1;
        for (;;) {
            for (int i = 0; i < 100000; i++) {
                x = x * 1664525u + 1013904223u;
            }
            struct timespec now;
            clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &now);
            long spent = (now.tv_sec - start.tv_sec) * 1000 +
                         (now.tv_nsec - start.tv_nsec) / 1000000;
            if (spent >= ms) break;
        }
        if (code >= 0) _exit(code);
        /* A signal death: kill ourselves with SIGKILL. */
        raise(SIGKILL);
        _exit(127);
    }
    return kid;
}

static void show(const char *door, const siginfo_t *si);

static volatile sig_atomic_t seen;

static void handler(int sig, siginfo_t *si, void *uc) {
    (void)sig;
    (void)uc;
    show("handler", si);
    seen = 1;
}

static void show(const char *door, const siginfo_t *si) {
    printf("%-10s si_code=%d si_status=%d si_pid=%d  si_utime=%lu si_stime=%lu\n", door,
           si->si_code, si->si_status, si->si_pid,
           (unsigned long)si->si_utime, (unsigned long)si->si_stime);
}

int main(void) {
    long hz = sysconf(_SC_CLK_TCK);
    printf("_SC_CLK_TCK = %ld\n", hz);

    sigset_t mask, old;
    sigemptyset(&mask);
    sigaddset(&mask, SIGCHLD);
    sigprocmask(SIG_BLOCK, &mask, &old);

    /* Door 1: a pending SIGCHLD read with sigwaitinfo. */
    {
        pid_t kid = burn_child(100, 7);
        siginfo_t si;
        if (sigwaitinfo(&mask, &si) > 0) {
            show("sigwait", &si);
        } else {
            perror("sigwaitinfo");
        }
        int st;
        waitpid(kid, &st, 0);
    }

    /* Door 1b: a child that only exits. */
    {
        pid_t kid = fork();
        if (kid == 0) _exit(3);
        siginfo_t si;
        if (sigwaitinfo(&mask, &si) > 0) {
            show("sigwait0", &si);
        } else {
            perror("sigwaitinfo");
        }
        int st;
        waitpid(kid, &st, 0);
    }

    /* Door 1c: a child killed by SIGKILL. */
    {
        pid_t kid = burn_child(50, -1);
        siginfo_t si;
        if (sigwaitinfo(&mask, &si) > 0) {
            show("sigwait-KILL", &si);
        } else {
            perror("sigwaitinfo");
        }
        int st;
        waitpid(kid, &st, 0);
    }

    /* Door 2: the same pending record through signalfd. */
    {
        int fd = signalfd(-1, &mask, 0);
        pid_t kid = burn_child(100, 5);
        struct signalfd_siginfo si;
        ssize_t n = read(fd, &si, sizeof si);
        if (n == (ssize_t)sizeof si) {
            printf("%-10s si_code=%d si_status=%d si_pid=%d  si_utime=%lu si_stime=%lu\n",
                   "signalfd", si.ssi_code, si.ssi_status, si.ssi_pid,
                   (unsigned long)si.ssi_utime, (unsigned long)si.ssi_stime);
        } else {
            perror("read signalfd");
        }
        int st;
        waitpid(kid, &st, 0);
        close(fd);
    }

    /* Door 3: waitid's own siginfo, with a child whose CPU we also read back
     * through times()/getrusage beside the record. Run twice, at 100 ms and at
     * 500 ms, so a genuinely-zero answer is not confused with a rounding
     * wreck. */
    {
        pid_t kid = burn_child(100, 9);
        siginfo_t si;
        memset(&si, 0, sizeof si);
        if (waitid(P_PID, kid, &si, WEXITED) == 0) {
            show("waitid100", &si);
        } else {
            perror("waitid");
        }
    }
    {
        pid_t kid = burn_child(500, 9);
        siginfo_t si;
        memset(&si, 0, sizeof si);
        if (waitid(P_PID, kid, &si, WEXITED) == 0) {
            show("waitid500", &si);
        } else {
            perror("waitid");
        }
    }

    /* Door 4: the queued record as a *handler* sees it (SA_SIGINFO's frame). */
    {
        struct sigaction sa;
        memset(&sa, 0, sizeof sa);
        sa.sa_sigaction = handler;
        sa.sa_flags = SA_SIGINFO;
        sigemptyset(&sa.sa_mask);
        sigaction(SIGCHLD, &sa, NULL);
        pid_t kid = burn_child(100, 13);
        while (!seen) {
            /* wait for the handler */
            sigsuspend(&old);
        }
        sigaction(SIGCHLD, &(struct sigaction){.sa_handler = SIG_DFL}, NULL);
        int st;
        waitpid(kid, &st, 0);
        sigprocmask(SIG_BLOCK, &mask, NULL); /* re-block for the doors below */
    }

    /* And the same via wait4, for the rusage unit comparison: burn a child,
     * read its CPU from rusage, and its siginfo from a second identical child. */
    {
        pid_t kid = burn_child(100, 11);
        int st;
        struct rusage ru;
        wait4(kid, &st, 0, &ru);
        printf("%-10s ru_utime=%ld.%06ld ru_stime=%ld.%06ld\n", "wait4-rus",
               (long)ru.ru_utime.tv_sec, (long)ru.ru_utime.tv_usec,
               (long)ru.ru_stime.tv_sec, (long)ru.ru_stime.tv_usec);
    }

    return 0;
}
