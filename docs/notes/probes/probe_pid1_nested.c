// Does an init's death reach a namespace *nested under* its own?
//
// The membership test `task_active_pid_ns(task) == pid_ns` matches only the
// namespace the dying init belongs to - a task in a namespace nested below it
// has a different active namespace, and would survive under that test alone.
// That decides the implementation: kill the members, or the members *and
// everything nested beneath them*.
//
// Run as `unshare -Ur <probe>`. The tree: the unsharing task makes namespace A
// and forks init_A, which makes namespace B and forks init_B. Then init_A is
// SIGKILLed from outside (which is a *forced* kill, so it lands), and the
// question is whether init_B - a task in B, one level below - goes with it.
// init_B holds a pipe's write end, so its death is end-of-file here.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void ms(int n) {
    struct timespec ts = {n / 1000, (n % 1000) * 1000000L};
    nanosleep(&ts, NULL);
}

int main(void) {
    int life[2];   // init_B holds the write end: EOF is its death
    int ready[2];
    if (pipe(life) != 0 || pipe(ready) != 0) {
        perror("pipe");
        return 2;
    }
    if (unshare(CLONE_NEWPID) != 0) {
        perror("unshare A");
        return 2;
    }
    pid_t init_a = fork();
    if (init_a == 0) {
        close(life[0]);
        if (unshare(CLONE_NEWPID) != 0) {
            perror("unshare B");
            _exit(2);
        }
        pid_t init_b = fork();
        if (init_b == 0) {
            // In B, one level below the namespace about to lose its init.
            for (;;) {
                ms(1000);
            }
        }
        printf("init_a: forked init_b (its inner init)\n");
        fflush(stdout);
        char *r = "ready\n";
        write(ready[1], r, 6);
        for (;;) {
            ms(1000);
        }
    }
    close(life[1]);
    close(ready[1]);
    // Wait for the tree to exist, then kill A's init from outside it.
    char buf[16];
    read(ready[0], buf, sizeof buf - 1);
    ms(200);
    printf("the tree is up; SIGKILL to A's init\n");
    kill(init_a, SIGKILL);
    int st = 0;
    waitpid(init_a, &st, 0);
    printf("A's init: signalled=%d (so the forced kill landed)\n",
           WIFSIGNALED(st) ? WTERMSIG(st) : -1);
    fcntl(life[0], F_SETFL, O_NONBLOCK);
    ms(500);
    char c;
    int n = read(life[0], &c, 1);
    printf("the task in the nested namespace B: %s\n",
           n == 0 ? "dead - the death reached one level down"
                  : (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK))
                        ? "alive - the death stopped at the namespace's own members"
                        : "unexpected");
    return 0;
}
