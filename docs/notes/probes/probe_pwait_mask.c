#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/wait.h>
#include <unistd.h>
#include <sys/syscall.h>
static volatile sig_atomic_t ran = 0;
static void handler(int sig) {
    sigset_t cur; sigprocmask(SIG_SETMASK, NULL, &cur);
    ran = 1;
    fprintf(stderr, "handler ran sig=%d usr1_blocked=%d\n", sig, sigismember(&cur, SIGUSR1));
}
int main(void) {
    sigset_t block, waitmask, cur;
    sigemptyset(&block); sigaddset(&block, SIGUSR1);
    sigprocmask(SIG_BLOCK, &block, NULL);
    struct sigaction sa; memset(&sa,0,sizeof sa); sa.sa_handler = handler; sigemptyset(&sa.sa_mask); sa.sa_flags = 0; sigaction(SIGUSR1,&sa,NULL);
    int ep = epoll_create1(0);
    pid_t pid = fork();
    if (pid == 0) { usleep(100000); kill(getppid(), SIGUSR1); _exit(0); }
    sigemptyset(&waitmask);
    struct epoll_event ev;
    errno = 0;
    int r = syscall(SYS_epoll_pwait, ep, &ev, 1, 1000, &waitmask, 8);
    int e = errno;
    sigprocmask(SIG_SETMASK, NULL, &cur);
    printf("epoll_pwait r=%d errno=%d ran=%d usr1_blocked_after=%d\n", r, e, ran, sigismember(&cur, SIGUSR1));
    waitpid(pid, NULL, 0);
    return 0;
}
