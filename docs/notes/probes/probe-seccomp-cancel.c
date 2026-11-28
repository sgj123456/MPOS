/* Host probe: does the `nr = -1` cancel work at a *seccomp* stop too?
 *
 * `docs/notes/` §8.2's gap says "either stop". `probe-ptrace-cancel.c` measured
 * the ordinary `PTRACE_SYSCALL` entry stop; this is the `SECCOMP_RET_TRACE`
 * stop, where the same `PTRACE_SETREGS` is how a syscall-table sandbox
 * redirects a call. A filter judges `getpid`, a tracer rewrites the number slot
 * to -1 at the seccomp stop, and the child reports what its `getpid` answered.
 *
 * Build: cc -O0 -o probe-seccomp-cancel probe-seccomp-cancel.c
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

#define PTRACE_O_TRACESECCOMP 0x00000080

static int install_trace(int nr, unsigned int data) {
    struct sock_filter filt[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, nr, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_TRACE | data),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
    struct sock_fprog prog = {.len = 4, .filter = filt};
    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0) return -1;
    return (int)syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0, &prog);
}

int main(void) {
    pid_t child = fork();
    if (child == 0) {
        if (ptrace(PTRACE_TRACEME, 0, 0, 0) < 0) _exit(50);
        raise(SIGSTOP);
        if (install_trace(SYS_getpid, 0x1234) < 0) _exit(12);
        errno = 0;
        long r = syscall(SYS_getpid);
        _exit((r == -1 && errno == ENOSYS) ? 0 : 1);
    }
    int status = 0;
    if (waitpid(child, &status, 0) != child) return 1;
    printf("first stop: sig=%d\n", WSTOPSIG(status));
    if (ptrace(PTRACE_SETOPTIONS, child, 0,
               PTRACE_O_TRACESYSGOOD | PTRACE_O_TRACESECCOMP) < 0) {
        printf("SETOPTIONS: %s\n", strerror(errno));
        return 1;
    }
    if (ptrace(PTRACE_CONT, child, 0, 0) < 0) {
        printf("CONT: %s\n", strerror(errno));
        return 1;
    }
    if (waitpid(child, &status, 0) != child) return 1;
    if (!WIFSTOPPED(status)) {
        printf("not a stop: %#x\n", status);
        return 1;
    }
    printf("seccomp stop: status=%#x event=%d sig=%d\n", status, status >> 16,
           WSTOPSIG(status));
    struct user_regs_struct regs;
    if (ptrace(PTRACE_GETREGS, child, 0, &regs) < 0) {
        printf("GETREGS: %s\n", strerror(errno));
        return 1;
    }
    printf("  orig_rax=%ld -> writing -1\n", (long)regs.orig_rax);
    regs.orig_rax = (unsigned long)-1;
    if (ptrace(PTRACE_SETREGS, child, 0, &regs) < 0) {
        printf("SETREGS: %s\n", strerror(errno));
        return 1;
    }
    if (ptrace(PTRACE_CONT, child, 0, 0) < 0) {
        printf("CONT: %s\n", strerror(errno));
        return 1;
    }
    if (waitpid(child, &status, 0) != child) return 1;
    int code = WIFEXITED(status) ? WEXITSTATUS(status) : -1;
    printf("child exit=%d (0 means its getpid read -1/ENOSYS)\n", code);
    printf("=> cancel at the seccomp stop: %s\n",
           code == 0 ? "YES (call skipped)" : "no (the call ran)");
    return 0;
}
