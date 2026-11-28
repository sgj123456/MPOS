/* What the x86_64 signal frame's `_fpstate` *is*, and what rt_sigreturn insists
 * on.
 *
 * Two questions, each answered by a run of this one program:
 *
 *  1. Is the frame's `_fpstate` byte-for-byte an `fxsave` image of the
 *     interrupted state? Measured against an `fxsave` taken immediately before
 *     the trapped `tgkill`.
 *  2. Does `rt_sigreturn` read the legacy area even when `_fpx_sw_bytes` says
 *     nothing (the 96 padding bytes cleared)? That decides whether a kernel with
 *     no XSAVE may leave those words zero.
 *
 * A third, `NULL_FPREGS=1`: a frame whose `fpregs` is null, in a child, because
 * the expected answer is that the kernel refuses the frame and kills the task.
 */
#define _GNU_SOURCE
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <ucontext.h>
#include <unistd.h>

static volatile unsigned char live_fx[512];
static volatile unsigned char frame_fx[512];
static volatile int have_frame;
static volatile int null_mode;
static volatile int cleared_magic;
static volatile unsigned char after[4][8];
static volatile unsigned char in_handler[8];
static volatile unsigned int mxcsr_after;

static void handler(int sig, siginfo_t *si, void *ctx)
{
    (void)sig; (void)si;
    ucontext_t *uc = ctx;
    unsigned char *fp = (unsigned char *)uc->uc_mcontext.fpregs;
    if (!fp) {
        return;
    }
    memcpy((void *)frame_fx, fp, 512);
    have_frame = 1;
    if (getenv("CLEAR_MAGIC")) {
        /* `_fpx_sw_bytes` sits at 464 inside the legacy area's padding; clear
         * the whole 96-byte padding region it lives in. */
        memset(fp + 416, 0, 96);
        cleared_magic = 1;
    }
    if (null_mode) {
        uc->uc_mcontext.fpregs = NULL;
    }
    if (getenv("NO_RESTORE")) {
        uc->uc_mcontext.fpregs = NULL;
        __asm__ volatile(
            "pcmpeqd %%xmm8, %%xmm8\n\t"
            "pcmpeqd %%xmm9, %%xmm9\n\t"
            "pcmpeqd %%xmm10, %%xmm10\n\t"
            "pcmpeqd %%xmm11, %%xmm11\n\t"
            ::: "xmm8", "xmm9", "xmm10", "xmm11");
        __asm__ volatile("movq %%xmm8, %0" : "=m"(in_handler));
    }
}

static void run(void)
{
    const uint64_t p0 = 0x1111111111111111ull, p1 = 0x2222222222222222ull;
    const uint64_t p2 = 0x3333333333333333ull, p3 = 0x4444444444444444ull;
    long tgid = syscall(SYS_getpid);
    long tid = syscall(SYS_gettid);
    long nr = SYS_tgkill;

    register long rax_reg __asm__("rax") = nr;
    register long rdi_reg __asm__("rdi") = tgid;
    register long rsi_reg __asm__("rsi") = tid;
    register long rdx_reg __asm__("rdx") = SIGUSR1;

    __asm__ volatile(
        "movq %[p0], %%xmm8\n\t"
        "movq %[p1], %%xmm9\n\t"
        "movq %[p2], %%xmm10\n\t"
        "movq %[p3], %%xmm11\n\t"
        "fxsave %[live]\n\t"
        "syscall\n\t"
        "movq %%xmm8, %%r10\n\t"
        "movq %%r10, %[a0]\n\t"
        "movq %%xmm9, %%r10\n\t"
        "movq %%r10, %[a1]\n\t"
        "movq %%xmm10, %%r10\n\t"
        "movq %%r10, %[a2]\n\t"
        "movq %%xmm11, %%r10\n\t"
        "movq %%r10, %[a3]\n\t"
        "stmxcsr %[mx]\n\t"
        : [a0] "=m"(after[0]), [a1] "=m"(after[1]),
          [a2] "=m"(after[2]), [a3] "=m"(after[3]), [mx] "=m"(mxcsr_after),
          "+r"(rax_reg), "+r"(rdi_reg), "+r"(rsi_reg), "+r"(rdx_reg)
        : [p0] "r"(p0), [p1] "r"(p1), [p2] "r"(p2), [p3] "r"(p3),
          [live] "m"(live_fx)
        : "rcx", "r11", "r10",
          "xmm8", "xmm9", "xmm10", "xmm11",
          "xmm12", "xmm13", "xmm14", "xmm15", "memory");
}

int main(void)
{
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = handler;
    sa.sa_flags = SA_SIGINFO;
    sigemptyset(&sa.sa_mask);
    if (sigaction(SIGUSR1, &sa, NULL)) { perror("sigaction"); return 1; }

    if (getenv("NULL_FPREGS")) {
        pid_t pid = fork();
        if (pid == 0) {
            null_mode = 1;
            run();
            /* If we get here the kernel accepted a null fpregs. */
            _exit(0);
        }
        int st = 0;
        waitpid(pid, &st, 0);
        if (WIFSIGNALED(st))
            printf("null fpregs: child died of signal %d\n", WTERMSIG(st));
        else
            printf("null fpregs: child exited %d (frame accepted)\n",
                   WEXITSTATUS(st));
        return 0;
    }

    run();

    if (!have_frame) { printf("no fpstate in the frame\n"); return 1; }

    int diffs = 0, first = -1;
    for (int i = 0; i < 512; i++) {
        if (live_fx[i] != frame_fx[i]) {
            if (first < 0) first = i;
            diffs++;
        }
    }
    printf("frame vs live fxsave: %d differing bytes", diffs);
    if (first >= 0)
        printf(", first at %d (live %02x, frame %02x)",
               first, live_fx[first], frame_fx[first]);
    else
        printf(" (identical)");
    printf("\n");

    uint64_t f[4];
    for (int i = 0; i < 4; i++)
        memcpy(&f[i], (const void *)(frame_fx + 160 + 16 * (8 + i)), 8);
    printf("frame xmm8..11: %016lx %016lx %016lx %016lx\n", f[0], f[1], f[2], f[3]);
    printf("back  xmm8..11: %016lx %016lx %016lx %016lx\n",
           *(uint64_t *)after[0], *(uint64_t *)after[1],
           *(uint64_t *)after[2], *(uint64_t *)after[3]);
    printf("handler xmm8 after clobber: %016lx\n", *(uint64_t *)in_handler);
    printf("mxcsr after: %#x\n", mxcsr_after);
    printf("magic cleared by handler: %d\n", cleared_magic);
    printf("magic1 now: %#x\n", *(uint32_t *)(frame_fx + 464));
    return 0;
}
