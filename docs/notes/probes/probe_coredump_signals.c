/* Which fatal signals does Linux report as a *core dump*?
 *
 * `CLD_DUMPED` (si_code 3) and the `WCOREDUMP` bit (0x80) in wait(2)'s status
 * word are not about a core file being written - `.workbuddy/probe_signalfd_chld.c`
 * measured a SIGSEGV death with RLIMIT_CORE 0 and still got both. So the answer
 * is a property of the *signal*: Linux's `sig_kernel_coredump()` set. This probe
 * walks every signal whose default action terminates the task and records, for
 * each, what `wait4`'s status word and `waitid`'s siginfo carry.
 *
 * The stop-class (SIGSTOP/SIGTSTP/SIGTTIN/SIGTTOU), continue-class (SIGCONT) and
 * ignore-class (SIGCHLD/SIGURG/SIGWINCH) signals are skipped: none of them kills
 * the child, so none of them has a corpse to classify.
 *
 * Build: cc -O0 -o /tmp/probe_coredump_signals .workbuddy/probe_coredump_signals.c
 */
#define _GNU_SOURCE
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

/* The signals whose default action ends the task (Linux signal(7) table). */
static const int fatal[] = {
    SIGHUP,   SIGINT,    SIGQUIT, SIGILL,  SIGTRAP,   SIGABRT, SIGBUS,
    SIGFPE,   SIGKILL,   SIGUSR1, SIGSEGV, SIGUSR2,   SIGPIPE, SIGALRM,
    SIGTERM,  SIGSTKFLT, SIGXCPU, SIGXFSZ, SIGVTALRM, SIGPROF, SIGIO,
    SIGPWR,   SIGSYS,
};

static const char *name_of(int sig) {
    switch (sig) {
    case SIGHUP: return "SIGHUP";
    case SIGINT: return "SIGINT";
    case SIGQUIT: return "SIGQUIT";
    case SIGILL: return "SIGILL";
    case SIGTRAP: return "SIGTRAP";
    case SIGABRT: return "SIGABRT";
    case SIGBUS: return "SIGBUS";
    case SIGFPE: return "SIGFPE";
    case SIGKILL: return "SIGKILL";
    case SIGUSR1: return "SIGUSR1";
    case SIGSEGV: return "SIGSEGV";
    case SIGUSR2: return "SIGUSR2";
    case SIGPIPE: return "SIGPIPE";
    case SIGALRM: return "SIGALRM";
    case SIGTERM: return "SIGTERM";
    case SIGSTKFLT: return "SIGSTKFLT";
    case SIGXCPU: return "SIGXCPU";
    case SIGXFSZ: return "SIGXFSZ";
    case SIGVTALRM: return "SIGVTALRM";
    case SIGPROF: return "SIGPROF";
    case SIGIO: return "SIGIO";
    case SIGPWR: return "SIGPWR";
    case SIGSYS: return "SIGSYS";
    default: return "?";
    }
}

int main(void) {
    struct rlimit rl = {.rlim_cur = 0, .rlim_max = 0};
    setrlimit(RLIMIT_CORE, &rl);
    if (chdir("/tmp")) { /* no core files land in the repository */ }

    printf("%-10s %3s  %-8s %-8s %-6s %-8s\n", "signal", "num", "status", "WTERMSIG",
           "CORE?", "waitid");
    for (size_t i = 0; i < sizeof fatal / sizeof fatal[0]; i++) {
        int sig = fatal[i];
        pid_t kid = fork();
        if (kid == 0) {
            sigset_t none;
            sigemptyset(&none);
            sigprocmask(SIG_SETMASK, &none, NULL);
            signal(sig, SIG_DFL);
            raise(sig);
            _exit(0); /* unreachable for the tested signals */
        }
        if (kid < 0) {
            printf("%-10s fork failed\n", name_of(sig));
            continue;
        }

        /* `waitid` first with `WNOWAIT` (so it does not reap), then `waitpid`
         * to collect. Without `WNOWAIT` the first call consumed the corpse and
         * the status word below was the zero of an `ECHILD`. */
        siginfo_t info;
        memset(&info, 0, sizeof info);
        int wid = waitid(P_PID, (id_t)kid, &info, WEXITED | WNOWAIT);
        int st = 0;
        pid_t got = waitpid(kid, &st, 0);

        const char *status = WIFEXITED(st) ? "exited" : WIFSIGNALED(st) ? "signalled" : "other";
        printf("%-10s %3d  %-8s %-8d %-6d code=%d status=%d (waitid rc=%d got=%d)\n",
               name_of(sig), sig, status, WIFSIGNALED(st) ? WTERMSIG(st) : -1,
               WIFSIGNALED(st) && WCOREDUMP(st) ? 1 : 0, wid == 0 ? info.si_code : -1,
               wid == 0 ? info.si_status : -1, wid, got);
    }
    return 0;
}
