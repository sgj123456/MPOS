#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static volatile sig_atomic_t fired;

static void handler(int sig) { fired += sig; }

static void *thread_main(void *arg) {
    (void)arg;
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = handler;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGUSR1, &sa, NULL);
    /* Give the main thread time to read the table it shares. */
    usleep(100000);
    return NULL;
}

int main(void) {
    struct sigaction old;
    pthread_t t;
    pthread_create(&t, NULL, thread_main, NULL);
    pthread_join(t, NULL);
    memset(&old, 0, sizeof old);
    sigaction(SIGUSR1, NULL, &old);
    printf("thread installs, main reads: %s\n",
           old.sa_handler == handler ? "shared" : "copy");

    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = SIG_IGN;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGUSR2, &sa, NULL);

    int fds[2];
    pipe(fds);
    pid_t pid = fork();
    if (pid == 0) {
        close(fds[0]);
        struct sigaction q;
        memset(&q, 0, sizeof q);
        sigaction(SIGUSR2, NULL, &q);
        char answer = q.sa_handler == SIG_IGN ? 1 : 0;
        write(fds[1], &answer, 1);
        _exit(0);
    }
    close(fds[1]);
    char answer = 0;
    read(fds[0], &answer, 1);
    waitpid(pid, NULL, 0);
    printf("fork child inherits SIG_IGN: %s\n", answer ? "yes" : "no");

    /* The main thread's own table after the child's death: a change made to
     * the shared thread table is visible on the leader, not per-thread. */
    struct sigaction q;
    memset(&q, 0, sizeof q);
    sigaction(SIGUSR1, NULL, &q);
    printf("main reads its own table after thread install: %s\n",
           q.sa_handler == handler ? "shared" : "copy");
    return 0;
}