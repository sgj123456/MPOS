/*
 * Item 66's named divergence, measured from the outside: what does a parent
 * see when `exit_group(2)` is called by a thread that is **not** the group's
 * leader?
 *
 * Linux's `do_group_exit` ends every thread of the group, and the group's
 * death is reported to the parent by the *leader* - so the parent should reap
 * the leader's pid with the code the caller passed, however many threads the
 * group had. This kernel's `exit_group` marks the siblings exited and runs the
 * caller's own exit path, and item 66's leader gate then suppresses both the
 * record and the notification for a caller that is not the leader: a
 * multithreaded program's parent can be told `ECHILD` where Linux hands it the
 * leader's status.
 *
 * The questions:
 *
 *   A. a worker calls `exit_group(7)` while the leader is paused: does the
 *      parent's `waitpid(leader)` return, with which status, and what
 *      `SIGCHLD` record does it carry?
 *   B. the control: the *leader* calls `exit_group(3)` with a worker alive.
 *   C. the leader leaves first on `pthread_exit` and the worker later calls
 *      `exit_group(7)`: is the leader reapable while the worker still runs,
 *      and with which code does the parent's wait finally answer?
 *   D. is the worker's own tid a child of the parent at all (it is not)?
 *
 * Build: cc -O0 -g -o probe_exit_group_thread probe_exit_group_thread.c -lpthread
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
#include <time.h>
#include <unistd.h>

static long tid(void) { return syscall(SYS_gettid); }

static double now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1000.0 + ts.tv_nsec / 1e6;
}

static double t0;

static void *leave_group(void *p) {
    long code = (long)p;
    printf("    worker %ld: sleeping, then exit_group(%ld)\n", tid(), code);
    usleep(150 * 1000);
    printf("    worker %ld: exit_group(%ld) at t=%.0f ms\n", tid(), code,
           now_ms() - t0);
    syscall(SYS_exit_group, code);
    /* Linux does not return from this door. */
    _exit((int)code);
}

/* The plain thread door: the worker leaves on `SYS_exit`, without naming the
 * group, so the group's own exit code is never written. */
static void *leave_thread(void *p) {
    long code = (long)p;
    printf("    worker %ld: sleeping, then exit(%ld)\n", tid(), code);
    usleep(150 * 1000);
    printf("    worker %ld: exit(%ld) at t=%.0f ms\n", tid(), code,
           now_ms() - t0);
    syscall(SYS_exit, code);
    _exit((int)code);
}

/* A fresh process group leader: the child forks nothing, but starts one thread
 * and reports its tid back so the parent can ask about it directly.
 *
 * `worker_plain` picks the worker's own door: `exit_group` (0) or `exit` (1). */
static pid_t spawn(int leader_mode, long worker_code, int worker_plain,
                   pid_t *worker_out) {
    int p[2];
    if (pipe(p) != 0) return -1;
    pid_t c = fork();
    if (c == 0) {
        close(p[0]);
        pthread_t th;
        void *(*body)(void *) = worker_plain ? leave_thread : leave_group;
        if (pthread_create(&th, NULL, body, (void *)worker_code) != 0)
            _exit(99);
        /* The worker prints its own tid; the thread that reads it here cannot.
         * A second thread would be a second thread, so the tid travels through
         * a promise the worker keeps: `pthread_self` is the kernel tid for
         * this libc, and the worker's first line above carries it too. */
        pid_t w = (pid_t)(long)th;
        if (write(p[1], &w, sizeof w) != (ssize_t)sizeof w) _exit(98);
        printf("    leader %ld: worker tid %d reported\n", tid(), (int)w);
        if (leader_mode == 0) {
            for (;;) pause();
        } else if (leader_mode == 1) {
            usleep(80 * 1000);
            printf("    leader %ld: exit_group(3) at t=%.0f ms\n", tid(),
                   now_ms() - t0);
            syscall(SYS_exit_group, 3);
            _exit(3);
        } else {
            printf("    leader %ld: pthread_exit at t=%.0f ms\n", tid(),
                   now_ms() - t0);
            pthread_exit(NULL);
        }
    }
    close(p[1]);
    pid_t w = 0;
    if (read(p[0], &w, sizeof w) != (ssize_t)sizeof w) w = 0;
    close(p[0]);
    *worker_out = w;
    return c;
}

static const char *chld_code(int si_code) {
    switch (si_code) {
    case CLD_EXITED: return "CLD_EXITED";
    case CLD_KILLED: return "CLD_KILLED";
    case CLD_DUMPED: return "CLD_DUMPED";
    default: return "?";
    }
}

/* Drain whatever `SIGCHLD` records the parent holds (the signal is blocked,
 * so they wait for this call rather than running a handler). */
static void drain_sigchld(const sigset_t *set) {
    for (int i = 0; i < 4; i++) {
        siginfo_t si;
        memset(&si, 0, sizeof si);
        struct timespec ts = {0, 20 * 1000 * 1000};
        int r = sigtimedwait(set, &si, &ts);
        if (r < 0) {
            printf("    SIGCHLD record %d: none (%s)\n", i, strerror(errno));
            return;
        }
        printf("    SIGCHLD record %d: si_pid %d si_code %s si_status %d\n", i,
               (int)si.si_pid, chld_code(si.si_code), si.si_status);
    }
    printf("    SIGCHLD record 4+: more than four queued\n");
}

