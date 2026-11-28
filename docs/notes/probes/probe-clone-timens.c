/* Why does clone(CLONE_NEWTIME|SIGCHLD) answer EINVAL?
 *
 * `CLONE_NEWTIME` is 0x80 - inside the low byte, which `clone(2)` reads as the
 * exit signal. So there are two explanations for the `-22`, with the same
 * observable: the flag is not a way in, or signal number 0x91 is not a signal.
 * `clone3` takes its flags in a struct and has no signal byte, so it tells the
 * two apart.
 *
 * The controls: a plain clone(SIGCHLD), a clone(SIGCHLD|0x80), and the same
 * thing through clone3.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#include <linux/sched.h>

static char stacks[4][65536] __attribute__((aligned(16)));

static int child(void *arg)
{
    (void)arg;
    _exit(0);
}

/* clone(2): the low byte is the signal. */
static int try_clone(unsigned long flags, const char *label)
{
    errno = 0;
    int r = clone(child, stacks[0] + sizeof stacks[0], flags, NULL);
    if (r < 0) {
        printf("  clone(%-28s 0x%08lx) -> errno %d\n", label, flags, errno);
        return -1;
    }
    int st;
    waitpid(r, &st, 0);
    printf("  clone(%-28s 0x%08lx) -> ok, child %d exited %d\n", label, flags, r,
           WIFEXITED(st) ? WEXITSTATUS(st) : -1000);
    return 0;
}

/* clone3(2): flags in a struct, no signal byte. */
static int try_clone3(unsigned long long flags, const char *label)
{
    struct clone_args a;
    memset(&a, 0, sizeof a);
    a.flags = flags;
    a.exit_signal = SIGCHLD;
    a.stack = (unsigned long long)stacks[1];
    a.stack_size = sizeof stacks[1];
    errno = 0;
    long r = syscall(SYS_clone3, &a, sizeof a);
    if (r < 0) {
        printf("  clone3(%-27s 0x%llx) -> errno %d\n", label, flags, errno);
        return -1;
    }
    if (r == 0) _exit(0);
    int st;
    waitpid((pid_t)r, &st, 0);
    printf("  clone3(%-27s 0x%llx) -> ok, child %ld exited %d\n", label, flags, (long)r,
           WIFEXITED(st) ? WEXITSTATUS(st) : -1000);
    return 0;
}

int main(void)
{
    printf("clone(2), low byte is the exit signal:\n");
    try_clone(SIGCHLD, "SIGCHLD");
    try_clone(SIGCHLD | CLONE_NEWNS, "SIGCHLD|CLONE_NEWNS");
    try_clone(SIGCHLD | CLONE_NEWNET, "SIGCHLD|CLONE_NEWNET");
    try_clone(SIGCHLD | CLONE_NEWTIME, "SIGCHLD|CLONE_NEWTIME (=0x91)");
    try_clone(0x80, "0x80 alone (signal 128)");

    printf("clone3(2), flags in a struct and the signal in its own field:\n");
    try_clone3(0, "no flags");
    try_clone3(CLONE_NEWNET, "CLONE_NEWNET");
    try_clone3(CLONE_NEWTIME, "CLONE_NEWTIME");
    try_clone3(CLONE_NEWTIME | CLONE_VM, "CLONE_NEWTIME|CLONE_VM");
    return 0;
}
