/*
 * The *other* end of `clone(2)`'s low byte: the signal a child's death delivers
 * to its parent.
 *
 * `clone`'s low byte is not only the kind `wait`'s `__WCLONE`/`__WALL` reads
 * (that is `.workbuddy/probe_wclone.c`); Linux's `exit_notify` hands the same
 * byte to `do_notify_parent`, which sends *that* signal - not `SIGCHLD`
 * unconditionally - and the record's `si_code`/`si_status` are the exit's.
 * This probe answers the questions a kernel cannot guess:
 *
 *   * which signal arrives for a given exit byte (SIGTERM, SIGUSR2, SIGURG);
 *   * what its `si_code`, `si_pid`, `si_uid` and `si_status` are;
 *   * whether the byte 0 delivers anything at all;
 *   * and which dispositions drop the delivery - `SIG_IGN`, `SIG_DFL` for a
 *     signal whose default is ignore, and whether *blocking* it brings the
 *     record back (the clause `SIGCHLD` is special-cased around).
 *
 * Sends the child SIGUSR1 to make it `_exit(7)`, so `si_status` is a known
 * number rather than a signal.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const char *err(void) {
    static char b[64];
    snprintf(b, sizeof b, "errno=%d (%s)", errno, strerror(errno));
    return b;
}

static void on_usr1(int s) {
    (void)s;
    _exit(7);
}

/* A child with clone's exit signal `sig`: it announces itself, then pauses
 * until SIGUSR1, on which it exits 7. Its own mask is cleared so the parent's
 * measurements cannot stop it being signalled. */
static pid_t spawn(int sig) {
    int fds[2];
    if (pipe(fds) != 0) return -1;
    long r = syscall(SYS_clone, (unsigned long)sig, 0UL, 0UL, 0UL, 0UL);
    if (r == 0) {
        close(fds[0]);
        sigset_t none;
        sigemptyset(&none);
        sigprocmask(SIG_SETMASK, &none, 0);
        signal(SIGUSR1, on_usr1);
        char c = 'x';
        if (write(fds[1], &c, 1) != 1) _exit(9);
        for (;;) pause();
        _exit(0);
    }
    close(fds[1]);
    char c;
    if (read(fds[0], &c, 1) != 1) return -1;
    close(fds[0]);
    return (pid_t)r;
}

static struct timespec ts = {0, 40 * 1000 * 1000};

/* Wait for a record for any of `set`, blocked. -1 on timeout. */
static long take(sigset_t *set, siginfo_t *si) {
    memset(si, 0, sizeof *si);
    errno = 0;
    return syscall(SYS_rt_sigtimedwait, set, si, &ts, 8);
}

static void report(const char *tag, long r, const siginfo_t *si) {
    if (r < 0)
        printf("%s: none (%s)\n", tag, err());
    else
        printf("%s: si_signo=%d si_code=%d si_pid=%d si_uid=%d si_status=%d\n", tag,
               si->si_signo, si->si_code, si->si_pid, si->si_uid, si->si_status);
}