static const char *state_of(pid_t p) {
    static char buf[256];
    char path[64];
    snprintf(path, sizeof path, "/proc/%d/stat", (int)p);
    FILE *f = fopen(path, "r");
    if (!f) return strerror(errno);
    size_t n = fread(buf, 1, sizeof buf - 1, f);
    fclose(f);
    buf[n] = 0;
    char *z = strrchr(buf, ')');
    if (!z) return "?";
    char *s = z + 1;
    while (*s == ' ') s++;
    static char out[8];
    out[0] = *s;
    out[1] = 0;
    return out;
}

static void scenario_a(const sigset_t *set) {
    printf("\nA. a worker calls exit_group(7) while the leader pauses\n");
    pid_t worker = 0;
    pid_t c = spawn(0, 7, 0, &worker);
    printf("  parent: leader %d, worker %d\n", (int)c, (int)worker);
    int st = 0;
    pid_t got = waitpid(c, &st, 0);
    printf("  waitpid(%d) = %d, status 0x%x (exited %d, code %d) at t=%.0f ms\n",
           (int)c, (int)got, st, WIFEXITED(st), WEXITSTATUS(st),
           now_ms() - t0);
    printf("  /proc/%d/stat now: %s\n", (int)c, state_of(c));
    /* D: the worker is not a child of this parent, whatever it did. */
    errno = 0;
    int wst = 0;
    pid_t wgot = waitpid(worker, &wst, WNOHANG);
    printf("  waitpid(worker %d, WNOHANG) = %d, errno %s\n", (int)worker,
           (int)wgot, wgot < 0 ? strerror(errno) : "-");
    drain_sigchld(set);
}

static void scenario_b(const sigset_t *set) {
    printf("\nB. control: the leader calls exit_group(3) with a worker alive\n");
    pid_t worker = 0;
    pid_t c = spawn(1, 7, 0, &worker);
    printf("  parent: leader %d, worker %d\n", (int)c, (int)worker);
    int st = 0;
    pid_t got = waitpid(c, &st, 0);
    printf("  waitpid(%d) = %d, status 0x%x (exited %d, code %d)\n", (int)c,
           (int)got, st, WIFEXITED(st), WEXITSTATUS(st));
    drain_sigchld(set);
}

static void scenario_c(const sigset_t *set) {
    printf("\nC. the leader pthread_exits first; the worker later calls "
           "exit_group(7)\n");
    pid_t worker = 0;
    pid_t c = spawn(2, 7, 0, &worker);
    printf("  parent: leader %d, worker %d\n", (int)c, (int)worker);
    int st = 0;
    pid_t got;
    int last = -1;
    for (;;) {
        got = waitpid(c, &st, WNOHANG);
        if (got != 0) break;
        const char *s = state_of(c);
        int key = s[0];
        if (key != last) {
            printf("  t=%.0f ms: leader not reapable; /proc/%d/stat says %s\n",
                   now_ms() - t0, (int)c, s);
            last = key;
        }
        usleep(20 * 1000);
    }
    printf("  waitpid(%d, WNOHANG) = %d, status 0x%x (exited %d, code %d) at "
           "t=%.0f ms\n",
           (int)c, (int)got, st, WIFEXITED(st), WEXITSTATUS(st),
           now_ms() - t0);
    drain_sigchld(set);
}

static void scenario_c2(const sigset_t *set) {
    printf("\nC2. the leader pthread_exits first; the worker later leaves on "
           "plain exit(5)\n");
    pid_t worker = 0;
    pid_t c = spawn(2, 5, 1, &worker);
    printf("  parent: leader %d, worker %d\n", (int)c, (int)worker);
    int st = 0;
    pid_t got;
    int last = -1;
    for (;;) {
        got = waitpid(c, &st, WNOHANG);
        if (got != 0) break;
        const char *s = state_of(c);
        int key = s[0];
        if (key != last) {
            printf("  t=%.0f ms: leader not reapable; /proc/%d/stat says %s\n",
                   now_ms() - t0, (int)c, s);
            last = key;
        }
        usleep(20 * 1000);
    }
    printf("  waitpid(%d, WNOHANG) = %d, status 0x%x (exited %d, code %d) at "
           "t=%.0f ms\n",
           (int)c, (int)got, st, WIFEXITED(st), WEXITSTATUS(st),
           now_ms() - t0);
    drain_sigchld(set);
}

/* D: the signal the group's death carries is the **leader's** byte. A
 * `clone(SIGUSR1)` child has no SIGCHLD anywhere in its word, and the thread
 * that ends it is a `CLONE_THREAD` task, whose own byte Linux never uses. */
static char d_thread_stack[64 * 1024] __attribute__((aligned(16)));
static char d_leader_stack[64 * 1024] __attribute__((aligned(16)));

