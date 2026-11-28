/* What does this host's Linux answer for a clone bit no vocabulary carries?
 *
 * t-clone's "an unknown flag bit is EINVAL" claim needs a bit that is outside
 * *both* vocabularies. Every bit below 2^32 is a real Linux flag (the low byte
 * is the exit signal), so the candidate is a bit above 32. This measures what
 * the host does with one, and with CLONE_PTRACE (0x2000), which Linux has and
 * this kernel does not.
 *
 * A bit the host *accepts* starts a child; the child leaves at once through
 * SYS_exit_group so a probe measures an answer rather than running twice.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>

static int probe(unsigned long flags) {
    errno = 0;
    long ret = syscall(SYS_clone, flags, 0, 0, 0, 0);
    if (ret == 0) {
        syscall(SYS_exit_group, 0);
    }
    if (ret < 0) {
        printf("flags 0x%lx -> -1, errno %d\n", flags, errno);
    } else {
        printf("flags 0x%lx -> child %ld (accepted)\n", flags, ret);
        /* reap it so the probe does not leave a zombie */
        int status = 0;
        syscall(SYS_wait4, ret, &status, 0, 0);
    }
    return 0;
}

int main(void) {
    probe(1UL << 32);
    probe(1UL << 44);
    probe(0x2000UL);              /* CLONE_PTRACE */
    probe(0x2000UL | SIGCHLD);    /* CLONE_PTRACE with the fork signal */
    probe(0x0000UL | SIGCHLD);    /* the fork shape, as a control */
    return 0;
}
