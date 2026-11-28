/* What does Linux put in the record a child's death carries?
 *
 * `docs/uapi/` §5.2 names three divergences in this kernel's SIGCHLD handling
 * on the path a signalfd reader walks. This probe measures the contract they
 * are measured against - not the man page's summary of it, but the numbers:
 * how many records one death makes, what `si_code`/`si_status` carry, what the
 * union at offset 24 holds through each door (signalfd, a handler's
 * `siginfo_t`, `sigtimedwait`), whether `si_uid` and `si_utime` are the
 * child's, whether the exit is signalled at all when SIGCHLD is unblocked, and
 * which code a child that died of a signal gets - with the core limit at zero.
 *
 * Each scenario runs in its own forked child, because a disposition, a mask or
 * a pending signal must not leak into the next one (the first draft of this
 * probe ran them in one process and measured its own leftovers).
 *
 * Build: cc -O0 -o /tmp/probe_signalfd_chld .workbuddy/probe_signalfd_chld.c
 */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/signalfd.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/* The `__SI_*` class `copy_siginfo_to_user` switches the union on: a positive
 * code of 1..6 selects the `_sigchld` member, everything else the `_kill`/`_rt`
 * one. */
static const char *class_of(int code) {
    if (code >= 1 && code <= 6) return "sigchld";
    if (code == 0) return "SI_USER";
    if (code == 0x80) return "SI_KERNEL";
    return "-";
}

static void print_record(const char *who, const struct signalfd_siginfo *s) {
    printf("    %s: signo=%u code=%d[%s] pid=%u uid=%u status=%d ptr=0x%llx "
           "utime=%llu stime=%llu\n",
           who, s->ssi_signo, (int)s->ssi_code, class_of((int)s->ssi_code),
           s->ssi_pid, s->ssi_uid, (int)s->ssi_status,
           (unsigned long long)s->ssi_ptr, (unsigned long long)s->ssi_utime,
           (unsigned long long)s->ssi_stime);
}

static void mask_chld(int how) {
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGCHLD);
    sigprocmask(how, &s, NULL);
}

static int chld_fd(void) {
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGCHLD);
    return signalfd(-1, &s, SFD_NONBLOCK);
}

/* A child that exits with `code`, takes `sig` when that is non-zero, or - when
 * `spin` - burns about 60 ms of CPU first so its `si_utime` is not zero. */
static pid_t spawn(int code, int sig, int spin) {
    pid_t kid = fork();
    if (kid == 0) {
        if (spin) {
            struct timespec start, now;
            clock_gettime(CLOCK_MONOTONIC, &start);
            volatile unsigned long sink = 0;
            do {
                for (unsigned long i = 0; i < 200000; i++) sink += i;
                clock_gettime(CLOCK_MONOTONIC, &now);
            } while ((now.tv_sec - start.tv_sec) * 1000000000L + now.tv_nsec - start.tv_nsec <
                     60000000L);
        }
        if (sig) {
            sigset_t none;
            sigemptyset(&none);
            sigprocmask(SIG_SETMASK, &none, NULL);
            signal(sig, SIG_DFL);
            raise(sig);
            _exit(99); /* unreachable */
        }
        _exit(code);
    }
    return kid;
}

static void reap(pid_t kid) {
    int st = 0;
    if (waitpid(kid, &st, 0) != kid) {
        printf("    waitpid: errno=%d (%s)\n", errno, strerror(errno));
        return;
    }
    if (WIFEXITED(st)) printf("    waitpid: exited %d\n", WEXITSTATUS(st));
    else if (WIFSIGNALED(st))
        printf("    waitpid: signalled %d (WCOREDUMP=%d)\n", WTERMSIG(st),
               WCOREDUMP(st) ? 1 : 0);
}

/* Read every record the descriptor has, printing each; answer how many. */
static int drain(int fd, int limit) {
    struct signalfd_siginfo s;
    int n = 0;
    for (int i = 0; i < limit; i++) {
        ssize_t got = read(fd, &s, sizeof s);
        if (got != (ssize_t)sizeof s) {
            printf("    read #%d: %zd errno=%d (%s)\n", i + 1, got, errno, strerror(errno));
            break;
        }
        n++;
        print_record("record", &s);
    }
    if (n) printf("    records: %d\n", n);
    return n;
}

