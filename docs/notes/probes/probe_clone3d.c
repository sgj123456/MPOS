// probe_clone3d - clone3's contract, with a raw-syscall trampoline. A clone
// child resumes at the instruction after `syscall` with the new stack already
// in %rsp, so it cannot use the caller's C frame; the trampoline gives it a
// fresh one on the child stack before calling the C body. (This is what libc's
// `__clone` does, and why the previous two probes' children never ran.)
//
//   cc -O0 -g -o probe_clone3d probe_clone3d.c

#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

struct clone_args {
    uint64_t flags, pidfd, child_tid, parent_tid, exit_signal;
    uint64_t stack, stack_size, tls, set_tid, set_tid_size, cgroup;
};
#define VER0 64
#define VER1 80
#define VER2 88
#define CLONE_PIDFD 0x00001000ULL
#define CLONE_VM 0x00000100ULL
#define CLONE_FS 0x00000200ULL
#define CLONE_FILES 0x00000400ULL
#define CLONE_SIGHAND 0x00000800ULL
#define CLONE_VFORK 0x00004000ULL
#define CLONE_THREAD 0x00010000ULL
#define CLONE_SYSVSEM 0x00040000ULL
#define CLONE_SETTLS 0x00080000ULL
#define CLONE_PARENT_SETTID 0x00100000ULL
#define CLONE_CHILD_CLEARTID 0x00200000ULL
#define CLONE_CHILD_SETTID 0x00400000ULL
#define CLONE_UNTRACED 0x01000000ULL
#define CLONE_NEWUSER 0x10000000ULL
#define CLONE_NEWPID 0x20000000ULL
#define CLONE_NEWNET 0x40000000ULL
#define CLONE_CLEAR_SIGHAND 0x100000000ULL
#define CLONE_INTO_CGROUP 0x200000000ULL
#define WALL 0x40000000

static int up[2];

// Runs on the child's own stack (the trampoline made sure of the frame).
static void clone3_child(void) {
    if (up[1] >= 0) { char c = 'C'; write(up[1], &c, 1); }
    syscall(60, 0);
    __builtin_unreachable();
}

// A raw clone3: rdi=args, rsi=size, rax=435. On the child's return %rsp is the
// new stack, so `call` builds the C body's frame there; the parent path keeps
// the caller's stack and returns normally. `syscall` clobbers only rcx/r11.
__attribute__((naked, noinline)) static pid_t clone3_tramp(void *args, size_t size) {
    (void)args; (void)size;
    __asm__ __volatile__(
        "movl $435, %eax\n"
        "syscall\n"
        "testq %rax, %rax\n"
        "jne 1f\n"
        "xorl %ebp, %ebp\n"
        "call clone3_child\n"
        "1:\n"
        "ret\n");
}

static char *mkstack(size_t *size) {
    *size = 1 << 20;
    char *p = mmap(NULL, *size, PROT_READ | PROT_WRITE,
                   MAP_PRIVATE | MAP_ANONYMOUS | MAP_STACK, -1, 0);
    return p; /* clone3: base, and the kernel adds stack_size */
}
static void collect(pid_t kid) { if (kid > 0) waitpid(kid, NULL, WALL); }

// Run one case and return the clone3 answer; the child already wrote its byte.
static pid_t run(struct clone_args *a, size_t size) { return clone3_tramp(a, size); }

