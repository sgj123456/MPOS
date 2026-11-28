/* What signal state crosses each door that makes a new process image?
 *
 * Measured for: fork (handler, ignore, mask, alt stack), exec (caught reset,
 * ignored kept, mask kept, pending kept?, alt stack disabled), clone3 with and
 * without CLONE_CLEAR_SIGHAND, CLONE_CLEAR_SIGHAND beside CLONE_SIGHAND, and a
 * pthread's sigaction being the process's (Linux shares the table).
 */
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

struct clone_args {
    uint64_t flags, pidfd, child_tid, parent_tid, exit_signal, stack,
        stack_size, tls, set_tid, set_tid_size, cgroup;
};

static void handler(int s) { (void)s; }

static const char *kind(void (*h)(int)) {
    if (h == SIG_DFL) return "DFL";
    if (h == SIG_IGN) return "IGN";
    return "handler";
}

/* The state that a new image is asked about, printed one line. */
static void report(const char *tag) {
    struct sigaction u1, u2;
    sigaction(SIGUSR1, NULL, &u1);
    sigaction(SIGUSR2, NULL, &u2);
    sigset_t blocked, pending;
    sigprocmask(SIG_BLOCK, NULL, &blocked);
    sigpending(&pending);
    stack_t ss;
    sigaltstack(NULL, &ss);
    printf("%-28s SIGUSR1=%-7s SIGUSR2=%-7s blocked(SIGWINCH)=%d "
           "pending(SIGRTMIN)=%d altstack=%s same_addr=%d\n",
           tag, kind(u1.sa_handler), kind(u2.sa_handler),
           sigismember(&blocked, SIGWINCH), sigismember(&pending, SIGRTMIN),
           ss.ss_flags & SS_DISABLE ? "disabled" : "set",
           u1.sa_handler == handler);
    fflush(stdout);
}

/* ---- clone3: the child reports its own disposition -------------------- */
static int up[2];

__attribute__((used, noinline)) static void child_body(void) {
    struct sigaction old;
    sigaction(SIGUSR1, NULL, &old);
    uint32_t tag = old.sa_handler == handler ? 2u
                 : old.sa_handler == SIG_IGN  ? 3u
                 : old.sa_handler == SIG_DFL  ? 1u
                                              : 4u;
    ssize_t n = write(up[1], &tag, sizeof tag);
    (void)n;
    syscall(SYS_exit, 0);
    __builtin_unreachable();
}

__attribute__((naked, noinline)) static long tramp(struct clone_args *a,
                                                   size_t s) {
    (void)a;
    (void)s;
    __asm__ __volatile__(
        "movl $435, %eax\n syscall\n testq %rax, %rax\n jne 1f\n"
        "xorl %ebp, %ebp\n call child_body\n 1:\n ret\n");
}

static void clone3_row(const char *tag, struct clone_args *a, size_t sz) {
    errno = 0;
    long kid = tramp(a, sz);
    uint32_t tagv = 0;
    ssize_t got = -1;
    if (kid > 0) {
        struct pollfd pf = { up[0], POLLIN, 0 };
        if (poll(&pf, 1, 1000) > 0) got = read(up[0], &tagv, sizeof tagv);
    }
    printf("%-44s -> %6ld errno=%d (%s) child_sigusr1=%s\n", tag, kid, errno,
           strerror(errno),
           got == 4 ? (tagv == 1 ? "DFL" : tagv == 2 ? "handler"
                        : tagv == 3 ? "IGN" : "other")
                     : ".");
    fflush(stdout);
    if (kid > 0) waitpid(kid, NULL, 0);
}

/* ---- a thread installs a disposition; the process is asked ------------ */
static void *thread_body(void *arg) {
    (void)arg;
    signal(SIGUSR1, SIG_IGN);
    return NULL;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);

    /* The post-exec image reports and leaves; the pre-exec child execs it. */
    if (argc > 1 && strcmp(argv[1], "after-exec") == 0) {
        report("after exec");
        return 0;
    }

    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = handler;
    sigaction(SIGUSR1, &sa, NULL);
    signal(SIGUSR2, SIG_IGN);
    sigset_t block;
    sigemptyset(&block);
    sigaddset(&block, SIGWINCH);
    sigaddset(&block, SIGRTMIN);
    sigprocmask(SIG_BLOCK, &block, NULL);
    /* An alternate stack set before the fork: Linux's child reads it back. */
    size_t alt_size = 1 << 16;
    char *alt = mmap(NULL, alt_size, PROT_READ | PROT_WRITE,
                     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    stack_t altss = { .ss_sp = alt, .ss_size = alt_size, .ss_flags = 0 };
    sigaltstack(&altss, NULL);
    printf("parent installed: SIGUSR1=handler SIGUSR2=IGN SIGWINCH and SIGRTMIN blocked\n");

    /* ---- fork ---------------------------------------------------------- */
    {
        pid_t kid = fork();
        if (kid == 0) {
            report("fork child");
            _exit(0);
        }
        waitpid(kid, NULL, 0);
    }

    /* ---- fork + exec --------------------------------------------------- */
    {
        pid_t kid = fork();
        if (kid == 0) {
            /* An alt stack the old image had; exec has to drop it. */
            size_t ss_size = 1 << 16;
            char *stk = mmap(NULL, ss_size, PROT_READ | PROT_WRITE,
                             MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            stack_t ss = { .ss_sp = stk, .ss_size = ss_size, .ss_flags = 0 };
            sigaltstack(&ss, NULL);
            /* A pending, blocked signal on the old side of the exec. */
            kill(getpid(), SIGRTMIN);
            /* The handler is not inherited across exec; the alt stack is
             * set on the *pre-exec* image so the helper can say it is gone. */
            char *args[] = { argv[0], "after-exec", NULL };
            execv("/proc/self/exe", args);
            perror("execv");
            _exit(111);
        }
        waitpid(kid, NULL, 0);
    }

    /* ---- clone3: with and without the flag ----------------------------- */
    {
        pipe(up);
        size_t ss_size = 1 << 20;
        char *base = mmap(NULL, ss_size, PROT_READ | PROT_WRITE,
                          MAP_PRIVATE | MAP_ANONYMOUS | MAP_STACK, -1, 0);
        struct clone_args a;
        memset(&a, 0, sizeof a);
        a.exit_signal = SIGCHLD;
        a.stack = (uint64_t)base;
        a.stack_size = ss_size;
        clone3_row("clone3 flags=0", &a, sizeof a);
        a.flags = 0x100000000ULL; /* CLONE_CLEAR_SIGHAND */
        clone3_row("clone3 CLONE_CLEAR_SIGHAND", &a, sizeof a);
        a.flags = 0x100000000ULL | 0x800ULL; /* + CLONE_SIGHAND */
        clone3_row("clone3 CLEAR_SIGHAND|SIGHAND", &a, sizeof a);
        a.flags = 0x100000000ULL | 0x800ULL | 0x100ULL | 0x10000ULL;
        clone3_row("clone3 CLEAR|SIGHAND|VM|THREAD", &a, sizeof a);
        munmap(base, ss_size);
    }

    /* ---- thread sharing ------------------------------------------------ */
    {
        signal(SIGUSR1, SIG_DFL);
        pthread_t th;
        pthread_create(&th, NULL, thread_body, NULL);
        pthread_join(th, NULL);
        struct sigaction old;
        sigaction(SIGUSR1, NULL, &old);
        printf("%-44s SIGUSR1=%s (Linux shares the table)\n",
               "after a thread's sigaction", kind(old.sa_handler));
        signal(SIGUSR1, SIG_DFL);
    }
    return 0;
}
