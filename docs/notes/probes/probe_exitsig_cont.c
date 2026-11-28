/*
 * Does a `clone(SIGCONT)` child's death *deliver* `SIGCONT` to a `SIG_DFL`,
 * unblocked parent - or is it dropped the way `SIGCHLD`/`SIGURG`/`SIGWINCH` are?
 *
 * `probe_exitsig.c`'s J row cannot tell: it reports delivery by whether the
 * helper *dies*, and a delivered `SIGCONT` has a no-op default action (resume),
 * so the helper survives either way. This probe makes the difference visible:
 * it stops the helper (SIGSTOP) and asks whether the child's death *resumes*
 * it. A delivered `SIGCONT` resumes a stopped process; a dropped one leaves it
 * stopped.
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

static void on_usr1(int s) { (void)s; _exit(7); }

/* A clone(sig) child: it announces itself then pauses until SIGUSR1 (exit 7). */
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

struct ts { long s, ns; };
static void nap(long ms) {
    struct ts t = {0, ms * 1000 * 1000};
    nanosleep((const struct timespec *)&t, 0);
}

int main(void) {
    /* --- SIGCONT as the exit byte --- */
    {
        int pfd[2];
        pipe(pfd);
        pid_t helper = fork();
        if (helper == 0) {
            close(pfd[0]);
            signal(SIGCONT, SIG_DFL);
            sigset_t none;
            sigemptyset(&none);
            sigprocmask(SIG_SETMASK, &none, 0);
            pid_t q = spawn(SIGCONT);
            /* Hand the clone child's pid to the observer, then stop. */
            if (write(pfd[1], &q, sizeof q) != sizeof q) _exit(9);
            close(pfd[1]);
            nap(200);               /* give the observer time to start waiting */
            raise(SIGSTOP);         /* stop; only a delivered SIGCONT resumes me */
            /* Resumed: report it by exiting 0 with a marker on stderr. */
            _exit(0);
        }
        close(pfd[1]);
        pid_t q = -1;
        if (read(pfd[0], &q, sizeof q) != sizeof q) { perror("read pid"); return 2; }
        close(pfd[0]);

        /* Wait for the helper to actually stop. */
        int st = 0;
        waitpid(helper, &st, WUNTRACED);
        int stopped = WIFSTOPPED(st);
        printf("helper stopped: %d (sig %d)\n", stopped, stopped ? WSTOPSIG(st) : -1);

        /* Now make the clone(SIGCONT) child die; its death should deliver
         * SIGCONT to the (stopped) helper and resume it on Linux. */
        kill(q, SIGUSR1);

        /* Watch for the helper to leave the stopped state. */
        int resumed = 0;
        for (int i = 0; i < 100; i++) {
            nap(20);
            int s2 = 0;
            pid_t r = waitpid(helper, &s2, WNOHANG | WUNTRACED | WCONTINUED);
            if (r == helper) {
                if (WIFCONTINUED(s2)) { resumed = 1; break; }
                if (WIFEXITED(s2) || WIFSIGNALED(s2)) { resumed = 1; break; }
            }
        }
        printf("SIGCONT exit byte: helper %s after the child's death\n",
               resumed ? "RESUMED (SIGCONT delivered)" : "still stopped (SIGCONT dropped)");
        kill(helper, SIGKILL);
        waitpid(helper, &st, 0);
        /* Collect the clone child too. */
        syscall(SYS_wait4, -1, &st, __WCLONE, 0);
    }

    /* --- control: SIGTERM as the exit byte, same stopped helper --- */
    {
        int pfd[2];
        pipe(pfd);
        pid_t helper = fork();
        if (helper == 0) {
            close(pfd[0]);
            signal(SIGTERM, SIG_IGN);   /* survive the delivery to observe it */
            sigset_t none;
            sigemptyset(&none);
            sigprocmask(SIG_SETMASK, &none, 0);
            pid_t q = spawn(SIGTERM);
            if (write(pfd[1], &q, sizeof q) != sizeof q) _exit(9);
            close(pfd[1]);
            nap(200);
            raise(SIGSTOP);
            _exit(0);
        }
        close(pfd[1]);
        pid_t q = -1;
        if (read(pfd[0], &q, sizeof q) != sizeof q) { perror("read pid"); return 2; }
        close(pfd[0]);
        int st = 0;
        waitpid(helper, &st, WUNTRACED);
        kill(q, SIGUSR1);
        int resumed = 0;
        for (int i = 0; i < 100; i++) {
            nap(20);
            int s2 = 0;
            pid_t r = waitpid(helper, &s2, WNOHANG | WUNTRACED | WCONTINUED);
            if (r == helper) { resumed = 1; break; }
        }
        printf("SIGTERM (SIG_IGN) exit byte: helper %s\n",
               resumed ? "left the stop" : "still stopped");
        kill(helper, SIGKILL);
        waitpid(helper, &st, 0);
        syscall(SYS_wait4, -1, &st, __WCLONE, 0);
    }
    return 0;
}
