#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static int errno_of(long r) { return r == 0 ? 0 : errno; }

struct answer {
    int setup;
    int dropped;
    int same_session;
    int zero;
    int sigcont;
    int tgkill_cont;
    int queue_cont;
    int usr1;
};

static int queue_cont(pid_t pid) {
    siginfo_t info;
    memset(&info, 0, sizeof info);
    info.si_signo = SIGCONT;
    info.si_code = SI_QUEUE;
    return (int)syscall(SYS_rt_sigqueueinfo, pid, SIGCONT, &info);
}

static void child(pid_t parent, int do_setsid, int drop, int out) {
    struct answer a;
    memset(&a, 0, sizeof a);
    if (do_setsid) {
        a.setup = (int)syscall(SYS_setsid) > 0 ? 0 : errno;
    }
    if (drop) {
        if (setresgid(65534, 65534, 65534) != 0 ||
            setresuid(65534, 65534, 65534) != 0) {
            a.setup = errno;
            write(out, &a, sizeof a);
            _exit(0);
        }
        a.dropped = 1;
    }
    a.same_session = (int)syscall(SYS_getsid, 0) == (int)syscall(SYS_getsid, parent);
    a.zero = errno_of(kill(parent, 0));
    a.sigcont = errno_of(kill(parent, SIGCONT));
    a.tgkill_cont = (int)syscall(SYS_tgkill, parent, parent, SIGCONT) == 0 ? 0 : errno;
    a.queue_cont = queue_cont(parent);
    a.usr1 = errno_of(kill(parent, SIGUSR1));
    write(out, &a, sizeof a);
    _exit(0);
}

static void swallowed(int sig) { (void)sig; }

int main(void) {
    signal(SIGUSR1, swallowed);
    int fds[2];
    pipe(fds);
    int shapes[4][2] = {{0, 1}, {1, 1}, {0, 0}, {1, 0}};
    const char *names[4] = {"no-setsid,dropped", "setsid,dropped", "no-setsid,root",
                            "setsid,root"};
    for (int i = 0; i < 4; i++) {
        pid_t pid = fork();
        if (pid == 0) {
            close(fds[0]);
            child(getppid(), shapes[i][0], shapes[i][1], fds[1]);
        }
        struct answer a;
        read(fds[0], &a, sizeof a);
        waitpid(pid, NULL, 0);
        printf("%-20s setup=%d dropped=%d same_session=%d zero=%d sigcont=%d tgkill_cont=%d queue_cont=%d usr1=%d\n",
               names[i], a.setup, a.dropped, a.same_session, a.zero, a.sigcont,
               a.tgkill_cont, a.queue_cont, a.usr1);
    }
    return 0;
}