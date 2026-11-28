/*
 * The other half of item 65's named divergence: a *leader* exits while a
 * thread of its group is still alive. Where does the leader's child go - an
 * alive thread of the group (the shape the thread-exit measurement found), or
 * the pid namespace's reaper (init)?
 *
 * `pthread_exit` from `main` ends only the calling thread: the process stays
 * up on its worker, and the leader's slot becomes the zombie thread Linux
 * keeps for a dead group leader.
 *
 * Build: cc -O0 -g -o probe_leader_exit probe_leader_exit.c -lpthread
 */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static long tid(void) { return syscall(SYS_gettid); }

static pid_t leader;
static pid_t child;

/* One `status` line, copied out (the file is re-read per call). */
static void status_line(pid_t p, const char *key) {
    char path[64], buf[4096], want[64];
    snprintf(path, sizeof path, "/proc/%d/status", (int)p);
    FILE *f = fopen(path, "r");
    if (!f) {
        printf("  %-40s open -> %s\n", path, strerror(errno));
        return;
    }
    size_t n = fread(buf, 1, sizeof buf - 1, f);
    fclose(f);
    buf[n] = 0;
    snprintf(want, sizeof want, "%s:", key);
    for (char *line = buf, *nl; line && *line; line = nl ? nl + 1 : NULL) {
        nl = strchr(line, '\n');
        if (nl) *nl = 0;
        if (!strncmp(line, want, strlen(want))) {
            char *v = line + strlen(want);
            while (*v == '\t' || *v == ' ') v++;
            printf("  %-40s = %s\n", want, v);
            return;
        }
    }
    printf("  %-40s = (no such line)\n", want);
}

static void children_of(pid_t p, pid_t t) {
    char path[64], buf[4096];
    snprintf(path, sizeof path, "/proc/%d/task/%d/children", (int)p, (int)t);
    FILE *f = fopen(path, "r");
    if (!f) {
        printf("  %-40s open -> %s\n", path, strerror(errno));
        return;
    }
    size_t n = fread(buf, 1, sizeof buf - 1, f);
    fclose(f);
    buf[n] = 0;
    printf("  %-40s = \"%s\" (%zu bytes)\n", path, buf, n);
}

static void *worker(void *arg) {
    (void)arg;
    /* Wait until the leader has forked and is about to go. */
    while (child == 0) usleep(500);
    usleep(50000);
    printf("worker %ld alive; leader %d is gone\n", tid(), (int)leader);
    printf("-- the leader's own record --\n");
    status_line(leader, "PPid");
    status_line(leader, "Pid");
    printf("-- the child's record --\n");
    status_line(child, "PPid");
    children_of(leader, tid());
    children_of(leader, leader);
    children_of(getpid(), tid());
    /* Release the child; then say who collected it. */
    kill(child, SIGTERM);
    int st = 0;
    pid_t got = waitpid(child, &st, 0);
    printf("worker waitpid(%d) = %d errno %s status %d\n", (int)child, (int)got,
           got < 0 ? strerror(errno) : "-", st);
    exit(0);
}

int main(void) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    leader = (pid_t)tid();
    pthread_t th;
    if (pthread_create(&th, NULL, worker, NULL) != 0) return 1;
    printf("this process %d, leader %d, parent %d\n", (int)getpid(), (int)leader,
           (int)getppid());
    child = fork();
    if (child == 0) {
        /* Report own ppid, then park for the worker's SIGTERM. */
        printf("child %d says getppid %d\n", (int)getpid(), (int)getppid());
        for (;;) pause();
    }
    printf("leader %d forked child %d; leaving on pthread_exit\n", (int)leader,
           (int)child);
    pthread_exit(NULL);
}
