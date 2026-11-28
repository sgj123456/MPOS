/* A kernel-origin netlink message, twice: does the kernel attach an
 * `SCM_CREDENTIALS` to it, and does a *read* render that record through the
 * reader's user namespace the way a peer's is?
 *
 * `src/uevent.rs` stamps a kernel event with `Cred::default()` - `pid 0`,
 * `uid 0`, `gid 0` - and `net::socket`'s `recvmsg` hands that to the reader as
 * an `SCM_CREDENTIALS` record. The module's own doc says a listener recognises
 * kernel origin "by the credentials the kernel stamps on what it sends: `uid 0`,
 * `nl_pid 0`". Two measurements, not recollections:
 *
 *   1. does the kernel stamp such a record on a `NETLINK_KOBJECT_UEVENT`
 *      event at all;
 *   2. is a reader in a user namespace that maps uid 0 to 7 told `uid 0` (the
 *      stored value) or `uid 7` (rendered through the reader's table).
 *
 * The event is triggered by adding a dummy network device, a kobject that
 * publishes `add@/devices/virtual/net/...` to the kernel group. Run as root
 * (`ip link add` needs `CAP_NET_ADMIN`, and binding the kernel group is what
 * udev does as root).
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

#define NETLINK_KOBJECT_UEVENT 15
#define UEVENT_GROUP_KERNEL 1

static int listener(void) {
    int fd = socket(AF_NETLINK, SOCK_RAW, NETLINK_KOBJECT_UEVENT);
    if (fd < 0) {
        printf("socket errno %d\n", errno);
        return -1;
    }
    struct sockaddr_nl a;
    memset(&a, 0, sizeof a);
    a.nl_family = AF_NETLINK;
    a.nl_groups = UEVENT_GROUP_KERNEL;
    if (bind(fd, (struct sockaddr *)&a, sizeof a) != 0) {
        printf("bind errno %d\n", errno);
        return -1;
    }
    int one = 1;
    setsockopt(fd, SOL_SOCKET, SO_PASSCRED, &one, sizeof one);
    return fd;
}

static void recv_event(const char *tag, int fd) {
    char buf[2048], ctl[512];
    struct iovec iov = {buf, sizeof buf};
    struct msghdr m;
    memset(&m, 0, sizeof m);
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    m.msg_control = ctl;
    m.msg_controllen = sizeof ctl;
    ssize_t n = recvmsg(fd, &m, 0);
    if (n < 0) {
        printf("      %-44s recvmsg errno %d\n", tag, errno);
        return;
    }
    int found = 0;
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
        if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_CREDENTIALS) {
            struct ucred *u = (struct ucred *)CMSG_DATA(c);
            printf("      %-44s %zd bytes  SCM_CREDENTIALS pid=%d uid=%d gid=%d\n", tag, n,
                   u->pid, u->uid, u->gid);
            found = 1;
        }
    }
    if (!found) printf("      %-44s %zd bytes  (no SCM_CREDENTIALS, controllen=%zu)\n", tag, n,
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
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("uid=%d\n", getuid());

    int a = listener();
    int b = listener();
    if (a < 0 || b < 0) return 1;

    int up[2];
    if (pipe(up) != 0) return 1;

    pid_t child = fork();
    if (child == 0) {
        close(up[0]);
        /* The reader in a user namespace that maps the stored uid 0 to 7. */
        if (unshare(CLONE_NEWUSER) != 0) {
            printf("      unshare(CLONE_NEWUSER) errno %d\n", errno);
            _exit(0);
        }
        int w1 = wr("/proc/self/uid_map", "7 0 1\n");
        wr("/proc/self/setgroups", "deny\n");
        int w2 = wr("/proc/self/gid_map", "7 0 1\n");
        printf("      map writes: uid_map=%d gid_map=%d\n", w1, w2);
        (void)!write(up[1], "r", 1);
        recv_event("kernel event, reader user ns (7<-0)", b);
        _exit(0);
    }

    close(up[1]);
    char c;
    (void)!read(up[0], &c, 1); /* the child is in its user namespace */
    pid_t trig = fork();
    if (trig == 0) {
        usleep(300000);
        execlp("ip", "ip", "link", "add", "mposprobe", "type", "dummy", (char *)NULL);
        _exit(127);
    }
    recv_event("kernel event, reader machine ns", a);
    int st = 0;
    waitpid(trig, &st, 0);
    waitpid(child, &st, 0);
    return 0;
}
