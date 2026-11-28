/*
 * What `__WCLONE` / `__WALL` do to which children a wait can see.
 *
 * The two bits are not hints: they *narrow* the set of children a wait is
 * allowed to be answered about, and the narrowing is a property of the child's
 * birth (the exit signal in clone's low byte), not of the selector. Measured
 * here rather than recalled, because the shapes below (ECHILD from WNOHANG, a
 * mixed set where the wrong child is the one that must not come back) are what
 * tell a kernel's scan apart from a filter applied to its answer.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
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

/* A child that writes its own pid somewhere the parent can read, then sleeps
 * until it is told to exit. `sig` is clone's exit signal (0 = none). */
static pid_t spawn(int sig) {
    int fds[2];
    if (pipe(fds) != 0) return -1;
    /* Raw clone: `fork` would always give SIGCHLD. No CLONE_VM, so this is a
     * fork in everything but the exit signal. */
    long r = syscall(SYS_clone, (unsigned long)sig, 0UL, 0UL, 0UL, 0UL);
    if (r == 0) {
        close(fds[0]);
        /* The parent may have blocked a signal for its own measurement; the
         * child must be able to be killed by it. */
        sigset_t none;
        sigemptyset(&none);
        sigprocmask(SIG_SETMASK, &none, 0);
        char c = 0;
        write(fds[1], &c, 1);
        for (;;) pause();
        _exit(0);
    }
    close(fds[1]);
    char c;
    read(fds[0], &c, 1);
    close(fds[0]);
    return (pid_t)r;
}

