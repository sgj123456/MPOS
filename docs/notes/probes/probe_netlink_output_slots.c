/* What does Linux answer a receive whose *output* slots a caller cannot
 * write - and how much of a name slot does it fill?
 *
 * Every receive door writes back into the caller's memory: `recvfrom`'s
 * `src_addr`/`src_addrlen`, `recvmsg`'s `msg_name`, `msg_control` and the
 * `msghdr` fields themselves, and the `iov_base` segments. This kernel wrote
 * several of those with no check at all, so an unmapped slot was a ring-0
 * page fault and the whole machine stopped (`docs/notes/` §8.0.61).
 *
 * Each row is a fresh socket with one queued dump, so "was the front message
 * consumed?" is answered by *which* interface the next peek names - `lo` at
 * 1, `eth0` at 2 - and not by an empty-queue `EAGAIN` alone. `msg_namelen`
 * and the data buffer carry sentinels, so a row also says what the kernel
 * wrote before it refused.
 *
 *   A1 recvfrom  src_addr    unwritable            (12 offered)
 *   A2 recvfrom  src_addrlen unwritable
 *   A3 recvfrom  src_addr set, src_addrlen NULL
 *   A4 recvfrom  src_addr NULL, src_addrlen set
 *   A5 recvfrom  4 bytes offered, 4 mapped         (the copy width)
 *   A6 recvfrom  0 bytes offered, src_addr unmapped
 *   B1 recvmsg   msg_name    unwritable            (12 offered)
 *   B2 recvmsg   msghdr      in a read-only page
 *   B3 recvmsg   msg_name set, msg_namelen zero
 *   B4 recvmsg   msg_name set, msg_namelen 4, name unmapped
 *   B5 recvmsg   msg_name set, msg_namelen 4, 4 mapped
 *   B6 recvmsg   msg_name set, msg_namelen 16 (more than the struct)
 *   C1 recvmsg   msg_control unwritable, nothing to write (route)
 *   C2 recvmsg   msg_control unwritable, a record to write (unix creds)
 *   D1 recvmsg   iov_base    unwritable (stream)
 *   E1 recvmsg   msg_name    unwritable, unnamed unix sender
 *   N1 recvmsg   msg_name    unwritable, named unix sender
 *   N2 recvmsg   msghdr      read-only, unix datagram
 *   U1 recvmsg   msg_control unwritable, room offered (kernel uevent)
 *   U2 recvmsg   msg_name    unwritable (kernel uevent)
 *   U3 recvmsg   msghdr      read-only (kernel uevent)
 *   U4 recvmsg   control room too small / absent (kernel uevent)
 *   F1 the plain answer, the reading every row above is compared to
 *
 * The `U*` rows announce a device by writing its sysfs `uevent` attribute,
 * which needs root; without it they print the reason and claim nothing.
 *
 *   cc -O0 -o probe_netlink_output_slots probe_netlink_output_slots.c
 *   sudo ./probe_netlink_output_slots
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#define UNMAPPED ((void *)0x1000)
#define NAMELEN_SENTINEL 0x5A5A5A5Au
#define DATA_SENTINEL 0xEE

static void row(const char *what, long rc) {
    int e = errno;
    if (rc >= 0)
        printf("%-52s rc=%ld\n", what, rc);
    else
        printf("%-52s rc=%ld errno=%d (%s)\n", what, rc, e, strerror(e));
}

static int nl_socket(void) {
    int fd = socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE);
    if (fd < 0) { perror("socket(AF_NETLINK)"); return -1; }
    struct sockaddr_nl sa;
    memset(&sa, 0, sizeof sa);
    sa.nl_family = AF_NETLINK;
    sa.nl_pid = (unsigned)getpid();
    if (bind(fd, (struct sockaddr *)&sa, sizeof sa) != 0) perror("bind");
    return fd;
}

static int queue_dump(int fd) {
    struct { struct nlmsghdr hdr; struct ifinfomsg ifi; } req;
    memset(&req, 0, sizeof req);
    req.hdr.nlmsg_len = sizeof req;
    req.hdr.nlmsg_type = RTM_GETLINK;
    req.hdr.nlmsg_flags = NLM_F_REQUEST | NLM_F_DUMP;
    req.hdr.nlmsg_seq = 1;
    req.ifi.ifi_family = AF_UNSPEC;
    if (send(fd, &req, sizeof req, 0) < 0) { perror("send dump"); return -1; }
    return 0;
}

static unsigned front_index(int fd) {
    char peek[8192];
    long n = recv(fd, peek, sizeof peek, MSG_PEEK | MSG_DONTWAIT);
    if (n < (long)(sizeof(struct nlmsghdr) + sizeof(struct ifinfomsg))) return 0;
    struct ifinfomsg ifi;
    memcpy(&ifi, peek + sizeof(struct nlmsghdr), sizeof ifi);
    return ifi.ifi_index;
}

static void consumed(int fd, const char *tag, unsigned before) {
    unsigned after = front_index(fd);
    printf("   %s front %u -> %u: the answer %s\n", tag, before, after,
           after == 0 ? "WAS consumed (queue empty)"
                      : (after == before ? "was NOT consumed"
                                         : "was consumed (front moved)"));
}

/* What the first `n` bytes of a name slot hold, `-` for a byte not mapped. */
static void show_slot(const char *tag, const unsigned char *p, size_t mapped) {
    printf("   %s name bytes:", tag);
    for (size_t i = 0; i < 12; i++)
        printf(" %s", i < mapped ? "" : "-"), i < mapped ? printf("%02x", p[i]) : (void)0;
    printf("\n");
}

