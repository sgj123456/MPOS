/* Which capabilities the *other* namespace flags need when they ride with
 * `CLONE_NEWUSER`.
 *
 * `clone_namespace_verdict` refuses every unserved kind whole, behind a single
 * `privileged` word. Once `CLONE_NEWUSER` is served, the question is whether a
 * word carrying it *and* another kind still needs the caller's CAP_SYS_ADMIN -
 * Linux checks the new-namespace flags against a user namespace, and for
 * `CLONE_NEWUSER` that namespace is the fresh one the child is already in.
 *
 * Run unprivileged: `./probe-userns10`.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef CLONE_NEWUTS
#define CLONE_NEWUTS 0x04000000
#endif
#ifndef CLONE_NEWNS
#define CLONE_NEWNS 0x00020000
#endif
#ifndef CLONE_NEWPID
#define CLONE_NEWPID 0x20000000
#endif
#ifndef CLONE_NEWNET
#define CLONE_NEWNET 0x40000000
#endif
#ifndef CLONE_NEWIPC
#define CLONE_NEWIPC 0x08000000
#endif
#ifndef CLONE_NEWCGROUP
#define CLONE_NEWCGROUP 0x02000000
#endif

static void try_flags(const char *name, unsigned long flags) {
    long child = syscall(SYS_clone, flags | 17 /* SIGCHLD */, 0L, 0L, 0L, 0L);
    if (child < 0) {
        printf("  %-24s refused errno=%d (%s)\n", name, errno, strerror(errno));
        return;
    }
    if (child == 0) {
        _exit(0);
    }
    int st = 0;
    waitpid(child, &st, 0);
    printf("  %-24s created\n", name);
}

int main(void) {
    printf("uid=%d\n", getuid());
    try_flags("NEWUTS alone", CLONE_NEWUTS);
    try_flags("NEWNS alone", CLONE_NEWNS);
    try_flags("NEWUSER", 0x10000000);
    try_flags("NEWUSER|NEWUTS", 0x10000000 | CLONE_NEWUTS);
    try_flags("NEWUSER|NEWNS", 0x10000000 | CLONE_NEWNS);
    try_flags("NEWUSER|NEWPID", 0x10000000 | CLONE_NEWPID);
    try_flags("NEWUSER|NEWNET", 0x10000000 | CLONE_NEWNET);
    try_flags("NEWUSER|NEWIPC", 0x10000000 | CLONE_NEWIPC);
    try_flags("NEWUSER|NEWCGROUP", 0x10000000 | CLONE_NEWCGROUP);
    return 0;
}
