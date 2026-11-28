/* The third id-observation surface of the user-namespace rung: the credentials
 * a *socket* carries.
 *
 * `SO_PEERCRED` (a `getsockopt` read) and `SCM_CREDENTIALS` (a control message
 * attached to a read) both hand the reader a `struct ucred` whose `uid`/`gid`
 * are the *peer's* / *sender's*. The rung's rule so far is that an id is stored
 * once and mapped through the observing namespace's table; the question here is
 * whether these two follow it, and whether the mapping happens at capture time
 * (when the connection or the message was made) or at read time (when the
 * observing task asks).
 *
 * The discriminating test is a reader that reads once before it unshares and
 * again after: if the second read moves, the translation is at read time.
 *
 * `SCM_CREDENTIALS` is attached at *send* time from the sender's stored ids and
 * only if the receiving socket had `SO_PASSCRED` set then, so the two sides
 * shake hands through a pipe before the send.
 *
 * Run as root and unprivileged (the map line names the caller's own stored id).
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static int wr(const char *path, const char *text) {
    int fd = open(path, O_WRONLY);
    if (fd < 0) return -errno;
    ssize_t n = write(fd, text, strlen(text));
    int e = errno;
    close(fd);
    return n < 0 ? -e : 0;
}

static void uc(const char *tag, int fd) {
    struct ucred c;
    socklen_t len = sizeof c;
    if (getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &c, &len) != 0) {
        printf("      %-52s getsockopt errno %d\n", tag, errno);
        return;
    }
    printf("      %-52s pid=%d uid=%d gid=%d\n", tag, c.pid, c.uid, c.gid);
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
        printf("      %-52s recvmsg errno %d\n", tag, errno);
        return;
    }
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
        if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_CREDENTIALS) {
            struct ucred *u = (struct ucred *)CMSG_DATA(c);
            printf("      %-52s SCM_CREDENTIALS pid=%d uid=%d gid=%d\n", tag, u->pid, u->uid,
                   u->gid);
            return;
        }
    }
    printf("      %-52s (no SCM_CREDENTIALS)\n", tag);
}

static void set_passcred(int fd) {
    int one = 1;
    setsockopt(fd, SOL_SOCKET, SO_PASSCRED, &one, sizeof one);
}

int main(void) {
    int outer = getuid();
    printf("uid=%d\n", outer);

    int sv[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, sv) != 0) {
        printf("socketpair errno %d\n", errno);
        return 1;
    }
    int sync_[2];
    if (pipe(sync_) != 0) return 1;

    pid_t child = fork();
    if (child == 0) {
        close(sv[0]);
        close(sync_[0]);
        uc("child: SO_PEERCRED before unshare (machine ns)", sv[1]);
        int rc = unshare(CLONE_NEWUSER);
        if (rc != 0) {
            printf("      unshare errno %d\n", errno);
            exit(0);
        }
        char line[64];
        snprintf(line, sizeof line, "7 %d 1\n", outer);
        int w1 = wr("/proc/self/uid_map", line);
        wr("/proc/self/setgroups", "deny\n");
        int w2 = wr("/proc/self/gid_map", line);
        printf("      map writes: uid_map=%d gid_map=%d\n", w1, w2);
        uc("child: SO_PEERCRED after unshare (7<-outer)", sv[1]);

        /* Receive from the parent (machine ns, stored `outer`). */
        set_passcred(sv[1]);
        (void)!write(sync_[1], "r", 1);
        scm("child: recvmsg SCM_CREDENTIALS from the parent", sv[1]);

        /* Send to the parent; the parent set SO_PASSCRED, so its read gets
         * *our* stored id translated through the *parent's* (identity) map. */
        (void)!write(sync_[1], "s", 1);
        (void)!send(sv[1], "y", 1, 0);
        exit(0);
    }

    close(sv[1]);
    close(sync_[1]);
    uc("parent: SO_PEERCRED of the child (machine ns)", sv[0]);
    set_passcred(sv[0]);
    char c;
    (void)!read(sync_[0], &c, 1); /* "r": the child is ready to receive */
    (void)!send(sv[0], "x", 1, 0);
    (void)!read(sync_[0], &c, 1); /* "s": the child is about to send */
    scm("parent: recvmsg SCM_CREDENTIALS from the child", sv[0]);
    int status = 0;
    waitpid(child, &status, 0);
    return 0;
}
