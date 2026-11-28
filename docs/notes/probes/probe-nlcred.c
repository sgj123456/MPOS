/* The netlink family's own `struct ucred`, and whether a *read* renders it
 * through the reader's namespaces the way the unix family's does.
 *
 * `src/uevent.rs` stamps every queued message with the sender's credentials
 * (`pid`, `uid`, `gid`) - the kernel's own events with an all-zero record - and
 * `net::socket`'s `recvmsg` hands them to the reader as an `SCM_CREDENTIALS`
 * control message. The unix family's rule (`.workbuddy/probe-userns8.c`) is
 * that the ids are stored once and mapped through the *reader's* user namespace
 * at the read, and its pid through the reader's pid namespace
 * (`.workbuddy/probe-ucredpid.c`). Whether netlink follows the same rule is a
 * measurement of *that* family, which is what this probe makes.
 *
 * The discriminating case is a reader that is in a namespace the sender is not:
 * send once from the machine namespace, read it before the reader unshares and
 * again after. If the ids move, netlink renders at the read; if they do not, it
 * stores them raw.
 *
 * `NETLINK_USERSOCK` is used for the peer path because it needs no privilege -
 * the credential handling is the protocol-independent `netlink_sendmsg` /
 * `netlink_recvmsg` code, so the family's rule is the same on
 * `NETLINK_KOBJECT_UEVENT`.
 *
 * A blocking read is used deliberately: the reader parks until the sender has
 * sent, which is the only ordering that lets the sender stay in the machine
 * namespace while the reader moves.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/netlink.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static int nl_open(int proto) {
    int fd = socket(AF_NETLINK, SOCK_RAW, proto);
    if (fd < 0) {
        printf("socket(%d) errno %d\n", proto, errno);
        exit(1);
    }
    struct sockaddr_nl a;
    memset(&a, 0, sizeof a);
    a.nl_family = AF_NETLINK;
    if (bind(fd, (struct sockaddr *)&a, sizeof a) != 0) {
        printf("bind errno %d\n", errno);
        exit(1);
    }
    return fd;
}

static unsigned nl_pid_of(int fd) {
    struct sockaddr_nl a;
    socklen_t l = sizeof a;
    if (getsockname(fd, (struct sockaddr *)&a, &l) != 0) return 0;
    return a.nl_pid;
}

static void set_passcred(int fd) {
    int one = 1;
    if (setsockopt(fd, SOL_SOCKET, SO_PASSCRED, &one, sizeof one) != 0)
        printf("      setsockopt(SO_PASSCRED) errno %d\n", errno);
}

static int nl_send(int fd, unsigned dest, const char *p) {
    struct sockaddr_nl a;
    memset(&a, 0, sizeof a);
    a.nl_family = AF_NETLINK;
    a.nl_pid = dest;
    return sendto(fd, p, strlen(p) + 1, 0, (struct sockaddr *)&a, sizeof a);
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
    ssize_t n = recvmsg(fd, &m, 0);
    if (n < 0) {
        printf("      %-56s recvmsg errno %d\n", tag, errno);
        return;
    }
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
        if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_CREDENTIALS) {
            struct ucred *u = (struct ucred *)CMSG_DATA(c);
            printf("      %-56s pid=%d uid=%d gid=%d\n", tag, u->pid, u->uid, u->gid);
            return;
        }
    }
    printf("      %-56s (no SCM_CREDENTIALS, controllen=%zu)\n", tag,
           (size_t)m.msg_controllen);
}

static int wr(const char *path, const char *s) {
    int fd = open(path, O_WRONLY);
    if (fd < 0) return -1;
    int r = write(fd, s, strlen(s));
    close(fd);
    return r;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0); /* children leave with _exit */
    int outer = getuid();
    printf("uid=%d gid=%d\n", outer, getgid());

    int manager = nl_open(NETLINK_USERSOCK);
    int worker = nl_open(NETLINK_USERSOCK);
    unsigned mpid = nl_pid_of(manager);
    unsigned wpid = nl_pid_of(worker);
    printf("manager nl_pid=%u worker nl_pid=%u\n", mpid, wpid);
    /* SO_PASSCRED on the *reader*, the shape the unix probe used. */
    set_passcred(worker);

    int up[2];
    if (pipe(up) != 0) return 1;

    pid_t child = fork();
    if (child == 0) {
        close(up[0]);
        /* Stage 1: reader in the machine namespace. */
        (void)!write(up[1], "a", 1);
        recv_cred("child: machine ns, sender machine ns", worker);

        /* Stage 2: a user namespace, mapping the sender's real uid to 7. */
        if (unshare(CLONE_NEWUSER) != 0) {
            printf("      unshare(CLONE_NEWUSER) errno %d\n", errno);
            _exit(0);
        }
        char line[64];
        snprintf(line, sizeof line, "7 %d 1\n", outer);
        int w1 = wr("/proc/self/uid_map", line);
        wr("/proc/self/setgroups", "deny\n");
        int w2 = wr("/proc/self/gid_map", line);
        printf("      map writes: uid_map=%d gid_map=%d\n", w1, w2);
        (void)!write(up[1], "b", 1);
        recv_cred("child: user ns (7<-outer), sender machine ns", worker);

        /* Stage 3: a pid namespace on top; the reader must be its child. */
        if (unshare(CLONE_NEWPID) != 0) {
            printf("      unshare(CLONE_NEWPID) errno %d\n", errno);
            _exit(0);
        }
        pid_t g = fork();
        if (g == 0) {
            printf("      grandchild: getpid()=%d\n", getpid());
            (void)!write(up[1], "g", 1);
            recv_cred("grandchild: pid ns, sender ancestor ns", worker);
            _exit(0);
        }
        int st = 0;
        waitpid(g, &st, 0);
        _exit(0);
    }

    close(up[1]);
    char c;
    (void)!read(up[0], &c, 1); /* 'a': child ready in machine ns */
    nl_send(manager, wpid, "one");
    (void)!read(up[0], &c, 1); /* 'b': child in user ns */
    nl_send(manager, wpid, "two");
    (void)!read(up[0], &c, 1); /* 'g': grandchild ready in pid ns */
    nl_send(manager, wpid, "three");
    int st = 0;
    waitpid(child, &st, 0);
    return 0;
}
