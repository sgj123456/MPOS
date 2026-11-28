// When a pid namespace's init dies, who exactly dies with it?
//
// Linux's `zap_pid_ns_processes` tests two clauses: a task *in* the namespace
// (`task_active_pid_ns == ns`), and a task whose *children* go into it
// (`nsproxy->pid_ns_for_children == ns`) - which is the caller of
// `unshare(CLONE_NEWPID)` itself. The second is the one worth measuring before
// it is implemented: if it is true, then the ordinary "unshare, fork the init,
// wait for it" program is killed by its own child's exit, and any test written
// around that shape is not Linux's behaviour at all.
//
// Run as `unshare -Ur <probe>`. The watcher is forked *before* the pid
// namespace exists, so it is outside and survives to report: end-of-file
// without the second line means the unsharing task died at the init's death.
#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void ms(int n) {
    struct timespec ts = {n / 1000, (n % 1000) * 1000000L};
    nanosleep(&ts, NULL);
}

int main(void) {
    int said[2];
    if (pipe(said) != 0) {
        perror("pipe");
        return 2;
    }
    pid_t watcher = fork();
    if (watcher == 0) {
        // Read to end-of-file, a line at a time: a killed writer shows up as
        // the stream simply stopping.
        close(said[1]);
        char buf[128];
        ssize_t n;
        while ((n = read(said[0], buf, sizeof buf - 1)) > 0) {
            buf[n] = 0;
            printf("watcher: %s", buf);
            fflush(stdout);
        }
        printf("watcher: end of file - the unsharing task is gone\n");
        return 0;
    }
    close(said[0]);
    signal(SIGPIPE, SIG_IGN);

    if (unshare(CLONE_NEWPID) != 0) {
        perror("unshare(CLONE_NEWPID)");
        return 2;
    }
    pid_t init = fork();
    if (init == 0) {
        ms(300);
        _exit(7);
    }
    // The task whose children go into the dying namespace: the question.
    {
        char *a = "unsharing task: alive before the init's death\n";
        write(said[1], a, strlen(a));
    }
    ms(600);
    int st = 0;
    pid_t got = waitpid(init, &st, 0);
    char buf[128];
    int n = snprintf(buf, sizeof buf,
                     "unsharing task: reaped the init pid=%d exited=%d code=%d\n",
                     (int)got, WIFEXITED(st), WIFEXITED(st) ? WEXITSTATUS(st) : -1);
    write(said[1], buf, n);
    printf("unsharing task: reached the end of main alive\n");
    ms(200);
    return 0;
}
