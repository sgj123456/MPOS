/* Is Linux's WCOREDUMP bit about the *signal*, or about a dump being attempted?
 *
 * `.workbuddy/probe_coredump_signals.c` set RLIMIT_CORE 0 and still saw the bit
 * on SIGSEGV - but this host's `core_pattern` is a *pipe*, and a pipe core is
 * attempted whatever the limit says. `PR_SET_DUMPABLE 0` is the cleaner
 * discriminator: it makes `do_coredump()` bail at its very first check
 * (`__get_dumpable()`), so no dump is attempted at all, by either policy. If the
 * bit is still set under it, the bit is a property of the signal's default
 * action and not of a dump having run.
 *
 * Build: cc -O0 -o /tmp/probe_wcore_dumpable .workbuddy/probe_wcore_dumpable.c
 */
#define _GNU_SOURCE
#include <signal.h>
#include <stdio.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <errno.h>
#include <sys/wait.h>
#include <unistd.h>

static int dump_after(int sig) {
    pid_t kid = fork();
    if (kid == 0) {
        sigset_t none;
        sigemptyset(&none);
        sigprocmask(SIG_SETMASK, &none, NULL);
        signal(sig, SIG_DFL);
        raise(sig);
        _exit(0);
    }
    int st = 0;
    waitpid(kid, &st, 0);
    if (!WIFSIGNALED(st)) return -1;
    return WCOREDUMP(st) ? 1 : 0;
}

int main(void) {
    struct rlimit rl = {.rlim_cur = 0, .rlim_max = 0};
    setrlimit(RLIMIT_CORE, &rl);
    if (chdir("/tmp")) { }

    /* dumpable stays 1 (the default): the pipe core is attempted. */
    prctl(PR_SET_DUMPABLE, 1, 0, 0, 0);
    printf("dumpable=1: SIGSEGV WCOREDUMP=%d  SIGKILL WCOREDUMP=%d\n",
           dump_after(SIGSEGV), dump_after(SIGKILL));

    /* `SUID_DUMP_ROOT` (2) is *not* settable through this door - Linux answers
     * EINVAL, so a "dumpable=2" line here would have been reading the 1 from
     * just above. The gate's only observable distinction is 1 vs 0. */
    {
        errno = 0;
        int r = prctl(PR_SET_DUMPABLE, 2, 0, 0, 0);
        printf("PR_SET_DUMPABLE(2): rc=%d errno=%d (EINVAL=%d), so dumpable stays %d\n",
               r, r ? errno : 0, EINVAL, prctl(PR_GET_DUMPABLE));
    }

    /* dumpable 0: do_coredump bails before anything else. */
    prctl(PR_SET_DUMPABLE, 0, 0, 0, 0);
    printf("dumpable=0: SIGSEGV WCOREDUMP=%d  SIGTERM WCOREDUMP=%d  SIGABRT WCOREDUMP=%d\n",
           dump_after(SIGSEGV), dump_after(SIGTERM), dump_after(SIGABRT));

    /* A child that resets its own dumpable to 1 while the parent stays 0: the
     * flag is the *child's* (per-mm, inherited across fork). */
    prctl(PR_SET_DUMPABLE, 0, 0, 0, 0);
    {
        pid_t kid = fork();
        if (kid == 0) {
            prctl(PR_SET_DUMPABLE, 1, 0, 0, 0);
            signal(SIGSEGV, SIG_DFL);
            raise(SIGSEGV);
            _exit(0);
        }
        int st = 0;
        waitpid(kid, &st, 0);
        printf("parent dumpable=0, child sets 1: SIGSEGV WCOREDUMP=%d\n",
               WIFSIGNALED(st) && WCOREDUMP(st) ? 1 : 0);
    }
    return 0;
}
