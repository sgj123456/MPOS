/* Host probe: what does Linux do with the `nr = -1` sentinel a tracer can
 * write into the syscall-number slot?
 *
 * `docs/notes/` §8.2's gap: a `PTRACE_SETREGS` at a syscall stop that writes
 * **-1** (rather than replacing the number with another one) *cancels* the
 * call. This measures the shapes a kernel has to match:
 *
 *   1. entry stop, getpid  -> -1     the call is skipped; the tracee's
 *                                    syscall() returns -1/ENOSYS
 *   2. entry stop, write   -> -1     no bytes reach the pipe
 *   3. entry stop, getpid  -> 9999   out of range is the same answer as -1
 *   4. exit  stop, orig_rax -> -1    nothing changes: the call already ran,
 *                                    and the result is still the real pid
 *
 * Build: cc -O0 -o probe-ptrace-cancel probe-ptrace-cancel.c
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

#define INFO_BYTES 80
#define OP_ENTRY 1
#define OP_EXIT 2
#define NR_OFF 24

static int info_op(const unsigned char *b) { return b[0]; }
static long info_nr(const unsigned char *b) {
    long n;
    memcpy(&n, b + NR_OFF, sizeof n);
    return n;
}

/* Read the register file, which is where the number slot lives. */
static int get_regs(pid_t c, struct user_regs_struct *r) {
    return ptrace(PTRACE_GETREGS, c, 0, r);
}
static int set_regs(pid_t c, struct user_regs_struct *r) {
    return ptrace(PTRACE_SETREGS, c, 0, r);
}

/* Walk the tracee to the *entry* stop of `want` and report the register file
 * there; the caller decides what to write. */
static int to_entry(pid_t c, long want, struct user_regs_struct *r) {
    unsigned char info[INFO_BYTES];
    for (int i = 0; i < 32; i++) {
        if (ptrace(PTRACE_SYSCALL, c, 0, 0) < 0) return -1;
        int status = 0;
        if (waitpid(c, &status, 0) != c) return -1;
        if (WIFEXITED(status) || WIFSIGNALED(status)) return -2;
        if (ptrace(PTRACE_GET_SYSCALL_INFO, c, (void *)(long)INFO_BYTES, info) < 0)
            return -1;
        if (info_op(info) == OP_ENTRY && info_nr(info) == want) {
            return get_regs(c, r) == 0 ? 0 : -1;
        }
    }
    return -3;
}

/* Run one child to completion after the entry stop of `want`; `rewrite` is the
 * value written into the number slot (or the sentinel CANCEL). Returns the
 * tracee's exit status, and reports the judged call's exit-stop `rax`. */
#define CANCEL ((long)-1)

static long rax_at_exit;
static long nr_at_exit;

static int judge_entry(long want, long rewrite, int *child_status) {
    pid_t child = fork();
    if (child == 0) {
        if (ptrace(PTRACE_TRACEME, 0, 0, 0) < 0) _exit(50);
        raise(SIGSTOP);
        if (want == SYS_getpid) {
            errno = 0;
            long r = syscall(SYS_getpid);
            /* ENOSYS is what a cancelled call reads as. */
            _exit((r == -1 && errno == ENOSYS) ? 0 : 1);
        }
        /* The write case: five bytes to fd 1, which the parent reads. */
        long n = syscall(SYS_write, 1, "hello", 5);
        _exit(n == -1 ? 0 : 1);
    }
    int status = 0;
    if (waitpid(child, &status, 0) != child) return -1;
    ptrace(PTRACE_SETOPTIONS, child, 0, PTRACE_O_TRACESYSGOOD);

    struct user_regs_struct regs;
    int got = to_entry(child, want, &regs);
    if (got != 0) {
        printf("  to_entry failed (%d)\n", got);
        return -1;
    }
    printf("  entry stop: orig_rax=%ld -> writing %ld\n", (long)regs.orig_rax, rewrite);
    regs.orig_rax = rewrite;
    if (set_regs(child, &regs) < 0) {
        printf("  SETREGS failed: %s\n", strerror(errno));
        return -1;
    }
    /* Continue to the judged call's exit stop and read the result. */
    unsigned char info[INFO_BYTES];
    for (int i = 0; i < 32; i++) {
        if (ptrace(PTRACE_SYSCALL, child, 0, 0) < 0) return -1;
        if (waitpid(child, &status, 0) != child) return -1;
        if (WIFEXITED(status) || WIFSIGNALED(status)) break;
        if (ptrace(PTRACE_GET_SYSCALL_INFO, child, (void *)(long)INFO_BYTES, info) < 0)
            return -1;
        if (info_op(info) == OP_EXIT) {
            get_regs(child, &regs);
            rax_at_exit = (long)regs.rax;
            nr_at_exit = (long)regs.orig_rax;
            printf("  exit stop: orig_rax=%ld rax=%ld\n", nr_at_exit, rax_at_exit);
            break;
        }
    }
    /* Let it run out. */
    for (int i = 0; i < 32; i++) {
        if (ptrace(PTRACE_SYSCALL, child, 0, 0) < 0) break;
        if (waitpid(child, &status, 0) != child) break;
        if (WIFEXITED(status) || WIFSIGNALED(status)) break;
    }
    *child_status = status;
    return 0;
}

