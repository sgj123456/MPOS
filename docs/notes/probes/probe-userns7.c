/* The capability *grant* a user namespace makes, asked precisely: is "full
 * inside" a reset of the sets, and is it masked by the bounding set?
 *
 * probe-userns3 measured it for a caller that had its caps cleared by the
 * shell (`setpriv --reuid=65534`). That leaves two questions the design needs
 * and that run does not answer:
 *
 *   (A) a caller that clears its own sets with `capset` and then unshares -
 *       does the grant put them back?
 *   (B) a caller that first drops a capability from its *bounding* set - does
 *       the grant put it back in the effective set, or is the grant masked by
 *       the bounding set (as execve's pP' = bounding is)?
 *   (C) a child made with `clone(CLONE_NEWUSER)` - is it the same grant?
 *
 * Run as root and as an unprivileged caller: `capset` clearing is allowed to
 * both (root by CAP_SETPCAP, an unprivileged caller by the subset rule).
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/capability.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int capget_(struct __user_cap_data_struct d[2]) {
    struct __user_cap_header_struct h = {.version = _LINUX_CAPABILITY_VERSION_3};
    return syscall(SYS_capget, &h, d);
}
static int capset_(unsigned e, unsigned p, unsigned i) {
    struct __user_cap_header_struct h = {.version = _LINUX_CAPABILITY_VERSION_3};
    struct __user_cap_data_struct d[2] = {{0}};
    d[0].effective = e; d[0].permitted = p; d[0].inheritable = i;
    return syscall(SYS_capset, &h, d);
}
static int bset(int cap) { return prctl(PR_CAPBSET_READ, cap, 0, 0, 0); }

static void show(const char *tag) {
    struct __user_cap_data_struct d[2] = {{0}};
    if (capget_(d) != 0) { printf("      %-34s capget errno %d\n", tag, errno); return; }
    unsigned long long e = (unsigned long long)d[0].effective | ((unsigned long long)d[1].effective << 32);
    unsigned long long p = (unsigned long long)d[0].permitted | ((unsigned long long)d[1].permitted << 32);
    unsigned long long i = (unsigned long long)d[0].inheritable | ((unsigned long long)d[1].inheritable << 32);
    printf("      %-34s CapEff=%#010llx CapPrm=%#010llx CapInh=%#llx bnd[CHOWN=%d,SYS_ADMIN=%d]\n",
           tag, e, p, i, bset(CAP_CHOWN), bset(CAP_SYS_ADMIN));
}

static char stack_[1 << 16] __attribute__((aligned(16)));

static int clone_child(void *arg) {
    (void)arg;
    show("C: the clone child inside");
    exit(0);
}

int main(void) {
    printf("uid=%d\n", getuid());
    show("initial");

    /* (A) clear the sets with capset, then unshare. */
    pid_t a = fork();
    if (a == 0) {
        printf("== (A) capset clear, then unshare ==\n");
        printf("      capset(0,0,0) -> %d (errno %d)\n", capset_(0, 0, 0), errno);
        show("A: after capset clear");
        int rc = unshare(CLONE_NEWUSER);
        printf("      unshare(CLONE_NEWUSER) -> %d (errno %d)\n", rc, rc < 0 ? errno : 0);
        show("A: inside the fresh namespace");
        /* Is the grant *functional*, not just a reporting artifact? A
         * CLONE_NEWNS needs CAP_SYS_ADMIN, which we had cleared. */
        printf("      unshare(CLONE_NEWNS) inside -> %d (errno %d)\n",
               unshare(CLONE_NEWNS), errno);
        exit(0);
    }
    waitpid(a, 0, 0);

    /* (B) drop CAP_SYS_ADMIN from the bounding set first, then clear and
     * unshare: does the grant put it back, or is it masked? */
    pid_t b = fork();
    if (b == 0) {
        printf("== (B) PR_CAPBSET_DROP(CAP_SYS_ADMIN), capset clear, unshare ==\n");
        printf("      PR_CAPBSET_DROP(21) -> %d (errno %d)\n",
               prctl(PR_CAPBSET_DROP, CAP_SYS_ADMIN, 0, 0, 0), errno);
        show("B: after bset drop");
        printf("      capset(0,0,0) -> %d (errno %d)\n", capset_(0, 0, 0), errno);
        int rc = unshare(CLONE_NEWUSER);
        printf("      unshare(CLONE_NEWUSER) -> %d (errno %d)\n", rc, rc < 0 ? errno : 0);
        show("B: inside the fresh namespace");
        exit(0);
    }
    waitpid(b, 0, 0);

    /* (D) does the grant touch the *inheritable* set? Only root can set one
     * here (an unprivileged caller's permitted set is empty), so this is a
     * root-only question. */
    pid_t d = fork();
    if (d == 0) {
        printf("== (D) inheritable set across the unshare ==\n");
        printf("      capset(full,full,CHOWN) -> %d (errno %d)\n",
               capset_(0xffffffffu, 0xffffffffu, 1u << CAP_CHOWN), errno);
        show("D: after capset");
        int rc = unshare(CLONE_NEWUSER);
        printf("      unshare(CLONE_NEWUSER) -> %d (errno %d)\n", rc, rc < 0 ? errno : 0);
        show("D: inside the fresh namespace");
        exit(0);
    }
    waitpid(d, 0, 0);

    /* (E) setns(fd, CLONE_NEWUSER) into a *child* namespace: does joining
     * grant the full set, or only preserve what the caller held? Root-only,
     * because the joiner needs CAP_SYS_ADMIN in the target namespace. */
    printf("== (E) setns into a child user namespace ==\n");
    int sync[2];
    if (pipe(sync) == 0) {
        pid_t keeper = fork();
        if (keeper == 0) {
            close(sync[0]);
            if (unshare(CLONE_NEWUSER) != 0) { dprintf(sync[1], "x"); exit(0); }
            dprintf(sync[1], "x");
            for (;;) pause();
        }
        close(sync[1]);
        char c; ssize_t r = read(sync[0], &c, 1); (void)r;
        char p[64];
        snprintf(p, sizeof p, "/proc/%d/ns/user", (int)keeper);
        int fd = open(p, O_RDONLY);
        /* Keep only CAP_SYS_ADMIN, the one the join needs. */
        printf("      capset(SYS_ADMIN,SYS_ADMIN,0) -> %d (errno %d)\n",
               capset_(1u << CAP_SYS_ADMIN, 1u << CAP_SYS_ADMIN, 0), errno);
        show("E: before setns (only CAP_SYS_ADMIN)");
        int rc = setns(fd, CLONE_NEWUSER);
        printf("      setns(fd, CLONE_NEWUSER) -> %d (errno %d)\n", rc, rc < 0 ? errno : 0);
        show("E: after setns");
        if (fd >= 0) close(fd);
        kill(keeper, SIGKILL);
        waitpid(keeper, 0, 0);
    }

    /* (C) clone(CLONE_NEWUSER): the child is born in a fresh namespace. */
    printf("== (C) clone(CLONE_NEWUSER) ==\n");
    capset_(0, 0, 0);
    show("C: parent after capset clear");
    pid_t c = clone(clone_child, stack_ + sizeof stack_, CLONE_NEWUSER | SIGCHLD, 0);
    printf("      clone(CLONE_NEWUSER|SIGCHLD) -> %d (errno %d)\n", c, c < 0 ? errno : 0);
    if (c > 0) waitpid(c, 0, 0);
    exit(0);
}
