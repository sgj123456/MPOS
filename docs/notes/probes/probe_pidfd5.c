// The fourth pidfd probe: the flag scopes, PIDFD_NONBLOCK's wait, and the
// door's queue answer.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef P_PIDFD
#define P_PIDFD 3
#endif
#ifndef PIDFD_NONBLOCK
#define PIDFD_NONBLOCK O_NONBLOCK
#endif

static void say(const char *fmt, ...) {
    va_list ap; va_start(ap, fmt); vprintf(fmt, ap); va_end(ap);
    putchar('\n'); fflush(stdout);
}
static const char *errname(int e) {
    switch (e) {
    case 0: return "0"; case EAGAIN: return "EAGAIN"; case EBADF: return "EBADF";
    case ECHILD: return "ECHILD"; case EFAULT: return "EFAULT"; case EINVAL: return "EINVAL";
    case EPERM: return "EPERM"; case ESRCH: return "ESRCH"; default: return "?";
    }
}
#define SHOW(expr) do { errno = 0; long r_ = (long)(expr); int e_ = errno; \
    say("%-64s = %-8ld errno %d %s", #expr, r_, e_, errname(e_)); } while (0)

struct seen { int signo, code, value, pid, uid; };
static int g_wfd;
static void reporter(int sig, siginfo_t *si, void *uc) {
    (void)uc;
    struct seen s = {sig, si->si_code, si->si_value.sival_int, si->si_pid, si->si_uid};
    (void)!write(g_wfd, &s, sizeof s);
}
static pid_t child(int *rfd, int nonblock, int newgrp) {
    int p[2]; pipe(p);
    pid_t c = fork();
    if (c == 0) {
        close(p[0]);
        if (newgrp) setpgid(0, 0);
        g_wfd = p[1];
        struct sigaction sa; memset(&sa, 0, sizeof sa);
        sa.sa_sigaction = reporter; sa.sa_flags = SA_SIGINFO;
        sigaction(SIGUSR1, &sa, NULL);
        sigset_t set; sigemptyset(&set); sigaddset(&set, SIGUSR1);
        if (nonblock) {
            // Block the signal so it stays pending for the record, but the
            // reporter still runs for USR1: unblocking would defeat it.
        }
        char r = 'r'; (void)!write(p[1], &r, 1);
        for (;;) pause();
    }
    close(p[1]); *rfd = p[0];
    char r; (void)!read(p[0], &r, 1);
    return c;
}
static int drain(int fd, struct seen *s) {
    struct pollfd p = {.fd = fd, .events = POLLIN};
    if (poll(&p, 1, 300) <= 0) return 0;
    return read(fd, s, sizeof *s) == (ssize_t)sizeof *s;
}

int main(void) {
    // ---- 1. PIDFD_NONBLOCK and waitid --------------------------------
    {
        int rfd; pid_t c = child(&rfd, 0, 0);
        int fd = (int)syscall(SYS_pidfd_open, c, PIDFD_NONBLOCK);
        say("1 pidfd=%d flags=0x%x", fd, fd >= 0 ? fcntl(fd, F_GETFL) : -1);
        siginfo_t si; memset(&si, 0x5a, sizeof si);
        errno = 0;
        int r = waitid(P_PIDFD, (id_t)fd, &si, WEXITED);
        say("1 waitid(no WNOHANG, live, NONBLOCK) = %d errno %d %s", r, errno, errname(errno));
        // The same pidfd after a plain open, then F_SETFL(O_NONBLOCK).
        int fd2 = (int)syscall(SYS_pidfd_open, c, 0);
        int fl = fcntl(fd2, F_GETFL);
        fcntl(fd2, F_SETFL, fl | O_NONBLOCK);
        errno = 0;
        r = waitid(P_PIDFD, (id_t)fd2, &si, WEXITED);
        say("1 waitid(after F_SETFL O_NONBLOCK) = %d errno %d %s (fl 0x%x -> 0x%x)",
            r, errno, errname(errno), fl, fcntl(fd2, F_GETFL));
        close(fd); close(fd2);
        kill(c, SIGKILL); waitpid(c, NULL, 0); close(rfd);
    }

    // ---- 2. the flags word on a process pidfd ------------------------
    for (unsigned f = 0; f <= 8; f++) {
        int rfd; pid_t c = child(&rfd, 0, f == 4 ? 1 : 0);
        int fd = (int)syscall(SYS_pidfd_open, c, 0);
        errno = 0;
        long r = syscall(SYS_pidfd_send_signal, fd, SIGUSR1, NULL, f);
        int e = errno;
        struct seen s; int got = drain(rfd, &s);
        say("2 flags=%u pgid=%d send=%-3ld errno=%-2d %-7s got=%d",
            f, getpgid(c), r, e, errname(e), got);
        if (kill(c, 0) == 0) kill(c, SIGKILL);
        waitpid(c, NULL, 0); close(fd); close(rfd);
    }

    // ---- 3. rt_sigqueueinfo's record fields --------------------------
    {
        int rfd; pid_t c = child(&rfd, 0, 0);
        siginfo_t info; memset(&info, 0, sizeof info);
        info.si_signo = SIGUSR1; info.si_code = SI_QUEUE;
        info.si_pid = 4242; info.si_uid = 4242; info.si_value.sival_int = 7;
        errno = 0;
        long r = syscall(SYS_rt_sigqueueinfo, c, SIGUSR1, &info);
        int e = errno;
        struct seen s;
        int got = drain(rfd, &s);
        say("3 rt_sigqueueinfo(SI_QUEUE pid/uid=4242) = %ld errno %d %s got=%d code=%d value=%d pid=%d uid=%d",
            r, e, errname(e), got, s.code, s.value, s.pid, s.uid);
        kill(c, SIGKILL); waitpid(c, NULL, 0); close(rfd);
    }

    // ---- 4. pidfd_send_signal with the target's queue full -----------
    {
        int p[2]; pipe(p);
        pid_t c = fork();
        if (c == 0) {
            close(p[0]);
            struct rlimit rl = {1, 1};
            setrlimit(RLIMIT_SIGPENDING, &rl);
            sigset_t set; sigemptyset(&set); sigaddset(&set, SIGRTMIN);
            sigprocmask(SIG_BLOCK, &set, NULL);
            char r = 'r'; (void)!write(p[1], &r, 1);
            for (;;) pause();
        }
        close(p[1]); char r; (void)!read(p[0], &r, 1);
        int fd = (int)syscall(SYS_pidfd_open, c, 0);
        // Fill the target's own user budget with sigqueue (the parent's limit
        // is the default, but the charge is the target user's total).
        siginfo_t q; memset(&q, 0, sizeof q);
        q.si_signo = SIGRTMIN; q.si_code = SI_QUEUE; q.si_value.sival_int = 1;
        errno = 0;
        long first = syscall(SYS_rt_sigqueueinfo, c, SIGRTMIN, &q);
        int fe = errno;
        errno = 0;
        long second = syscall(SYS_rt_sigqueueinfo, c, SIGRTMIN, &q);
        int se = errno;
        errno = 0;
        long pf = syscall(SYS_pidfd_send_signal, fd, SIGRTMIN, NULL, 0);
        int pe = errno;
        say("4 rt_sigqueueinfo #1=%ld (%d %s) #2=%ld (%d %s); pidfd_send_signal=%ld (%d %s)",
            first, fe, errname(fe), second, se, errname(se), pf, pe, errname(pe));
        kill(c, SIGKILL); waitpid(c, NULL, 0); close(fd); close(p[0]);
    }

    // ---- 5. a group with a live worker: where does a signal land? ----
    {
        int p[2]; pipe(p);
        pid_t c = fork();
        if (c == 0) {
            close(p[0]);
            pthread_t th;
            void *park(void *a) { (void)a; for (;;) pause(); return NULL; }
            // The child's main thread (leader) exits, the worker keeps the
            // group alive. The worker installs the reporter.
            struct sigaction sa; memset(&sa, 0, sizeof sa);
            sa.sa_sigaction = reporter; sa.sa_flags = SA_SIGINFO;
            g_wfd = p[1];
            sigaction(SIGUSR1, &sa, NULL);
            pthread_create(&th, NULL, park, NULL);
            char r = 'r'; (void)!write(p[1], &r, 1);
            pthread_exit(NULL);
        }
        close(p[1]); char r; (void)!read(p[0], &r, 1);
        usleep(100000);
        int fd = (int)syscall(SYS_pidfd_open, c, 0);
        say("5 pidfd_open(group with live worker) = %d errno %d %s", fd, errno, errname(errno));
        errno = 0;
        long sr = syscall(SYS_pidfd_send_signal, fd, SIGUSR1, NULL, 0);
        say("5 send to the group with the leader gone = %ld errno %d %s", sr, errno, errname(errno));
        struct seen s; int got = drain(p[0], &s);
        say("5 worker got=%d code=%d pid=%d uid=%d", got, s.code, s.pid, s.uid);
        // The worker is told to die, and then the leader is reaped.
        kill(c, SIGKILL);
        waitpid(c, NULL, 0);
        close(fd); close(p[0]);
    }

    say("== done ==");
    return 0;
}