int main(void) {
    int st;
    siginfo_t si;
    pid_t p;

    /* --- A: a SIGCHLD child is invisible to __WCLONE, visible to __WALL --- */
    p = spawn(SIGCHLD);
    kill(p, SIGTERM);
    struct timespec ts = {0, 40 * 1000 * 1000};
    nanosleep(&ts, 0);
    memset(&si, 0, sizeof si);
    errno = 0;
    long r = syscall(SYS_waitid, P_ALL, 0, &si, WEXITED | __WCLONE, 0);
    printf("A1 waitid(P_ALL, WEXITED|__WCLONE) on a SIGCHLD child: %ld %s\n", r, r < 0 ? err() : "si_code?");

    errno = 0;
    r = syscall(SYS_waitid, P_ALL, 0, &si, WEXITED | __WALL, 0);
    printf("A2 ...|__WALL: %ld %s si_signo=%d si_code=%d si_pid=%d\n", r,
           r < 0 ? err() : "ok", si.si_signo, si.si_code, si.si_pid);

    /* --- B: a child cloned with no exit signal, already exited --- */
    p = spawn(0);
    kill(p, SIGTERM);
    nanosleep(&ts, 0);
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, WNOHANG, 0);
    printf("B1 wait4(-1, WNOHANG) with only a clone child: %ld %s\n", r, r < 0 ? err() : "acked");

    errno = 0;
    r = syscall(SYS_wait4, p, &st, WNOHANG, 0);
    printf("B2 wait4(clone_pid, WNOHANG): %ld %s\n", r, r < 0 ? err() : "acked");

    memset(&si, 0, sizeof si);
    errno = 0;
    r = syscall(SYS_waitid, P_PID, p, &si, WEXITED, 0);
    printf("B3 waitid(P_PID, WEXITED) on it: %ld %s\n", r, r < 0 ? err() : "acked");

    errno = 0;
    r = syscall(SYS_wait4, -1, &st, __WCLONE, 0);
    printf("B4 wait4(-1, __WCLONE): %ld pid=%d st=%#x %s\n", r, (int)r,
           r > 0 ? st : 0, r < 0 ? err() : "");

    /* --- C: a non-SIGCHLD signal (SIGTERM) is a clone child too, and it is
     * delivered to the parent - the other half of the same byte --- */
    sigset_t set, old;
    sigemptyset(&set);
    sigaddset(&set, SIGTERM);
    sigprocmask(SIG_BLOCK, &set, &old);
    p = spawn(SIGTERM);
    kill(p, SIGTERM);
    nanosleep(&ts, 0);
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, WNOHANG, 0);
    printf("C1 wait4(-1, WNOHANG), child cloned with SIGTERM: %ld %s\n", r, r < 0 ? err() : "acked");
    memset(&si, 0, sizeof si);
    errno = 0;
    r = syscall(SYS_rt_sigtimedwait, &set, &si, &ts, 8);
    printf("C2 sigtimedwait(SIGTERM): %ld %s si_signo=%d si_code=%d si_pid=%d\n", r,
           r < 0 ? err() : "ok", si.si_signo, si.si_code, si.si_pid);
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, __WALL, 0);
    printf("C3 wait4(-1, __WALL): %ld st=%#x %s\n", r, r > 0 ? st : 0, r < 0 ? err() : "");
    sigprocmask(SIG_SETMASK, &old, 0);

    /* --- D: a mixed set - the default wait must return the SIGCHLD child and
     * then answer ECHILD, with the clone child still alive --- */
    pid_t a = spawn(SIGCHLD);
    pid_t b = spawn(0);
    kill(a, SIGTERM);
    nanosleep(&ts, 0);
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, 0, 0);
    printf("D1 wait4(-1, 0) with both: %ld (a=%d b=%d) %s\n", r, a, b, r < 0 ? err() : "");
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, WNOHANG, 0);
    printf("D2 again with WNOHANG, clone child still alive: %ld %s\n", r, r < 0 ? err() : "acked");
    kill(b, SIGTERM);
    nanosleep(&ts, 0);
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, WNOHANG, 0);
    printf("D3 clone child now exited too, WNOHANG, no __WCLONE: %ld %s\n", r, r < 0 ? err() : "acked");
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, __WCLONE, 0);
    printf("D4 wait4(-1, __WCLONE): %ld (b=%d) st=%#x %s\n", r, b, r > 0 ? st : 0,
           r < 0 ? err() : "");

    /* --- E: two clone children, __WCLONE reaps both, then ECHILD --- */
    pid_t e1 = spawn(0), e2 = spawn(0);
    kill(e1, SIGTERM);
    kill(e2, SIGTERM);
    nanosleep(&ts, 0);
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, __WCLONE, 0);
    printf("E1 __WCLONE first: %ld %s\n", r, r < 0 ? err() : "");
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, __WCLONE, 0);
    printf("E2 __WCLONE second: %ld %s\n", r, r < 0 ? err() : "");
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, __WCLONE | WNOHANG, 0);
    printf("E3 __WCLONE third (none left): %ld %s\n", r, r < 0 ? err() : "acked");

    /* --- F: __WALL and __WCLONE together - __WALL wins --- */
    pid_t f1 = spawn(SIGCHLD);
    kill(f1, SIGTERM);
    nanosleep(&ts, 0);
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, __WALL | __WCLONE, 0);
    printf("F1 __WALL|__WCLONE on a SIGCHLD child: %ld %s\n", r, r < 0 ? err() : "");
    /* --- G: the blocking shapes. A wait with no child it may see must answer
     * at once rather than park for ever - that is the half a scan can get
     * wrong while every non-blocking answer is right. --- */
    pid_t g = spawn(0);
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, 0, 0);
    printf("G1 blocking wait4(-1, 0), clone child alive: %ld %s
", r, r < 0 ? err() : "acked");
    memset(&si, 0, sizeof si);
    errno = 0;
    r = syscall(SYS_waitid, P_ALL, 0, &si, WEXITED, 0);
    printf("G2 blocking waitid(P_ALL, WEXITED): %ld %s
", r, r < 0 ? err() : "acked");
    errno = 0;
    r = syscall(SYS_wait4, -1, &st, __WALL, 0);
    printf("G3 __WALL collects it once it exits: %ld %s
", r, r < 0 ? err() : "");
    kill(g, SIGTERM);
    return 0;
}
