/* What does Linux write into a control buffer that is shorter than the record
 * it owes - row by row, from zero bytes to thirty-four?
 *
 * A device-event socket whose reader set `SO_PASSCRED` is owed an
 * `SCM_CREDENTIALS` record: 16 bytes of `cmsghdr` plus 12 of `struct ucred`.
 * This kernel answered a room shorter than the whole record with `EMSGSIZE`
 * and **dropped the event**, which is no answer Linux gives on this door - and
 * its copy was unguarded, so a control pointer the caller could not write was
 * a ring-0 page fault that took the machine down (`docs/notes/` §8.0.61).
 *
 * Each row announces one fresh device event (`/sys/class/net/lo/uevent`, so
 * root is required) and receives it through one `recvmsg` with the room below.
 * The control buffer is sentinel-filled, so a row says which bytes the kernel
 * wrote as well as what it reported.
 *
 *   sudo ./probe_netlink_control_room
 *
 * Measured on a current host: below 16 bytes nothing is written, the length
 * reads 0 and `MSG_CTRUNC` is set; from 16 to 27 a record truncated to the
 * room (`cmsg_len` is the count written) with `MSG_CTRUNC`; from 28 the whole
 * record with no flag and `msg_controllen` = min(offered, 32).
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/netlink.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

struct ucred { pid_t pid; uid_t uid; gid_t gid; };

static int trigger(void) {
    int f = open("/sys/class/net/lo/uevent", O_WRONLY);
    if (f < 0) return -1;
    int r = (int)write(f, "add", 3);
    close(f);
    return r;
}

static void one(size_t room) {
    int fd = socket(AF_NETLINK, SOCK_RAW, NETLINK_KOBJECT_UEVENT);
    if (fd < 0) { perror("socket"); return; }
    struct sockaddr_nl a;
    memset(&a, 0, sizeof a);
    a.nl_family = AF_NETLINK;
    a.nl_groups = 1;
    if (bind(fd, (struct sockaddr *)&a, sizeof a) != 0) perror("bind");
    int on = 1;
    setsockopt(fd, SOL_SOCKET, SO_PASSCRED, &on, sizeof on);
    if (trigger() < 0) { perror("write uevent"); close(fd); return; }

    char buf[2048];
    char ctl[64];
    memset(ctl, 0xAA, sizeof ctl);
    struct iovec iov = { buf, sizeof buf };
    struct msghdr m;
    memset(&m, 0, sizeof m);
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    m.msg_control = ctl;
    m.msg_controllen = room;
    long n = recvmsg(fd, &m, MSG_DONTWAIT);
    size_t used = (size_t)m.msg_controllen;
    unsigned long long clen = 0;
    if (used >= 8) memcpy(&clen, ctl, 8);
    printf("room %2zu: rc=%ld flags=0x%x controllen=%2zu cmsg_len=%2llu bytes:",
           room, n, m.msg_flags, used, clen);
    for (size_t i = 0; i < room && i < 32; i++) printf(" %02x", (unsigned char)ctl[i]);
    printf("\n");
    close(fd);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("== a control room shorter than the record Linux owes ==\n");
    if (geteuid() != 0) {
        printf("skipped: announcing a device needs root\n");
        return 0;
    }
    for (size_t room = 0; room <= 34; room++) one(room);
    return 0;
}
