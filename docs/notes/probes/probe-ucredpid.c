/* The `pid` field of a socket's `struct ucred`, and whether it is a *pid*
 * namespace's number rather than a machine-wide one.
 *
 * The user-namespace rung measured the `uid`/`gid` of `SO_PEERCRED` and
 * `SCM_CREDENTIALS` (`.workbuddy/probe-userns8.c`): stored once, rendered
 * through the *reader's* user namespace at the read. The same `struct ucred`
 * has a `pid`, and Linux fills it with `pid_vnr(u->peer_pid)` - the peer's
 * number in the reader's **active pid namespace** (`task_active_pid_ns`), not
 * the machine's number. This probe measures that directly, because the two
 * differ only for a reader that is inside a pid namespace of its own.
 *
 * Three readers, one shape:
 *   - a reader in the machine namespace, peer in the machine namespace: the
 *     peer's machine pid (large);
 *   - a reader *inside* a fresh pid namespace, peer in the same namespace: the
 *     peer's number *there* (1, the namespace's init);
 *   - a reader inside the namespace, peer in the **ancestor** (machine)
 *     namespace: `pid_vnr` of a task it cannot see is 0.
 *
 * `unshare(CLONE_NEWPID)` renumbers the caller's *children*, so the reader has
 * to be a child of the task that unshared - the namespace's init itself.
 *
 * Run as root and unprivileged: a pid namespace needs `CAP_SYS_ADMIN` in the
 * caller's user namespace, so unprivileged it is `EPERM` and the probe prints
 * that instead (the rung's own rule).
 */
#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static void uc(const char *tag, int fd) {
    struct ucred c;
    socklen_t len = sizeof c;
    if (getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &c, &len) != 0) {
        printf("      %-56s getsockopt errno %d\n", tag, errno);
        return;
    }
    printf("      %-56s pid=%d uid=%d gid=%d\n", tag, c.pid, c.uid, c.gid);
}

static void scm(const char *tag, int fd) {
    char buf[8];
    char ctrl[256];
    struct iovec iov = {.iov_base = buf, .iov_len = sizeof buf};
    struct msghdr m;
    memset(&m, 0, sizeof m);
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    m.msg_control = ctrl;
    m.msg_controllen = sizeof ctrl;
    ssize_t n = recvmsg(fd, &m, 0);
    if (n < 0) {
        printf("      %-56s recvmsg errno %d\n", tag, errno);
        return;
    }
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
        if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_CREDENTIALS) {
            struct ucred *u = (struct ucred *)CMSG_DATA(c);
            printf("      %-56s SCM_CREDENTIALS pid=%d uid=%d gid=%d\n", tag, u->pid, u->uid,
                   u->gid);
            return;
        }
    }
    printf("      %-56s (no SCM_CREDENTIALS)\n", tag);
}

static void set_passcred(int fd) {
    int one = 1;
    setsockopt(fd, SOL_SOCKET, SO_PASSCRED, &one, sizeof one);
}

int main(void) {
    printf("uid=%d\n", getuid());

    /* A socketpair made in the machine namespace. Its peer cred is the maker
     * (this process), so a reader inside a child pid namespace sees a task in
     * the *ancestor* namespace - the `pid_vnr` = 0 case. */
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, sv) != 0) {
        printf("socketpair errno %d\n", errno);
        return 1;
    }
    uc("parent: SO_PEERCRED (machine ns, peer machine ns)", sv[0]);

    /* Renumber *children*: the reader below is the namespace's init. */
    if (unshare(CLONE_NEWPID) != 0) {
        printf("unshare(CLONE_NEWPID) errno %d (needs CAP_SYS_ADMIN)\n", errno);
        return 0;
    }

    pid_t init = fork();
    if (init == 0) {
        printf("      init: getpid()=%d (the fresh namespace's own number)\n", getpid());
        /* Peer is in the ancestor namespace -> pid_vnr is 0. */
        uc("init: SO_PEERCRED, peer in ancestor ns", sv[0]);

        /* A socketpair made *inside*: its peer cred is this init, which the
         * namespace knows as 1. The grandchild reads it and must see 1. */
        int sv2[2];
        if (socketpair(AF_UNIX, SOCK_DGRAM, 0, sv2) != 0) exit(1);
        set_passcred(sv2[0]); /* before the send, no race */

        pid_t g = fork();
        if (g == 0) {
            printf("      grandchild: getpid()=%d\n", getpid());
            uc("grandchild: SO_PEERCRED, peer=init (same ns)", sv2[0]);
            /* The init reads this send's SCM_CREDENTIALS: the sender's pid
             * should be the grandchild's number in the namespace (2). */
            (void)!send(sv2[1], "x", 1, 0);
            exit(0);
        }
        scm("init: SCM_CREDENTIALS from grandchild (same ns)", sv2[0]);
        int status = 0;
        waitpid(g, &status, 0);
        exit(0);
    }
    int status = 0;
    waitpid(init, &status, 0);
    return 0;
}