int main(void) {
    if (pipe(up)) { perror("pipe"); return 1; }
    size_t ss; char *stack = mkstack(&ss);
    printf("sizeof=%zu VER0=%d VER1=%d VER2=%d\n", sizeof(struct clone_args), VER0, VER1, VER2);

    // ---- the child runs --------------------------------------------------
    {
        struct clone_args a; memset(&a, 0, sizeof(a));
        a.exit_signal = SIGCHLD; a.stack = (uint64_t)stack; a.stack_size = ss;
        errno = 0;
        pid_t kid = run(&a, sizeof(a));
        char c = 0; ssize_t n = kid > 0 ? read(up[0], &c, 1) : 0;
        printf("%-46s = %6d errno=%d child=%c\n", "plain clone3", kid, errno, n == 1 ? c : '?');
        collect(kid);
    }

    // ---- the size argument ----------------------------------------------
    {
        size_t sizes[] = {0, 8, 56, 63, 64, 65, 80, 88, 89};
        for (unsigned i = 0; i < sizeof(sizes)/sizeof(sizes[0]); i++) {
            struct clone_args a; memset(&a, 0, sizeof(a));
            a.exit_signal = SIGCHLD; a.stack = (uint64_t)stack; a.stack_size = ss;
            errno = 0;
            pid_t kid = run(&a, sizes[i]);
            printf("size=%-4zu%30s = %6d errno=%d (%s)\n", sizes[i], "", kid, errno, strerror(errno));
            collect(kid);
        }
        unsigned char big[128]; memset(big, 0, sizeof(big));
        struct clone_args a; memset(&a, 0, sizeof(a));
        a.exit_signal = SIGCHLD; a.stack = (uint64_t)stack; a.stack_size = ss;
        memcpy(big, &a, sizeof(a));
        errno = 0; pid_t kid = run((struct clone_args *)big, sizeof(big));
        printf("%-46s = %6d errno=%d (%s)\n", "size=128 tail zero", kid, errno, strerror(errno));
        collect(kid);
        big[100] = 1;
        errno = 0; kid = run((struct clone_args *)big, sizeof(big));
        printf("%-46s = %6d errno=%d (%s)\n", "size=128 byte 100 nonzero", kid, errno, strerror(errno));
        collect(kid);
    }

    // ---- flags, one bit at a time ---------------------------------------
    {
        struct { uint64_t bit; const char *n; } bits[] = {
            {0x1ULL, "bit 0x1"}, {0x2ULL, "bit 0x2"},
            {CLONE_VM, "CLONE_VM"}, {CLONE_FS, "CLONE_FS"},
            {CLONE_SIGHAND, "CLONE_SIGHAND"}, {CLONE_PIDFD, "CLONE_PIDFD(0x1000)"},
            {0x2000ULL, "bit 0x2000"},
            {CLONE_THREAD, "CLONE_THREAD"}, {CLONE_SYSVSEM, "CLONE_SYSVSEM"},
            {CLONE_SETTLS, "CLONE_SETTLS"}, {CLONE_PARENT_SETTID, "CLONE_PARENT_SETTID"},
            {CLONE_CHILD_CLEARTID, "CLONE_CHILD_CLEARTID"},
            {CLONE_CHILD_SETTID, "CLONE_CHILD_SETTID"},
            {CLONE_UNTRACED, "CLONE_UNTRACED"}, {CLONE_NEWUSER, "CLONE_NEWUSER"},
            {CLONE_NEWPID, "CLONE_NEWPID"}, {CLONE_NEWNET, "CLONE_NEWNET"},
            {0x8000000000000000ULL, "high bit"},
            {CLONE_CLEAR_SIGHAND, "CLONE_CLEAR_SIGHAND"},
            {CLONE_INTO_CGROUP, "CLONE_INTO_CGROUP"},
        };
        for (unsigned i = 0; i < sizeof(bits)/sizeof(bits[0]); i++) {
            struct clone_args a; memset(&a, 0, sizeof(a));
            a.exit_signal = SIGCHLD; a.stack = (uint64_t)stack; a.stack_size = ss;
            a.flags = bits[i].bit;
            errno = 0; pid_t kid = run(&a, sizeof(a));
            printf("flags %-30s = %6d errno=%d (%s)\n", bits[i].n, kid, errno, strerror(errno));
            collect(kid);
        }
    }

    // ---- CLONE_PIDFD -----------------------------------------------------
    {
        struct clone_args a; memset(&a, 0, sizeof(a));
        a.exit_signal = SIGCHLD; a.stack = (uint64_t)stack; a.stack_size = ss;
        a.flags = CLONE_PIDFD; a.pidfd = 0;
        errno = 0; pid_t kid = run(&a, sizeof(a));
        printf("%-46s = %6d errno=%d (%s)\n", "CLONE_PIDFD pidfd=NULL", kid, errno, strerror(errno));
        collect(kid);
    }
    {
        struct clone_args a; memset(&a, 0, sizeof(a));
        uint64_t pidfd = 0;
        a.exit_signal = SIGCHLD; a.stack = (uint64_t)stack; a.stack_size = ss;
        a.flags = CLONE_PIDFD | CLONE_PARENT_SETTID;
        a.pidfd = (uint64_t)&pidfd; a.parent_tid = (uint64_t)&pidfd;
        errno = 0; pid_t kid = run(&a, sizeof(a));
        printf("%-46s = %6d errno=%d (%s)\n", "CLONE_PIDFD|CLONE_PARENT_SETTID", kid, errno, strerror(errno));
        collect(kid);
    }
    {
        struct clone_args a; memset(&a, 0, sizeof(a));
        uint64_t pidfd = 0;
        a.exit_signal = SIGCHLD; a.stack = (uint64_t)stack; a.stack_size = ss;
        a.flags = CLONE_PIDFD; a.pidfd = (uint64_t)&pidfd;
        errno = 0; pid_t kid = run(&a, sizeof(a));
        printf("%-46s = %6d errno=%d pidfd=%llu\n", "CLONE_PIDFD clean", kid, errno,
               (unsigned long long)pidfd);
        if (kid > 0) {
            errno = 0; long r = syscall(424, (int)pidfd, 0, 0, 0);
            printf("   send_signal(pidfd,0) live   = %ld errno=%d (%s)\n", r, errno, strerror(errno));
            char c; read(up[0], &c, 1);
        }
        collect(kid);
        if (kid > 0) {
            errno = 0; long r = syscall(424, (int)pidfd, 0, 0, 0);
            printf("   send_signal(pidfd,0) reaped = %ld errno=%d (%s)\n", r, errno, strerror(errno));
            close((int)pidfd);
        }
    }
    {
        struct clone_args a; memset(&a, 0, sizeof(a));
        uint64_t pidfd = 0;
        a.exit_signal = SIGCHLD; a.stack = (uint64_t)stack; a.stack_size = ss;
        a.flags = CLONE_PIDFD; a.pidfd = (uint64_t)&pidfd;
        errno = 0; pid_t kid = run(&a, VER0);
        printf("%-46s = %6d errno=%d pidfd=%llu\n", "CLONE_PIDFD size=64", kid, errno,
               (unsigned long long)pidfd);
        collect(kid);
    }

    // ---- bad pointers ----------------------------------------------------
    errno = 0; long r = clone3_tramp((void *)0x1, sizeof(struct clone_args));
    printf("%-46s = %6ld errno=%d (%s)\n", "args=0x1", r, errno, strerror(errno));
    errno = 0; r = clone3_tramp(NULL, sizeof(struct clone_args));
    printf("%-46s = %6ld errno=%d (%s)\n", "args=NULL", r, errno, strerror(errno));

    // ---- exit_signal -----------------------------------------------------
    {
        int signals[] = {0, 1, 9, 17, 31, 32, 33, 64, 65, 128, 255};
        for (unsigned i = 0; i < sizeof(signals)/sizeof(signals[0]); i++) {
            struct clone_args a; memset(&a, 0, sizeof(a));
            a.stack = (uint64_t)stack; a.stack_size = ss; a.exit_signal = (uint64_t)signals[i];
            errno = 0; pid_t kid = run(&a, sizeof(a));
            printf("exit_signal=%-4d%28s = %6d errno=%d (%s)\n", signals[i], "", kid, errno, strerror(errno));
            if (kid > 0) kill(kid, SIGKILL);
            collect(kid);
        }
    }

    // ---- the stack pair --------------------------------------------------
    {
        struct { uint64_t s; uint64_t sz; const char *n; } rows[] = {
            {(uint64_t)stack, ss, "stack=set size=set"}, {(uint64_t)stack, 0, "stack=set size=0"},
            {0, ss, "stack=0 size=set"}, {0, 0, "stack=0 size=0"},
        };
        for (unsigned vm = 0; vm < 2; vm++)
            for (unsigned i = 0; i < 4; i++) {
                struct clone_args a; memset(&a, 0, sizeof(a));
                a.flags = vm ? CLONE_VM : 0;
                a.exit_signal = SIGCHLD; a.stack = rows[i].s; a.stack_size = rows[i].sz;
                errno = 0; pid_t kid = run(&a, sizeof(a));
                printf("%-6s %-18s = %6d errno=%d (%s)\n", vm ? "VM" : "noVM", rows[i].n,
                       kid, errno, strerror(errno));
                collect(kid);
            }
    }

    // ---- the tid writes --------------------------------------------------
    {
        struct clone_args a; memset(&a, 0, sizeof(a)); int ctid = -1;
        a.flags = CLONE_CHILD_SETTID | CLONE_VM; a.exit_signal = SIGCHLD;
        a.stack = (uint64_t)stack; a.stack_size = ss; a.child_tid = (uint64_t)&ctid;
        errno = 0; pid_t kid = run(&a, sizeof(a));
        struct timespec ts = {0, 50000000}; nanosleep(&ts, NULL);
        printf("%-46s = %6d errno=%d ctid=%d\n", "CHILD_SETTID real ptr", kid, errno, ctid);
        collect(kid);
    }
    {
        struct clone_args a; memset(&a, 0, sizeof(a)); int ptid = -1;
        a.flags = CLONE_PARENT_SETTID; a.exit_signal = SIGCHLD;
        a.stack = (uint64_t)stack; a.stack_size = ss; a.parent_tid = (uint64_t)&ptid;
        errno = 0; pid_t kid = run(&a, sizeof(a));
        printf("%-46s = %6d errno=%d ptid=%d\n", "PARENT_SETTID real ptr", kid, errno, ptid);
        collect(kid);
    }
    {
        struct clone_args a; memset(&a, 0, sizeof(a));
        a.flags = CLONE_CHILD_CLEARTID; a.exit_signal = SIGCHLD;
        a.stack = (uint64_t)stack; a.stack_size = ss; a.child_tid = 0;
        errno = 0; pid_t kid = run(&a, sizeof(a));
        printf("%-46s = %6d errno=%d (%s)\n", "CHILD_CLEARTID child_tid=0", kid, errno, strerror(errno));
        collect(kid);
    }
    {
        struct clone_args a; memset(&a, 0, sizeof(a));
        a.flags = CLONE_CHILD_SETTID; a.exit_signal = SIGCHLD;
        a.stack = (uint64_t)stack; a.stack_size = ss; a.child_tid = 0;
        errno = 0; pid_t kid = run(&a, sizeof(a));
        printf("%-46s = %6d errno=%d (%s)\n", "CHILD_SETTID child_tid=0", kid, errno, strerror(errno));
        collect(kid);
    }

    // ---- set_tid / cgroup ------------------------------------------------
    {
        struct { uint64_t p; uint64_t n; const char *d; } rows[] = {
            {0, 0, "set_tid=0 size=0"}, {1, 0, "set_tid=1 size=0"},
            {0, 1, "set_tid=0 size=1"}, {1, 1, "set_tid=1 size=1"}, {1, 100, "set_tid=1 size=100"},
        };
        for (unsigned i = 0; i < 5; i++) {
            struct clone_args a; memset(&a, 0, sizeof(a));
            a.exit_signal = SIGCHLD; a.stack = (uint64_t)stack; a.stack_size = ss;
            a.set_tid = rows[i].p; a.set_tid_size = rows[i].n;
            errno = 0; pid_t kid = run(&a, sizeof(a));
            printf("%-46s = %6d errno=%d (%s)\n", rows[i].d, kid, errno, strerror(errno));
            collect(kid);
        }
    }
    {
        struct { uint64_t f; uint64_t c; const char *d; } rows[] = {
            {0, 1, "cgroup=1 without CLONE_INTO_CGROUP"},
            {CLONE_INTO_CGROUP, 0, "INTO_CGROUP cgroup=0"},
            {CLONE_INTO_CGROUP, 1, "INTO_CGROUP cgroup=1"},
        };
        for (unsigned i = 0; i < 3; i++) {
            struct clone_args a; memset(&a, 0, sizeof(a));
            a.exit_signal = SIGCHLD; a.stack = (uint64_t)stack; a.stack_size = ss;
            a.flags = rows[i].f; a.cgroup = rows[i].c;
            errno = 0; pid_t kid = run(&a, sizeof(a));
            printf("%-46s = %6d errno=%d (%s)\n", rows[i].d, kid, errno, strerror(errno));
            collect(kid);
        }
    }

    // ---- threads ---------------------------------------------------------
    {
        struct { uint64_t f; const char *n; } rows[] = {
            {CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD, "VM|FS|FILES|SIGHAND|THREAD"},
            {CLONE_VM | CLONE_THREAD, "VM|THREAD"},
            {CLONE_VM | CLONE_SIGHAND, "VM|SIGHAND"},
        };
        for (unsigned i = 0; i < 3; i++) {
            struct clone_args a; memset(&a, 0, sizeof(a));
            a.flags = rows[i].f; a.exit_signal = 0;
            a.stack = (uint64_t)stack; a.stack_size = ss;
            errno = 0; pid_t kid = run(&a, sizeof(a));
            printf("%-46s = %6d errno=%d (%s)\n", rows[i].n, kid, errno, strerror(errno));
        }
        struct timespec ts = {0, 100000000}; nanosleep(&ts, NULL);
    }

    munmap(stack, ss);
    return 0;
}