/* Case 4: rewrite the number slot at the *exit* stop instead. */
static int judge_exit(long want, long rewrite) {
    pid_t child = fork();
    if (child == 0) {
        if (ptrace(PTRACE_TRACEME, 0, 0, 0) < 0) _exit(50);
        raise(SIGSTOP);
        errno = 0;
        long r = syscall(SYS_getpid);
        /* The result must still be the real pid: the write is a no-op. */
        _exit((r > 0 && r == getpid()) ? 0 : 1);
    }
    int status = 0;
    if (waitpid(child, &status, 0) != child) return -1;
    ptrace(PTRACE_SETOPTIONS, child, 0, PTRACE_O_TRACESYSGOOD);

    unsigned char info[INFO_BYTES];
    struct user_regs_struct regs;
    int at_entry = 0;
    for (int i = 0; i < 32; i++) {
        if (ptrace(PTRACE_SYSCALL, child, 0, 0) < 0) return -1;
        if (waitpid(child, &status, 0) != child) return -1;
        if (WIFEXITED(status) || WIFSIGNALED(status)) break;
        if (ptrace(PTRACE_GET_SYSCALL_INFO, child, (void *)(long)INFO_BYTES, info) < 0)
            return -1;
        int op = info_op(info);
        long nr = info_nr(info);
        if (op == OP_ENTRY && nr == want) {
            at_entry = 1;
            continue;
        }
        if (op == OP_EXIT && at_entry) {
            get_regs(child, &regs);
            printf("  exit stop: orig_rax=%ld rax=%ld -> writing orig_rax=%ld\n",
                   (long)regs.orig_rax, (long)regs.rax, rewrite);
            regs.orig_rax = rewrite;
            set_regs(child, &regs);
            at_entry = 0;
        }
    }
    for (int i = 0; i < 32; i++) {
        if (ptrace(PTRACE_SYSCALL, child, 0, 0) < 0) break;
        if (waitpid(child, &status, 0) != child) break;
        if (WIFEXITED(status) || WIFSIGNALED(status)) break;
    }
    return status;
}

int main(void) {
    int status;

    printf("case 1: entry stop, getpid -> -1\n");
    if (judge_entry(SYS_getpid, CANCEL, &status) == 0) {
        printf("  child exit=%d (0 means the tracee read -1/ENOSYS)\n",
               WIFEXITED(status) ? WEXITSTATUS(status) : -1);
        printf("  => cancel: %s\n",
               (WIFEXITED(status) && WEXITSTATUS(status) == 0 &&
                rax_at_exit == -38)
                   ? "YES (rax = -ENOSYS, call skipped)"
                   : "no (the call ran)");
    }

    printf("case 2: entry stop, write -> -1\n");
    {
        int p[2];
        if (pipe(p) == 0) {
            pid_t saver = dup(1);
            dup2(p[1], 1);
            close(p[1]);
            if (judge_entry(SYS_write, CANCEL, &status) == 0) {
                dup2(saver, 1);
                close(saver);
                char buf[64];
                int n = (int)read(p[0], buf, sizeof buf);
                printf("  pipe holds %d bytes: \"%.*s\"\n", n, n > 0 ? n : 0, buf);
                printf("  child exit=%d\n",
                       WIFEXITED(status) ? WEXITSTATUS(status) : -1);
                printf("  => cancel: %s\n", n == 0 ? "YES (nothing written)" : "no");
            }
            close(p[0]);
        }
    }

    printf("case 3: entry stop, getpid -> 9999 (out of range)\n");
    if (judge_entry(SYS_getpid, 9999, &status) == 0) {
        printf("  child exit=%d\n", WIFEXITED(status) ? WEXITSTATUS(status) : -1);
        printf("  => rax at exit = %ld\n", rax_at_exit);
    }

    printf("case 4: exit stop, orig_rax -> -1\n");
    status = judge_exit(SYS_getpid, CANCEL);
    printf("  child exit=%d (0 means the result was still the real pid)\n",
           WIFEXITED(status) ? WEXITSTATUS(status) : -1);
    printf("  => the exit-stop write is a %s\n",
           (WIFEXITED(status) && WEXITSTATUS(status) == 0) ? "no-op" : "change");

    return 0;
}
