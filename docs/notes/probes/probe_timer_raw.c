/* The POSIX timer family at the raw-syscall level: glibc emulates SIGEV_THREAD
 * in userspace, so its wrapper answers a different question than the test asks.
 * Build: cc -O0 -o .workbuddy/probe_timer_raw .workbuddy/probe_timer_raw.c
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <errno.h>
#include <string.h>
#include <signal.h>
#include <time.h>
#include <unistd.h>
#include <sys/syscall.h>

#define T_NONE  1   /* linux/signal.h */
#define T_SIG   0
#define T_THREAD 2
#define T_THREAD_ID 4

static void says(const char *what, long r) {
    if (r == -1) printf("%-58s -> -1 errno=%d\n", what, errno);
    else         printf("%-58s -> %ld\n", what, r);
}

static long raw_create(int clock, struct sigevent *ev, int *id) {
    return syscall(SYS_timer_create, clock, ev, id);
}
static long raw_settime(int id, int flags, struct itimerspec *s) {
    return syscall(SYS_timer_settime, id, flags, s, NULL);
}
static long raw_gettime(int id, struct itimerspec *s) {
    return syscall(SYS_timer_gettime, id, s);
}
static long raw_delete(int id) { return syscall(SYS_timer_delete, id); }

static int alarm_pending(void) {
    sigset_t s;
    sigpending(&s);
    return sigismember(&s, SIGALRM);
}

int main(void) {
    sigset_t block, old;
    sigemptyset(&block);
    sigaddset(&block, SIGALRM);
    sigprocmask(SIG_BLOCK, &block, &old);

    struct itimerspec spec = {{0, 0}, {0, 30000000}};

    printf("== clocks, at the raw level ==\n");
    struct sigevent ev = {0};
    ev.sigev_notify = T_NONE;             /* the uapi's SIGEV_NONE */
    int id;
    errno = 0; says("clock 2 PROCESS_CPUTIME_ID", raw_create(2, &ev, &id));
    errno = 0; says("clock 3 THREAD_CPUTIME_ID", raw_create(3, &ev, &id));
    errno = 0; says("clock 4 MONOTONIC_RAW", raw_create(4, &ev, &id));
    errno = 0; says("clock 99", raw_create(99, &ev, &id));

    printf("\n== sigevent shapes, raw ==\n");
    struct sigevent t2 = {0}; t2.sigev_notify = T_THREAD;
    errno = 0; says("notify=2 (SIGEV_THREAD)", raw_create(1, &t2, &id));
    struct sigevent s0 = {0}; s0.sigev_notify = T_SIG; s0.sigev_signo = 0;
    errno = 0; says("SIGEV_SIGNAL with signo=0", raw_create(1, &s0, &id));
    struct sigevent s40 = {0}; s40.sigev_notify = T_SIG; s40.sigev_signo = 40;
    errno = 0; says("SIGEV_SIGNAL with signo=40", raw_create(1, &s40, &id));
    struct sigevent s32 = {0}; s32.sigev_notify = T_SIG; s32.sigev_signo = 32;
    errno = 0; says("SIGEV_SIGNAL with signo=32", raw_create(1, &s32, &id));
    struct sigevent s64 = {0}; s64.sigev_notify = T_SIG; s64.sigev_signo = 64;
    errno = 0; says("SIGEV_SIGNAL with signo=64", raw_create(1, &s64, &id));
    struct sigevent s65 = {0}; s65.sigev_notify = T_SIG; s65.sigev_signo = 65;
    errno = 0; says("SIGEV_SIGNAL with signo=65", raw_create(1, &s65, &id));
    struct sigevent nt = {0}; nt.sigev_notify = T_THREAD_ID; nt.sigev_signo = 32;
    nt._sigev_un._tid = 0;
    errno = 0; says("SIGEV_THREAD_ID with tid=0", raw_create(1, &nt, &id));

    printf("\n== the uapi's SIGEV_NONE (1) is silent, SIGEV_SIGNAL (0) is not ==\n");
    int none_id;
    errno = 0; says("raw_create(notify=1)", raw_create(1, &ev, &none_id));
    if (errno == 0) {
        errno = 0; says("  settime(30 ms)", raw_settime(none_id, 0, &spec));
        usleep(80000);
        printf("  SIGALRM pending: %d (want 0)\n", alarm_pending());
        struct itimerspec now;
        errno = 0; says("  gettime", raw_gettime(none_id, &now));
        printf("  remaining=%ld.%09ld\n", (long)now.it_value.tv_sec, (long)now.it_value.tv_nsec);
        errno = 0; says("  getoverrun", syscall(SYS_timer_getoverrun, none_id));
        errno = 0; says("  delete", raw_delete(none_id));
    }
    int sig_id;
    struct sigevent sev = {0}; sev.sigev_notify = T_SIG; sev.sigev_signo = SIGALRM;
    errno = 0; says("raw_create(notify=0, signo=SIGALRM)", raw_create(1, &sev, &sig_id));
    if (errno == 0) {
        errno = 0; says("  settime(30 ms)", raw_settime(sig_id, 0, &spec));
        usleep(80000);
        printf("  SIGALRM pending: %d (want 1)\n", alarm_pending());
        errno = 0; says("  delete", raw_delete(sig_id));
    }

    printf("\n== a NULL sigevent, raw ==\n");
    int null_id;
    errno = 0; says("raw_create(1, NULL)", raw_create(1, NULL, &null_id));
    errno = 0; says("  settime(30 ms)", raw_settime(null_id, 0, &spec));
    usleep(80000);
    printf("  SIGALRM pending: %d (want 1)\n", alarm_pending());
    siginfo_t si; memset(&si, 0, sizeof si);
    struct timespec zero = {0, 0};
    errno = 0; says("  rt_sigtimedwait(SIGALRM, 0)", syscall(SYS_rt_sigtimedwait, &block, &si, &zero, 8));
    printf("  si_code=%d (want %d)  si_value(as u64)=%llu\n",
           si.si_code, SI_TIMER, (unsigned long long)*(unsigned long long *)((char *)&si + 24));
    errno = 0; says("  delete", raw_delete(null_id));

    printf("\n== TIMER_ABSTIME at the raw level ==\n");
    int abs_id;
    struct sigevent aev = {0}; aev.sigev_notify = T_NONE;
    raw_create(1, &aev, &abs_id);
    struct itimerspec aspec;
    clock_gettime(CLOCK_MONOTONIC, &aspec.it_value);
    aspec.it_value.tv_nsec += 5000000;
    if (aspec.it_value.tv_nsec >= 1000000000) { aspec.it_value.tv_sec++; aspec.it_value.tv_nsec -= 1000000000; }
    aspec.it_interval.tv_sec = 0; aspec.it_interval.tv_nsec = 0;
    errno = 0; says("settime(flags=1 TIMER_ABSTIME)", raw_settime(abs_id, 1, &aspec));
    errno = 0; says("delete", raw_delete(abs_id));

    sigprocmask(SIG_SETMASK, &old, NULL);
    return 0;
}