/* Run one scenario in a child of its own, so nothing leaks between them. */
static void scenario(const char *title, void (*fn)(void)) {
    printf("%s\n", title);
    fflush(stdout);
    pid_t kid = fork();
    if (kid == 0) {
        fn();
        _exit(0);
    }
    int st = 0;
    waitpid(kid, &st, 0);
    fflush(stdout);
}

/* --- a handler that records what it was handed (printf is not safe there) -- */
static volatile sig_atomic_t seen = 0;
static volatile int h_code = -1, h_status = -1, h_pid = -1, h_uid = -1, h_signo = -1;

static void chld_handler(int sig, siginfo_t *info, void *ctx) {
    (void)ctx;
    h_signo = sig;
    h_code = info->si_code;
    h_status = info->si_status;
    h_pid = info->si_pid;
    h_uid = info->si_uid;
    seen = 1;
}

static void handler_chld(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = chld_handler;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGCHLD, &sa, NULL);
}

/* One bounded syscall, so a pending signal is taken on the way out of it. */
static void take_signals(void) {
    struct timespec ts = {.tv_sec = 0, .tv_nsec = 30 * 1000 * 1000};
    nanosleep(&ts, NULL);
}

/* --- the scenarios -------------------------------------------------------- */

/* 1. blocked + SIG_DFL: the record a plain reader gets, and the two facts that
 *    surround it (wait(2) still collects; the queue is empty afterwards). */
static void s1(void) {
    mask_chld(SIG_BLOCK);
    int fd = chld_fd();
    printf("    draining the signalfd:\n");
    drain(fd, 1); /* nothing yet: the child has not been forked */
    pid_t kid = spawn(7, 0, 0);
    take_signals();
    printf("    after the child's death:\n");
    drain(fd, 4);
    reap(kid);
    printf("    after the reap (the read does not collect):\n");
    drain(fd, 1);
    close(fd);
}

/* 1b. the same child, but burning CPU first: Linux's si_utime is in ticks. The
 * reap comes *before* the drain here, because this child outlives the sleep. */
static void s1b(void) {
    mask_chld(SIG_BLOCK);
    int fd = chld_fd();
    pid_t kid = spawn(7, 0, 1);
    reap(kid);
    take_signals();
    drain(fd, 1);
    close(fd);
}

/* 2. unblocked + SIG_DFL: nothing is queued at all. */
static void s2(void) {
    mask_chld(SIG_UNBLOCK);
    int fd = chld_fd();
    pid_t kid = spawn(7, 0, 0);
    take_signals();
    printf("    before the reap:\n");
    drain(fd, 1);
    reap(kid);
    printf("    after the reap:\n");
    drain(fd, 1);
    close(fd);
}

/* 3. blocked + a handler: the signalfd read consumes the record, so the
 *    handler never runs. */
static void s3(void) {
    handler_chld();
    mask_chld(SIG_BLOCK);
    int fd = chld_fd();
    printf("    the handler is installed and the signal is blocked:\n");
    pid_t kid = spawn(7, 0, 0);
    take_signals();
    drain(fd, 1);
    printf("    handler ran while blocked+unread: %d\n", (int)seen);
    mask_chld(SIG_UNBLOCK);
    take_signals();
    printf("    handler ran after the unblock (the read consumed it): %d\n", (int)seen);
    reap(kid);
    close(fd);
}

/* 4. SIG_IGN: no record, and the child is reaped by the kernel. */
static void s4(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = SIG_IGN;
    sigaction(SIGCHLD, &sa, NULL);
    mask_chld(SIG_UNBLOCK);
    int fd = chld_fd();
    pid_t kid = spawn(7, 0, 0);
    take_signals();
    drain(fd, 1);
    int st = 0;
    pid_t got = waitpid(kid, &st, WNOHANG);
    printf("    waitpid(WNOHANG) on an ignored child: %d errno=%d (%s)\n", (int)got, errno,
           strerror(errno));
    close(fd);
}

/* 4b. SIG_IGN *and* blocked: is the record queued after all? `sig_ignored` is
 *     about delivery, and a blocked signal is never ignored. */