int main(void) {
    siginfo_t si;
    pid_t p;
    sigset_t set, old;
    uid_t me = getuid();

    /* --- A: SIGTERM exit byte, SIGTERM blocked: the record's own fields --- */
    sigemptyset(&set);
    sigaddset(&set, SIGTERM);
    sigprocmask(SIG_BLOCK, &set, &old);
    p = spawn(SIGTERM);
    kill(p, SIGUSR1);
    nanosleep(&ts, 0);
    report("A1 clone(SIGTERM), blocked", take(&set, &si), &si);
    printf("A2 ...si_uid is mine: %d\n", si.si_uid == (int)me);
    memset(&si, 0, sizeof si);
    errno = 0;
    long r = syscall(SYS_wait4, -1, (int *)&si, WNOHANG, 0);
    printf("A3 plain wait4 on that child: %ld %s\n", r, r < 0 ? err() : "acked");
    errno = 0;
    r = syscall(SYS_wait4, -1, (int *)&si, __WCLONE, 0);
    printf("A4 __WCLONE collects it: %ld\n", r);
    sigprocmask(SIG_SETMASK, &old, 0);

    /* --- B: another number, SIGUSR2 blocked --- */
    sigemptyset(&set);
    sigaddset(&set, SIGUSR2);
    sigprocmask(SIG_BLOCK, &set, &old);
    p = spawn(SIGUSR2);
    kill(p, SIGUSR1);
    nanosleep(&ts, 0);
    report("B1 clone(SIGUSR2), blocked", take(&set, &si), &si);
    syscall(SYS_wait4, -1, (int *)&si, __WCLONE, 0);
    sigprocmask(SIG_SETMASK, &old, 0);

    /* --- C: byte 0 delivers nothing, even with SIGCHLD blocked --- */
    sigemptyset(&set);
    sigaddset(&set, SIGCHLD);
    sigprocmask(SIG_BLOCK, &set, &old);
    p = spawn(0);
    kill(p, SIGUSR1);
    nanosleep(&ts, 0);
    report("C1 clone(0), SIGCHLD blocked", take(&set, &si), &si);
    memset(&si, 0, sizeof si);
    errno = 0;
    r = syscall(SYS_wait4, -1, (int *)&si, __WCLONE, 0);
    printf("C2 __WCLONE collects it: %ld\n", r);
    sigprocmask(SIG_SETMASK, &old, 0);

    /* --- D: control, SIGCHLD exit byte with SIGCHLD blocked --- */
    sigemptyset(&set);
    sigaddset(&set, SIGCHLD);
    sigprocmask(SIG_BLOCK, &set, &old);
    p = spawn(SIGCHLD);
    kill(p, SIGUSR1);
    nanosleep(&ts, 0);
    report("D1 clone(SIGCHLD), blocked", take(&set, &si), &si);
    syscall(SYS_wait4, -1, (int *)&si, 0, 0);
    sigprocmask(SIG_SETMASK, &old, 0);

    /* --- E: SIG_IGN for the exit signal, unblocked --- */
    signal(SIGTERM, SIG_IGN);
    p = spawn(SIGTERM);
    kill(p, SIGUSR1);
    nanosleep(&ts, 0);
    sigemptyset(&set);
    sigaddset(&set, SIGTERM);
    report("E1 clone(SIGTERM), SIG_IGN unblocked", take(&set, &si), &si);
    syscall(SYS_wait4, -1, (int *)&si, __WCLONE, 0);

    /* --- F: SIG_IGN for the exit signal, blocked --- */
    sigemptyset(&set);
    sigaddset(&set, SIGTERM);
    sigprocmask(SIG_BLOCK, &set, &old);
    signal(SIGTERM, SIG_IGN);
    p = spawn(SIGTERM);
    kill(p, SIGUSR1);
    nanosleep(&ts, 0);
    report("F1 clone(SIGTERM), SIG_IGN blocked", take(&set, &si), &si);
    syscall(SYS_wait4, -1, (int *)&si, __WCLONE, 0);
    signal(SIGTERM, SIG_DFL);
    sigprocmask(SIG_SETMASK, &old, 0);

    /* --- G: a default-ignore signal (SIGURG) as the exit byte --- */
    p = spawn(SIGURG);
    kill(p, SIGUSR1);
    nanosleep(&ts, 0);
    sigemptyset(&set);
    sigaddset(&set, SIGURG);
    report("G1 clone(SIGURG), DFL unblocked", take(&set, &si), &si);
    syscall(SYS_wait4, -1, (int *)&si, __WCLONE, 0);

    /* --- H: SIGURG as the exit byte, but blocked --- */
    sigemptyset(&set);
    sigaddset(&set, SIGURG);
    sigprocmask(SIG_BLOCK, &set, &old);
    p = spawn(SIGURG);
    kill(p, SIGUSR1);
    nanosleep(&ts, 0);
    report("H1 clone(SIGURG), DFL blocked", take(&set, &si), &si);
    syscall(SYS_wait4, -1, (int *)&si, __WCLONE, 0);
    sigprocmask(SIG_SETMASK, &old, 0);

    /* --- J: which DFL dispositions drop it, one signal per helper --- */
    {
        int sigs[] = {SIGCONT, SIGURG, SIGIO, SIGWINCH, SIGUSR1, SIGHUP};
        for (unsigned i = 0; i < sizeof sigs / sizeof sigs[0]; i++) {
            int s = sigs[i];
            pid_t h = fork();
            if (h == 0) {
                signal(s, SIG_DFL);
                sigset_t none;
                sigemptyset(&none);
                sigprocmask(SIG_SETMASK, &none, 0);
                pid_t q = spawn(s);
                kill(q, SIGUSR1);
                struct timespec long_ts = {0, 300 * 1000 * 1000};
                nanosleep(&long_ts, 0);
                /* Report whether the signal arrived by dying of it. */
                _exit(0);
            }
            int hs = 0;
            waitpid(h, &hs, 0);
            printf("J %2d: %s\n", s,
                   WIFSIGNALED(hs) ? "signal delivered (helper died of it)" : "dropped (helper survived)");
        }
    }

    /* --- K: the SIGCHLD special case - SIG_IGN drops it even blocked --- */
    sigemptyset(&set);
    sigaddset(&set, SIGCHLD);
    sigprocmask(SIG_BLOCK, &set, &old);
    signal(SIGCHLD, SIG_IGN);
    p = spawn(SIGCHLD);
    kill(p, SIGUSR1);
    nanosleep(&ts, 0);
    report("K1 clone(SIGCHLD), SIG_IGN blocked", take(&set, &si), &si);
    syscall(SYS_wait4, -1, (int *)&si, 0, 0);
    signal(SIGCHLD, SIG_DFL);
    sigprocmask(SIG_SETMASK, &old, 0);

    /* --- I: SIGTERM exit byte, DFL and unblocked, in a helper that must die.
     * The top-level parent observes the helper's signal death. --- */
    pid_t helper = fork();
    if (helper == 0) {
        signal(SIGTERM, SIG_DFL);
        sigset_t none;
        sigemptyset(&none);
        sigprocmask(SIG_SETMASK, &none, 0);
        pid_t q = spawn(SIGTERM);
        kill(q, SIGUSR1);
        struct timespec long_ts = {0, 500 * 1000 * 1000};
        nanosleep(&long_ts, 0);
        _exit(0);
    }
    int st = 0;
    waitpid(helper, &st, 0);
    printf("I1 DFL unblocked parent: helper %s\n",
           WIFSIGNALED(st) ? (WTERMSIG(st) == SIGTERM ? "killed by SIGTERM" : "killed by another signal")
                           : "survived");
    return 0;
}
