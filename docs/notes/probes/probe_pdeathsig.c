#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <signal.h>
#include <unistd.h>
#include <sys/prctl.h>
#include <sys/wait.h>

static void show(const char *what, long rc) {
    int e = errno;
    printf("%-44s rc=%-4ld errno=%d (%s)\n", what, rc, e, strerror(e));
}
static unsigned int get_sig(void) {
    unsigned int v = 0xffffffffu;
    errno = 0;
    long rc = prctl(PR_GET_PDEATHSIG, &v);
    if (rc != 0) return 0xeeeeeeeeu;
    return v;
}

int main(void) {
    printf("fresh process: get -> %u\n", get_sig());
    errno = 0; long rc = prctl(PR_SET_PDEATHSIG, SIGUSR1); show("set SIGUSR1", rc);
    printf("  read back %u\n", get_sig());
    errno = 0; rc = prctl(PR_SET_PDEATHSIG, 0); show("set 0 (clear)", rc);
    printf("  read back %u\n", get_sig());
    errno = 0; rc = prctl(PR_SET_PDEATHSIG, 100); show("set 100 (not a signal)", rc);
    printf("  read back %u\n", get_sig());
    errno = 0; rc = prctl(PR_SET_PDEATHSIG, SIGKILL); show("set SIGKILL", rc);
    printf("  read back %u\n", get_sig());
    errno = 0; rc = prctl(PR_SET_PDEATHSIG, SIGSTOP); show("set SIGSTOP", rc);
    printf("  read back %u\n", get_sig());
    errno = 0; rc = prctl(PR_SET_PDEATHSIG, -1); show("set -1", rc);
    errno = 0; rc = prctl(PR_GET_PDEATHSIG, (unsigned int *)0); show("get with NULL", rc);
    errno = 0; rc = prctl(PR_SET_PDEATHSIG, 0); show("clear for the fork test", rc);

    /* fork clears it; exec keeps it */
    prctl(PR_SET_PDEATHSIG, SIGUSR2);
    pid_t c = fork();
    if (c == 0) _exit(get_sig() == 0 ? 0 : 1);
    int st; waitpid(c, &st, 0);
    printf("fork child inherits nothing -> %s\n", WIFEXITED(st) && WEXITSTATUS(st) == 0 ? "yes" : "NO");

    /* the delivery: a middle process exits, its child has pdeathsig set */
    for (int with_signal = 0; with_signal <= 1; with_signal++) {
        int p[2]; pipe(p);
        pid_t middle = fork();
        if (middle == 0) {
            close(p[0]);
            pid_t victim = fork();
            if (victim == 0) {
                if (with_signal) prctl(PR_SET_PDEATHSIG, SIGUSR1);
                char b[1];
                ssize_t n = read(p[0], b, 1);   /* blocks: middle still holds the write end? no - closed */
                _exit(n == 0 ? 7 : 8);
            }
            _exit(0);   /* the victim's parent dies here */
        }
        close(p[0]); close(p[1]);
        int st2; waitpid(middle, &st2, 0);
        /* the victim is reparented to us (init in a real system): wait for it */
        int st3 = 0;
        pid_t got = waitpid(-1, &st3, 0);
        if (got < 0) {
            printf("victim (pdeathsig=%s): no child to wait for (errno %d)\n",
                   with_signal ? "SIGUSR1" : "none", errno);
        } else if (WIFSIGNALED(st3)) {
            printf("victim (pdeathsig=%s): died by signal %d\n", with_signal ? "SIGUSR1" : "none", WTERMSIG(st3));
        } else if (WIFEXITED(st3)) {
            printf("victim (pdeathsig=%s): exited %d (0-byte read means the parent died)\n",
                   with_signal ? "SIGUSR1" : "none", WEXITSTATUS(st3));
        }
    }
    return 0;
}