static int d_leader(void *arg);

static int d_thread(void *arg) {
    (void)arg;
    struct timespec ts = {0, 150 * 1000 * 1000};
    syscall(SYS_nanosleep, &ts, NULL);
    printf("    raw thread %ld: exit_group(7) at t=%.0f ms\n", tid(),
           now_ms() - t0);
    syscall(SYS_exit_group, 7);
    return 0;
}

static int d_leader(void *arg) {
    (void)arg;
    long t = clone(d_thread, d_thread_stack + sizeof d_thread_stack,
                   CLONE_THREAD | CLONE_VM | CLONE_SIGHAND | CLONE_FS |
                       CLONE_FILES | CLONE_SYSVSEM,
                   NULL);
    printf("    clone(SIGUSR1) leader %ld: raw thread %ld at t=%.0f ms\n", tid(),
           t, now_ms() - t0);
    for (;;) syscall(SYS_pause);
    return 0;
}

static void scenario_d(const sigset_t *set) {
    printf("\nD. a clone(SIGUSR1) leader: which byte does the group's death "
           "carry?\n");
    pid_t c = clone(d_leader, d_leader_stack + sizeof d_leader_stack, SIGUSR1,
                    NULL);
    if (c < 0) {
        printf("  clone -> %s\n", strerror(errno));
        return;
    }
    printf("  parent: clone(SIGUSR1) child %d (its word holds no SIGCHLD)\n",
           (int)c);
    int st = 0;
    /* A child cloned with a byte other than SIGCHLD is a "clone" child: a
     * plain wait skips it, and `__WCLONE` is the door that sees it
     * (`.workbuddy/probe_wclone.c`'s rule, re-measured here). */
    pid_t got = waitpid(c, &st, __WCLONE);
    printf("  waitpid(%d, __WCLONE) = %d, status 0x%x (exited %d, code %d) at "
           "t=%.0f ms\n",
           (int)c, (int)got, st, WIFEXITED(st), WEXITSTATUS(st),
           now_ms() - t0);
    sigset_t pend;
    sigpending(&pend);
    printf("  pending now: SIGCHLD %s, SIGUSR1 %s\n",
           sigismember(&pend, SIGCHLD) ? "PENDING" : "absent",
           sigismember(&pend, SIGUSR1) ? "PENDING" : "absent");
    drain_sigchld(set);
}

/* E: a *thread's* child when the whole group ends. The child was forked by a
 * worker, so its `getppid` names the group leader (item 65's rule); when the
 * group dies with no live task left, Linux hands it to init. */
static int e_pipe = -1;
static volatile pid_t e_child;

static void *e_worker(void *arg) {
    (void)arg;
    pid_t c = fork();
    if (c == 0) {
        pid_t last = 0;
        for (int i = 0; i < 60; i++) {
            pid_t p = getppid();
            if (p != last) {
                printf("    grandchild %d: ppid %d -> %d at t=%.0f ms\n",
                       (int)getpid(), (int)last, (int)p, now_ms() - t0);
                last = p;
            }
            usleep(10 * 1000);
        }
        _exit(0);
    }
    e_child = c;
    if (write(e_pipe, &c, sizeof c) != (ssize_t)sizeof c) _exit(97);
    usleep(100 * 1000);
    printf("    worker %ld: exit_group(7) at t=%.0f ms\n", tid(),
           now_ms() - t0);
    syscall(SYS_exit_group, 7);
    return NULL;
}

static void scenario_e(const sigset_t *set) {
    printf("\nE. a thread's child when its whole group exit_groups\n");
    int p[2];
    if (pipe(p) != 0) return;
    pid_t c = fork();
    if (c == 0) {
        close(p[0]);
        e_pipe = p[1];
        pthread_t th;
        if (pthread_create(&th, NULL, e_worker, NULL) != 0) _exit(99);
        for (;;) pause();
    }
    close(p[1]);
    pid_t grandchild = 0;
    if (read(p[0], &grandchild, sizeof grandchild) != (ssize_t)sizeof grandchild)
        grandchild = 0;
    close(p[0]);
    printf("  parent: leader %d, thread's child %d\n", (int)c, (int)grandchild);
    int st = 0;
    pid_t got = waitpid(c, &st, 0);
    printf("  waitpid(%d) = %d, status 0x%x (exited %d, code %d) at t=%.0f ms\n",
           (int)c, (int)got, st, WIFEXITED(st), WEXITSTATUS(st),
           now_ms() - t0);
    printf("  parent: grandchild %d should now name init; letting it report\n",
           (int)grandchild);
    drain_sigchld(set);
}

int main(void) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    t0 = now_ms();
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGCHLD);
    sigaddset(&set, SIGUSR1);
    sigprocmask(SIG_BLOCK, &set, NULL);
    printf("Linux exit_group-from-a-thread probe; parent %d, leader tid %ld\n",
           (int)getpid(), tid());

    scenario_a(&set);
    scenario_b(&set);
    scenario_c(&set);
    scenario_c2(&set);
    scenario_d(&set);
    scenario_e(&set);
    return 0;
}