static void show_data(const char *tag, const unsigned char *p, size_t n) {
    size_t touched = 0;
    for (size_t i = 0; i < n; i++)
        if (p[i] != DATA_SENTINEL) touched = i + 1;
    printf("   %s data bytes written by the kernel: %zu\n", tag, touched);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("== a receive whose output slots cannot be written ==\n");
    static char buf[8192], again[8192];
    memset(buf, DATA_SENTINEL, sizeof buf);
    struct iovec iov = { .iov_base = buf, .iov_len = sizeof buf };
    struct msghdr msg;
    struct sockaddr_nl sa;
    socklen_t slen;
    int fd;
    long n, m;
    unsigned before;

    /* ---- recvfrom's source slots ---- */
    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    slen = sizeof sa;
    n = recvfrom(fd, buf, sizeof buf, 0, (struct sockaddr *)UNMAPPED, &slen);
    row("A1 recvfrom(src_addr=UNMAPPED, 12 offered)", n);
    show_data("A1", (unsigned char *)buf, 64);
    consumed(fd, "A1", before);
    close(fd);

    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    memset(&sa, 0, sizeof sa);
    slen = sizeof sa;
    n = recvfrom(fd, buf, sizeof buf, 0, (struct sockaddr *)&sa,
                 (socklen_t *)UNMAPPED);
    row("A2 recvfrom(src_addrlen=UNMAPPED)", n);
    consumed(fd, "A2", before);
    close(fd);

    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    n = recvfrom(fd, buf, sizeof buf, 0, (struct sockaddr *)&sa, NULL);
    row("A3 recvfrom(src_addr set, src_addrlen NULL)", n);
    consumed(fd, "A3", before);
    close(fd);

    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    slen = NAMELEN_SENTINEL;
    n = recvfrom(fd, buf, sizeof buf, 0, NULL, &slen);
    row("A4 recvfrom(src_addr NULL, src_addrlen set)", n);
    printf("   A4 *src_addrlen after: %u (sentinel %u)\n", slen, NAMELEN_SENTINEL);
    consumed(fd, "A4", before);
    close(fd);

    /* A5: four bytes offered, four mapped - how much is copied, what is
     * reported? The room ends where the mapping does. */
    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    unsigned char *edge = mmap(NULL, 8192, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (edge == MAP_FAILED) { perror("mmap"); return 1; }
    munmap(edge + 4096, 4096);
    memset(edge, 0xAA, 4096);
    slen = 4;
    n = recvfrom(fd, buf, sizeof buf, 0, (struct sockaddr *)(edge + 4096 - 4), &slen);
    row("A5 recvfrom(4 bytes offered, 4 mapped)", n);
    printf("   A5 *src_addrlen after: %u\n", slen);
    show_slot("A5", edge + 4096 - 4, 4);
    consumed(fd, "A5", before);
    close(fd);

    /* A6: no room offered at all, over an unmapped pointer. */
    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    slen = 0;
    n = recvfrom(fd, buf, sizeof buf, 0, (struct sockaddr *)UNMAPPED, &slen);
    row("A6 recvfrom(0 offered, src_addr=UNMAPPED)", n);
    printf("   A6 *src_addrlen after: %u\n", slen);
    consumed(fd, "A6", before);
    close(fd);

    /* ---- recvmsg's name slot and the msghdr itself ---- */
    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    msg.msg_name = UNMAPPED;
    msg.msg_namelen = sizeof(struct sockaddr_nl);
    n = recvmsg(fd, &msg, 0);
    row("B1 recvmsg(msg_name=UNMAPPED, 12 offered)", n);
    printf("   B1 msg_namelen after: %u\n", msg.msg_namelen);
    show_data("B1", (unsigned char *)buf, 64);
    consumed(fd, "B1", before);
    close(fd);

    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    struct msghdr *ro = mmap(NULL, 4096, PROT_READ | PROT_WRITE,
                             MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (ro == MAP_FAILED) { perror("mmap"); return 1; }
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    msg.msg_namelen = NAMELEN_SENTINEL;
    memcpy(ro, &msg, sizeof msg);
    if (mprotect(ro, 4096, PROT_READ) != 0) { perror("mprotect"); return 1; }
    n = recvmsg(fd, ro, 0);
    row("B2 recvmsg(msghdr in a read-only page)", n);
    show_data("B2", (unsigned char *)buf, 64);
    consumed(fd, "B2", before);
    close(fd);

    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    msg.msg_name = UNMAPPED;
    msg.msg_namelen = 0;
    n = recvmsg(fd, &msg, 0);
    row("B3 recvmsg(msg_name=UNMAPPED, msg_namelen=0)", n);
    printf("   B3 msg_namelen after: %u\n", msg.msg_namelen);
    consumed(fd, "B3", before);
    close(fd);

    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    msg.msg_name = UNMAPPED;
    msg.msg_namelen = 4;
    n = recvmsg(fd, &msg, 0);
    row("B4 recvmsg(msg_name=UNMAPPED, msg_namelen=4)", n);
    printf("   B4 msg_namelen after: %u\n", msg.msg_namelen);
    show_data("B4", (unsigned char *)buf, 64);
    consumed(fd, "B4", before);
    close(fd);

    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    memset(edge, 0xAA, 4096);
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    msg.msg_name = edge + 4096 - 4;
    msg.msg_namelen = 4;
    n = recvmsg(fd, &msg, 0);
    row("B5 recvmsg(4 offered, 4 mapped)", n);
    printf("   B5 msg_namelen after: %u\n", msg.msg_namelen);
    show_slot("B5", edge + 4096 - 4, 4);
    consumed(fd, "B5", before);
    close(fd);

    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    memset(&sa, 0, sizeof sa);
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    msg.msg_name = &sa;
    msg.msg_namelen = 16;
    n = recvmsg(fd, &msg, 0);
    row("B6 recvmsg(16 offered, more than the struct)", n);
    printf("   B6 msg_namelen after: %u\n", msg.msg_namelen);
    show_slot("B6", (unsigned char *)&sa, 12);
    consumed(fd, "B6", before);
    close(fd);

    /* ---- the control buffer ---- */
    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    msg.msg_control = UNMAPPED;
    msg.msg_controllen = 64;
    n = recvmsg(fd, &msg, 0);
    row("C1 recvmsg(route, msg_control=UNMAPPED, room 64)", n);
    printf("   C1 msg_flags=0x%x msg_controllen=%zu\n", msg.msg_flags,
           (size_t)msg.msg_controllen);
    consumed(fd, "C1", before);
    close(fd);

    int cpair[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, cpair) != 0) { perror("socketpair"); return 1; }
    int one = 1;
    setsockopt(cpair[0], SOL_SOCKET, SO_PASSCRED, &one, sizeof one);
    if (write(cpair[1], "twelve bytes", 12) != 12) { perror("write"); return 1; }
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    msg.msg_control = UNMAPPED;
    msg.msg_controllen = 64;
    n = recvmsg(cpair[0], &msg, 0);
    row("C2 recvmsg(unix, msg_control=UNMAPPED, creds asked)", n);
    printf("   C2 msg_flags=0x%x msg_controllen=%zu\n", msg.msg_flags,
           (size_t)msg.msg_controllen);
    m = recv(cpair[0], again, sizeof again, MSG_DONTWAIT);
    printf("   C2 next plain receive: %ld - the bytes %s\n", m,
           m == 12 ? "stayed queued" : "were consumed");
    close(cpair[0]); close(cpair[1]);

    /* ---- a stream's data segment ---- */
    int pair[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, pair) != 0) { perror("socketpair"); return 1; }
    if (write(pair[1], "twelve bytes", 12) != 12) { perror("write"); return 1; }
    struct iovec bad_iov = { .iov_base = UNMAPPED, .iov_len = 12 };
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &bad_iov; msg.msg_iovlen = 1;
    n = recvmsg(pair[0], &msg, 0);
    row("D1 recvmsg(stream, iov_base=UNMAPPED)", n);
    m = recv(pair[0], again, sizeof again, MSG_DONTWAIT);
    printf("   D1 next plain receive: %ld - the bytes %s\n", m,
           m == 12 ? "stayed queued" : "were lost");
    close(pair[0]); close(pair[1]);

    /* ---- a unix datagram's name slot ---- */
    int dpair[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, dpair) != 0) { perror("socketpair"); return 1; }
    if (write(dpair[1], "twelve bytes", 12) != 12) { perror("write"); return 1; }
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    msg.msg_name = UNMAPPED;
    msg.msg_namelen = sizeof(struct sockaddr_un);
    n = recvmsg(dpair[0], &msg, 0);
    row("E1 recvmsg(unix dgram, unnamed sender, name UNMAPPED)", n);
    printf("   E1 msg_namelen after: %u\n", msg.msg_namelen);
    m = recv(dpair[0], again, sizeof again, MSG_DONTWAIT);
    printf("   E1 next plain receive: %ld - the message %s\n", m,
           m == 12 ? "stayed queued" : "was consumed");
    close(dpair[0]); close(dpair[1]);

    int npair[2];
    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, npair) != 0) { perror("socketpair"); return 1; }
    struct sockaddr_un bound;
    memset(&bound, 0, sizeof bound);
    bound.sun_family = AF_UNIX;
    strcpy(bound.sun_path, "/tmp/probe_netlink_output_slots.sock");
    unlink(bound.sun_path);
    if (bind(npair[1], (struct sockaddr *)&bound, sizeof bound) != 0) perror("bind");
    if (write(npair[1], "twelve bytes", 12) != 12) { perror("write"); return 1; }
    memset(buf, DATA_SENTINEL, sizeof buf);
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    msg.msg_name = UNMAPPED;
    msg.msg_namelen = sizeof(struct sockaddr_un);
    n = recvmsg(npair[0], &msg, 0);
    row("N1 recvmsg(unix dgram, named sender, name UNMAPPED)", n);
    printf("   N1 msg_namelen after: %u\n", msg.msg_namelen);
    show_data("N1", (unsigned char *)buf, 64);
    m = recv(npair[0], again, sizeof again, MSG_DONTWAIT);
    printf("   N1 next plain receive: %ld - the message %s\n", m,
           m == 12 ? "stayed queued" : "was consumed");
    close(npair[0]); close(npair[1]);
    unlink(bound.sun_path);

    if (socketpair(AF_UNIX, SOCK_DGRAM, 0, npair) != 0) { perror("socketpair"); return 1; }
    if (write(npair[1], "twelve bytes", 12) != 12) { perror("write"); return 1; }
    ro = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (ro == MAP_FAILED) { perror("mmap"); return 1; }
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov; msg.msg_iovlen = 1;
    msg.msg_namelen = NAMELEN_SENTINEL;
    memcpy(ro, &msg, sizeof msg);
    if (mprotect(ro, 4096, PROT_READ) != 0) { perror("mprotect"); return 1; }
    n = recvmsg(npair[0], ro, 0);
    row("N2 recvmsg(unix dgram, msghdr in a read-only page)", n);
    show_data("N2", (unsigned char *)buf, 64);
    m = recv(npair[0], again, sizeof again, MSG_DONTWAIT);
    printf("   N2 next plain receive: %ld - the message %s\n", m,
           m == 12 ? "stayed queued" : "was consumed");
    close(npair[0]); close(npair[1]);

    /* ---- a kernel device event ---- */
    if (geteuid() != 0) {
        printf("U1-U4 skipped: announcing a device needs root\n");
    } else {
        const char *trigger = "/sys/class/net/lo/uevent";
        for (int i = 0; i < 5; i++) {
            const char *tag = i == 0 ? "U1" : i == 1 ? "U2" : i == 2 ? "U3"
                            : i == 3 ? "U4a" : "U4b";
            int ufd = socket(AF_NETLINK, SOCK_RAW, NETLINK_KOBJECT_UEVENT);
            if (ufd < 0) { perror("socket(uevent)"); break; }
            struct sockaddr_nl ua;
            memset(&ua, 0, sizeof ua);
            ua.nl_family = AF_NETLINK;
            ua.nl_groups = 1;
            if (bind(ufd, (struct sockaddr *)&ua, sizeof ua) != 0) perror("bind(uevent)");
            setsockopt(ufd, SOL_SOCKET, SO_PASSCRED, &one, sizeof one);
            int tfd = open(trigger, O_WRONLY);
            if (tfd < 0) { perror("open uevent"); close(ufd); break; }
            if (write(tfd, "add", 3) != 3) perror("write uevent");
            close(tfd);
            memset(buf, DATA_SENTINEL, sizeof buf);
            memset(&msg, 0, sizeof msg);
            msg.msg_iov = &iov; msg.msg_iovlen = 1;
            struct msghdr *use = &msg;
            char what[112];
            if (i == 0) {
                msg.msg_control = UNMAPPED;
                msg.msg_controllen = 64;
                snprintf(what, sizeof what, "%s recvmsg(uevent, msg_control=UNMAPPED, room 64)", tag);
            } else if (i == 1) {
                msg.msg_name = UNMAPPED;
                msg.msg_namelen = sizeof(struct sockaddr_nl);
                snprintf(what, sizeof what, "%s recvmsg(uevent, msg_name=UNMAPPED)", tag);
            } else if (i == 2) {
                ro = mmap(NULL, 4096, PROT_READ | PROT_WRITE,
                          MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
                if (ro == MAP_FAILED) { perror("mmap"); close(ufd); break; }
                memcpy(ro, &msg, sizeof msg);
                if (mprotect(ro, 4096, PROT_READ) != 0) { perror("mprotect"); close(ufd); break; }
                use = ro;
                snprintf(what, sizeof what, "%s recvmsg(uevent, msghdr read-only)", tag);
            } else if (i == 3) {
                char small[8];
                msg.msg_control = small;
                msg.msg_controllen = sizeof small;
                snprintf(what, sizeof what, "%s recvmsg(uevent, control room 8, too small)", tag);
            } else {
                msg.msg_control = NULL;
                msg.msg_controllen = 64;
                snprintf(what, sizeof what, "%s recvmsg(uevent, msg_control NULL, room 64)", tag);
            }
            n = recvmsg(ufd, use, MSG_DONTWAIT);
            row(what, n);
            printf("   %s msg_flags=0x%x msg_controllen=%zu msg_namelen=%u\n", tag,
                   use->msg_flags, (size_t)use->msg_controllen, use->msg_namelen);
            show_data(tag, (unsigned char *)buf, 64);
            m = recv(ufd, again, sizeof again, MSG_DONTWAIT);
            printf("   %s next plain receive: %ld - the event %s\n", tag, m,
                   m > 0 ? "stayed queued" : "was consumed");
            close(ufd);
        }
    }

    /* ---- the plain answer ---- */
    fd = nl_socket(); queue_dump(fd);
    before = front_index(fd);
    memset(buf, DATA_SENTINEL, sizeof buf);
    n = recv(fd, buf, sizeof buf, 0);
    row("F1 recv(plain) on a fresh dump", n);
    show_data("F1", (unsigned char *)buf, 64);
    consumed(fd, "F1", before);
    close(fd);
    return 0;
}
