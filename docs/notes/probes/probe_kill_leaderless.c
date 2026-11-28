/* probe_kill_leaderless - what a pid NUMBER names once the thread carrying it
 * has gone. Linux measured first (7.2.11), six shapes.
 *
 * The question these answer: `kill` names a process, `tkill` names a thread,
 * and the two numbers outlive their threads differently. A group whose leader
 * thread exited under a live worker still answers for the leader's number; a
 * worker's number dies with the worker.
 *
 * Build:  gcc -O1 -pthread -o probe_kill_leaderless probe_kill_leaderless.c
 * Run:    ./probe_kill_leaderless
 *
 * Expected on Linux 7.2.11 (this is the reference t-kill-numbers is measured
 * against, with docs/notes/ §6.77e carrying the output):
 *   kill(leaderless)   = 0, and SIGKILL reaps it
 *   kill(zombie)       = 0
 *   kill(reaped)       = -1 ESRCH
 *   tkill(dead leader) = 0, and the worker's handler does NOT run
 *   tkill(zombie)      = 0
 *   tkill(reaped)      = -1 ESRCH
 *   tkill(dead worker) = -1 ESRCH while the group lives
 *
 * The shared flag has to be a MAP_SHARED page: a plain `static` is not shared
 * with a forked child, and reading it "no" for both doors is how the first
 * version of this probe lied (p5.c).
 */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define SAY(fmt, ...) printf(fmt "\n", ##__VA_ARGS__)

static void *park_forever(void *a) {
    for (;;) usleep(100000);
    return NULL;
}

/* A group whose leader thread exited, its worker parked under the same
 * number. `pthread_exit` in the leader ends that thread alone. */
static pid_t leaderless(void) {
    pid_t p = fork();
    if (p == 0) {
        pthread_t t;
        pthread_create(&t, NULL, park_forever, NULL);
        usleep(200000);
        pthread_exit(NULL);
    }
    return p;
}

/* Every thread gone, not yet reaped. */
static pid_t zombie(void) {
    pid_t q = fork();
    if (q == 0) _exit(7);
    return q;
}

static volatile sig_atomic_t *ran;
static void handler(int s) { (void)s; *ran = 1; }

static void *shortlived(void *a) {
    *(volatile pid_t *)a = syscall(SYS_gettid);
    usleep(150000);
    return NULL;
}

int main(void) {
    int st;
    ran = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    struct sigaction sa;
    sa.sa_handler = handler;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0;
    sigaction(SIGUSR1, &sa, NULL);

    /* ---- shape 1: the leader thread has exited, its worker is parked ---- */
    pid_t p = leaderless();
    usleep(700000);
    errno = 0;
    int k = kill(p, 0);
    SAY("kill(leaderless %d, 0)       = %d errno=%d", (int)p, k, errno);
    errno = 0;
    long tk = syscall(SYS_tkill, p, 0);
    SAY("tkill(exited leader %d, 0)   = %ld errno=%d", (int)p, tk, errno);
    errno = 0;
    long tg = syscall(SYS_tgkill, p, p, 0);
    SAY("tgkill(%d, %d, 0)            = %ld errno=%d", (int)p, (int)p, tg, errno);

    /* The decisive reading: a real signal at a *process* number reaches the
     * worker; the same signal at the dead leader's *thread* number does not. */
    *ran = 0;
    errno = 0;
    long d1 = syscall(SYS_tkill, p, SIGUSR1);
    usleep(400000);
    SAY("tkill(exited leader %d, SIGUSR1) = %ld errno=%d", (int)p, d1, errno);
    SAY("  worker handler ran? %s", *ran ? "YES" : "no");
    *ran = 0;
    errno = 0;
    int d2 = kill(p, SIGUSR1);
    usleep(400000);
    SAY("kill(leaderless %d, SIGUSR1)  = %d errno=%d", (int)p, d2, errno);
    SAY("  worker handler ran? %s", *ran ? "YES" : "no");

    errno = 0;
    int killret = kill(p, SIGKILL);
    SAY("kill(leaderless %d, SIGKILL) = %d errno=%d", (int)p, killret, errno);
    SAY("  waitpid=%d status=0x%x", (int)waitpid(p, &st, 0), st);

    /* ---- shape 2: a whole zombie - every thread gone, number still owned ---- */
    pid_t q = zombie();
    usleep(300000);
    errno = 0;
    int z1 = kill(q, 0);
    SAY("kill(zombie %d, 0)           = %d errno=%d", (int)q, z1, errno);
    errno = 0;
    long z2 = syscall(SYS_tkill, q, 0);
    SAY("tkill(zombie %d, 0)          = %ld errno=%d", (int)q, z2, errno);
    waitpid(q, &st, 0);

    /* ---- shape 3: the same number once nobody owns it ---- */
    errno = 0;
    int r1 = kill(q, 0);
    SAY("kill(reaped %d, 0)           = %d errno=%d", (int)q, r1, errno);
    errno = 0;
    long r2 = syscall(SYS_tkill, q, 0);
    SAY("tkill(reaped %d, 0)          = %ld errno=%d", (int)q, r2, errno);

    /* ---- shape 4: a worker's number dies with the worker, group alive ---- */
    pid_t *wtid = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    pid_t w = fork();
    if (w == 0) {
        pthread_t t;
        pthread_create(&t, NULL, shortlived, wtid);
        usleep(600000); /* the worker is gone; this leader still lives */
        _exit(0);
    }
    usleep(400000);
    errno = 0;
    long w1 = syscall(SYS_tkill, *wtid, 0);
    SAY("tkill(dead worker %d, 0)     = %ld errno=%d", (int)*wtid, w1, errno);
    errno = 0;
    int w2 = kill(*wtid, 0);
    SAY("kill(dead worker %d, 0)      = %d errno=%d", (int)*wtid, w2, errno);
    kill(w, SIGKILL);
    waitpid(w, &st, 0);
    return 0;
}
