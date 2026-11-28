/* A netlink `SCM_CREDENTIALS` pid, when the *sender* is in a pid namespace.
 *
 * `.workbuddy/probe-nlcred.c` established that the reader's pid namespace does
 * not move the pid (a grandchild in a fresh pid namespace still read the
 * machine pid). Linux's `scm_set_cred` computes it once, at send:
 * `scm->creds.pid = pid_vnr(task_tgid(current))`, the sender's number in the
 * sender's *own* active pid namespace - what `getpid()` answers for the sender.
 * This probe confirms that reading, by putting the sender in a pid namespace
 * and asking a reader in the same one.
 *
 * A pid namespace renumbers *children*, so the sender has to be the namespace's
 * init: the parent unshares, forks the init, and the init owns both sockets and
 * sends. Its machine-namespace slot is a large number; its namespace number is
 * 1. Which one the reader sees is the whole question.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <linux/netlink.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static int nl_open(void) {
    int fd = socket(AF_NETLINK, SOCK_RAW, 2 /* NETLINK_USERSOCK */);
    if (fd < 0) exit(1);
    struct sockaddr_nl a;
    memset(&a, 0, sizeof a);
    a.nl_family = AF_NETLINK;
    if (bind(fd, (struct sockaddr *)&a, sizeof a) != 0) exit(1);
    return fd;
}

static unsigned nl_pid_of(int fd) {
    struct sockaddr_nl a;
    socklen_t l = sizeof a;
    getsockname(fd, (struct sockaddr *)&a, &l);
    return a.nl_pid;
}

static void recv_cred(const char *tag, int fd) {
    char buf[256], ctl[256];
    struct iovec iov = {buf, sizeof buf};
    struct msghdr m;
    memset(&m, 0, sizeof m);
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    m.msg_control = ctl;
    m.msg_controllen = sizeof ctl;
    if (recvmsg(fd, &m, 0) < 0) {
        printf("      %-46s recvmsg errno %d\n", tag, errno);
        return;
    }
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
        if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_CREDENTIALS) {
            struct ucred *u = (struct ucred *)CMSG_DATA(c);
            printf("      %-46s pid=%d uid=%d gid=%d\n", tag, u->pid, u->uid, u->gid);
            return;
        }
    }
    printf("      %-46s (no SCM_CREDENTIALS)\n", tag);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (unshare(CLONE_NEWPID) != 0) {
        printf("unshare(CLONE_NEWPID) errno %d (needs CAP_SYS_ADMIN)\n", errno);
        return 0;
    }
    pid_t init = fork();
    if (init == 0) {
        int manager = nl_open();
        int worker = nl_open();
        unsigned wpid = nl_pid_of(worker);
        printf("      sender: getpid()=%d  manager nl_pid=%u worker nl_pid=%u\n", getpid(),
               nl_pid_of(manager), wpid);
        int one = 1;
        setsockopt(worker, SOL_SOCKET, SO_PASSCRED, &one, sizeof one);
        int up[2];
        if (pipe(up) != 0) _exit(1);
        pid_t reader = fork();
        if (reader == 0) {
            close(up[0]);
            printf("      reader: getpid()=%d\n", getpid());
            (void)!write(up[1], "r", 1);
            recv_cred("reader in the sender's pid ns", worker);
            _exit(0);
        }
        close(up[1]);
        char c;
        (void)!read(up[0], &c, 1);
        struct sockaddr_nl a;
        memset(&a, 0, sizeof a);
        a.nl_family = AF_NETLINK;
        a.nl_pid = wpid;
        sendto(manager, "x", 2, 0, (struct sockaddr *)&a, sizeof a);
        int st = 0;
        waitpid(reader, &st, 0);
        _exit(0);
    }
    int st = 0;
    waitpid(init, &st, 0);
    return 0;
}
