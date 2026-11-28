// The pidfd corners probe 6 left open: what each signal scope does with a
// siginfo_t, and what a scope names when the group's leader is a zombie but a
// worker still runs.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef P_PIDFD
#define P_PIDFD 3
#endif
#define PIDFD_SIGNAL_THREAD 1
#define PIDFD_SIGNAL_THREAD_GROUP 2
#define PIDFD_SIGNAL_PROCESS_GROUP 4

static void say(const char *fmt, ...) {
    va_list ap; va_start(ap, fmt); vprintf(fmt, ap); va_end(ap);
    putchar('\n'); fflush(stdout);
}
static const char *errname(int e) {
    switch (e) {
    case 0: return "0"; case EAGAIN: return "EAGAIN"; case EBADF: return "EBADF";
    case ECHILD: return "ECHILD"; case EFAULT: return "EFAULT"; case EINVAL: return "EINVAL";
    case EPERM: return "EPERM"; case ESRCH: return "ESRCH"; case ENOENT: return "ENOENT";
    case EINTR: return "EINTR"; default: return "?";
    }
}
#define SHOW(expr) do { errno = 0; long r_ = (long)(expr); int e_ = errno; \
    printf("%-72s = %-6ld errno %d %s\n", #expr, r_, e_, errname(e_)); } while (0)

struct seen { int signo, code, value, pid, uid; };
static int g_wfd;
static void reporter(int sig, siginfo_t *si, void *uc) {
    (void)uc;
    struct seen s = {sig, si->si_code, si->si_value.sival_int, si->si_pid, si->si_uid};
    (void)!write(g_wfd, &s, sizeof s);
}
static int drain(int fd, struct seen *s) {
    struct pollfd p = {.fd = fd, .events = POLLIN};
    if (poll(&p, 1, 300) <= 0) return 0;
    return read(fd, s, sizeof *s) == (ssize_t)sizeof *s;
}

static pid_t child(int *rfd, int newgrp) {
    int p[2]; pipe(p);
    pid_t c = fork();
    if (c == 0) {
        close(p[0]);
        if (newgrp) setpgid(0, 0);
        g_wfd = p[1];
        struct sigaction sa; memset(&sa, 0, sizeof sa);
        sa.sa_sigaction = reporter; sa.sa_flags = SA_SIGINFO;
        sigaction(SIGUSR1, &sa, NULL);
        char r = 'r'; (void)!write(p[1], &r, 1);
        for (;;) pause();
    }
    close(p[1]); *rfd = p[0];
    char r; (void)!read(p[0], &r, 1);
    return c;
}

int main(void) {
    say("== pidfd probe 7, Linux 7.2.11 ==");
    siginfo_t info;

    // 1. every legal scope with a matching, custom siginfo.
    for (unsigned f = 0; f <= 4; f++) {
        if (f == 3) continue;
        int rfd; pid_t c = child(&rfd, f == 4);
        int fd = (int)syscall(SYS_pidfd_open, c, 0);
        memset(&info, 0, sizeof info);
        info.si_signo = SIGUSR1; info.si_code = SI_QUEUE;
        info.si_pid = 4242; info.si_uid = 4242; info.si_value.sival_int = 77;
        errno = 0;
        long r = syscall(SYS_pidfd_send_signal, fd, SIGUSR1, &info, f);
        int e = errno;
        struct seen s; int got = drain(rfd, &s);
        printf("1 flags=%u send=%-3ld errno=%-2d %-7s got=%d code=%d value=%d pid=%d uid=%d\n",
               f, r, e, errname(e), got, s.code, s.value, s.pid, s.uid);
        kill(c, SIGKILL); waitpid(c, NULL, 0); close(fd); close(rfd);
    }

    // 2. a zombie process (exited, not reaped) and each scope.
    for (unsigned f = 0; f <= 4; f++) {
        if (f == 3) continue;
        pid_t c = fork();
        if (c == 0) _exit(9);
        usleep(100000);
        int fd = (int)syscall(SYS_pidfd_open, c, 0);
        errno = 0;
        long r0 = syscall(SYS_pidfd_send_signal, fd, 0, NULL, f);
        int e0 = errno;
        errno = 0;
        long r1 = syscall(SYS_pidfd_send_signal, fd, SIGTERM, NULL, f);
        int e1 = errno;
        printf("2 zombie flags=%u sig0=%ld/%d %s sigTERM=%ld/%d %s\n",
               f, r0, e0, errname(e0), r1, e1, errname(e1));
        waitpid(c, NULL, 0);
        errno = 0;
        long r2 = syscall(SYS_pidfd_send_signal, fd, SIGTERM, NULL, f);
        int e2 = errno;
        printf("  reaped flags=%u sigTERM=%ld/%d %s\n", f, r2, e2, errname(e2));
        close(fd);
    }

    // 3. leader gone, worker alive: which scope reaches the worker?
    for (unsigned f = 0; f <= 4; f++) {
        if (f == 3) continue;
        int p[2]; pipe(p);
        pid_t c = fork();
        if (c == 0) {
            close(p[0]);
            void *park(void *a) { (void)a; for (;;) pause(); return NULL; }
            pthread_t th;
            g_wfd = p[1];
            struct sigaction sa; memset(&sa, 0, sizeof sa);
            sa.sa_sigaction = reporter; sa.sa_flags = SA_SIGINFO;
            sigaction(SIGUSR1, &sa, NULL);
            pthread_create(&th, NULL, park, NULL);
            char r = 'r'; (void)!write(p[1], &r, 1);
            pthread_exit(NULL);
        }
        close(p[1]); char r; (void)!read(p[0], &r, 1);
        usleep(100000);
        int fd = (int)syscall(SYS_pidfd_open, c, 0);
        errno = 0;
        long sr = syscall(SYS_pidfd_send_signal, fd, SIGUSR1, NULL, f);
        int e = errno;
        struct seen s; int got = drain(p[0], &s);
        printf("3 leader-zombie flags=%u send=%-3ld errno=%-2d %-7s worker_got=%d\n",
               f, sr, e, errname(e), got);
        kill(c, SIGKILL); waitpid(c, NULL, 0); close(fd); close(p[0]);
    }

    // 4. process-group scope: two children share a group; who is reached?
    {
        int p[2]; pipe(p);
        pid_t leader = fork();
        if (leader == 0) {
            setpgid(0, 0);
            g_wfd = p[1];
            struct sigaction sa; memset(&sa, 0, sizeof sa);
            sa.sa_sigaction = reporter; sa.sa_flags = SA_SIGINFO;
            sigaction(SIGUSR1, &sa, NULL);
            pid_t second = fork();
            if (second == 0) {
                g_wfd = -1;
                struct sigaction sb; memset(&sb, 0, sizeof sb);
                sb.sa_handler = SIG_IGN;
                sigaction(SIGUSR1, &sb, NULL);
                for (;;) pause();
            }
            char r = 'r'; (void)!write(p[1], &r, 1);
            for (;;) pause();
        }
        close(p[1]); char r; (void)!read(p[0], &r, 1);
        usleep(100000);
        int fd = (int)syscall(SYS_pidfd_open, leader, 0);
        errno = 0;
        long sr = syscall(SYS_pidfd_send_signal, fd, SIGUSR1, NULL, 4);
        int e = errno;
        struct seen s; int got = drain(p[0], &s);
        printf("4 group scope: send=%ld/%d %s leader_got=%d\n", sr, e, errname(e), got);
        kill(-leader, SIGKILL); waitpid(leader, NULL, 0); close(fd); close(p[0]);
    }

    // 5. the same group scope, but the pidfd names a non-leader process.
    {
        int rfd; pid_t c = child(&rfd, 0);
        int fd = (int)syscall(SYS_pidfd_open, c, 0);
        SHOW(syscall(SYS_pidfd_send_signal, fd, 0, NULL, 4));
        kill(c, SIGKILL); waitpid(c, NULL, 0); close(fd); close(rfd);
    }

    // 6. waitid blocking after the process is already reaped, no WNOHANG.
    {
        pid_t c = fork();
        if (c == 0) _exit(4);
        usleep(100000);
        int fd = (int)syscall(SYS_pidfd_open, c, 0);
        waitpid(c, NULL, 0);
        siginfo_t si;
        SHOW(waitid(P_PIDFD, (id_t)fd, &si, WEXITED));
        close(fd);
    }

    say("== done ==");
    return 0;
}