static void s4b(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = SIG_IGN;
    sigaction(SIGCHLD, &sa, NULL);
    mask_chld(SIG_BLOCK);
    int fd = chld_fd();
    pid_t kid = spawn(7, 0, 0);
    take_signals();
    printf("    the descriptor with SIGCHLD ignored and blocked:\n");
    drain(fd, 1);
    int st = 0;
    pid_t got = waitpid(kid, &st, WNOHANG);
    printf("    waitpid(WNOHANG): %d errno=%d (%s)\n", (int)got, errno, strerror(errno));
    close(fd);
}

/* 5. a child killed by SIGKILL, blocked: CLD_KILLED and the signal's number. */
static void s5(void) {
    mask_chld(SIG_BLOCK);
    int fd = chld_fd();
    pid_t kid = spawn(0, SIGKILL, 0);
    take_signals();
    drain(fd, 1);
    reap(kid);
    close(fd);
}

/* 6. a child killed by SIGSEGV with RLIMIT_CORE 0 - is the code CLD_KILLED or
 *    CLD_DUMPED, and is the core bit set in wait(2)'s status word? */
static void s6(void) {
    struct rlimit rl = {.rlim_cur = 0, .rlim_max = 0};
    setrlimit(RLIMIT_CORE, &rl);
    if (chdir("/tmp")) { /* a core file must not land in the repository */ }
    mask_chld(SIG_BLOCK);
    int fd = chld_fd();
    pid_t kid = spawn(0, SIGSEGV, 0);
    /* The reap first: a coredumping death takes longer than the sleep below,
     * and the record is queued at the death however late that is. */
    reap(kid);
    take_signals();
    drain(fd, 1);
    close(fd);
}

/* 7. the same death through a handler (the signalfd read is what consumes the
 *    record, so this one reaches the handler). */
static void s7(void) {
    seen = 0;
    handler_chld();
    mask_chld(SIG_BLOCK);
    pid_t kid = spawn(7, 0, 0);
    take_signals();
    mask_chld(SIG_UNBLOCK);
    take_signals();
    printf("    handler ran: %d, si_signo=%d si_code=%d[%s] si_status=%d si_pid=%d si_uid=%d\n",
           (int)seen, h_signo, h_code, class_of(h_code), h_status, h_pid, h_uid);
    reap(kid);
}

/* 8. the same death through sigtimedwait. */
static void s8(void) {
    mask_chld(SIG_BLOCK);
    pid_t kid = spawn(7, 0, 0);
    take_signals();
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGCHLD);
    siginfo_t info;
    memset(&info, 0, sizeof info);
    struct timespec zero = {0, 0};
    int got = sigtimedwait(&s, &info, &zero);
    printf("    rc=%d si_signo=%d si_code=%d[%s] si_pid=%d si_uid=%d si_status=%d "
           "(the word at 24: 0x%llx)\n",
           got, info.si_signo, info.si_code, class_of(info.si_code), info.si_pid, info.si_uid,
           info.si_status, (unsigned long long)*(unsigned long long *)((char *)&info + 24));
    reap(kid);
}

int main(void) {
    /* Unbuffered: each scenario prints from a forked child that leaves through
     * `_exit`, which would throw a buffered stdout away (measured: the first
     * run of this shape printed the titles and nothing else). */
    setvbuf(stdout, NULL, _IONBF, 0);
    scenario("1. SIGCHLD blocked, SIG_DFL, a child exits 7", s1);
    scenario("1b. the same, with a child that burns CPU first", s1b);
    scenario("2. SIGCHLD unblocked, SIG_DFL, a child exits 7", s2);
    scenario("3. SIGCHLD blocked *and* a handler installed, a child exits 7", s3);
    scenario("4. SIGCHLD = SIG_IGN (unblocked), a child exits 7", s4);
    scenario("4b. SIGCHLD = SIG_IGN *and* blocked, a child exits 7", s4b);
    scenario("5. blocked, a child takes SIGKILL", s5);
    scenario("6. blocked, a child takes SIGSEGV, RLIMIT_CORE = 0", s6);
    scenario("7. the same death through a handler", s7);
    scenario("8. the same death through sigtimedwait", s8);
    return 0;
}
