// SCM_RIGHTS on a named AF_UNIX SOCK_SEQPACKET message: a take installs the
// record's descriptors, a peek installs its own set and leaves the record, and
// a zero-length room still gets the control data.
//
// cc -O2 -o /tmp/probe_seqpacket3 probe_unix_seqpacket3.c

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <unistd.h>

static int pair_seq(int *server, int *client) {
    char name[64];
    snprintf(name, sizeof name, "sp3-%d", getpid());
    int l = socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0);
    struct sockaddr_un a;
    memset(&a, 0, sizeof a);
    a.sun_family = AF_UNIX; a.sun_path[0] = 0; strcpy(a.sun_path + 1, name);
    socklen_t len = offsetof(struct sockaddr_un, sun_path) + 1 + strlen(name);
    if (bind(l, (struct sockaddr *)&a, len) || listen(l, 4)) { perror("listen"); return -1; }
    *client = socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0);
    if (connect(*client, (struct sockaddr *)&a, len)) { perror("connect"); return -1; }
    *server = accept(l, NULL, NULL);
    close(l);
    return 0;
}

static ssize_t send_fd(int fd, int pass) {
    char data = 'x';
    struct iovec iov = {&data, 1};
    char ctl[CMSG_SPACE(sizeof(int))];
    struct msghdr m;
    memset(&m, 0, sizeof m);
    m.msg_iov = &iov; m.msg_iovlen = 1;
    m.msg_control = ctl; m.msg_controllen = sizeof ctl;
    struct cmsghdr *cm = CMSG_FIRSTHDR(&m);
    cm->cmsg_level = SOL_SOCKET; cm->cmsg_type = SCM_RIGHTS;
    cm->cmsg_len = CMSG_LEN(sizeof(int));
    memcpy(CMSG_DATA(cm), &pass, sizeof pass);
    return sendmsg(fd, &m, 0);
}

// Receive with a room of `room` bytes and a control buffer; answer the byte
// count, the flags, and the descriptor (or -1).
static ssize_t recv_fd(int fd, size_t room, int flags, int *got) {
    char data[16];
    char ctl[CMSG_SPACE(sizeof(int))];
    struct iovec iov = {data, room};
    struct msghdr m;
    memset(&m, 0, sizeof m);
    m.msg_iov = &iov; m.msg_iovlen = 1;
    m.msg_control = ctl; m.msg_controllen = sizeof ctl;
    ssize_t n = recvmsg(fd, &m, flags);
    *got = -1;
    struct cmsghdr *cm = CMSG_FIRSTHDR(&m);
    if (cm && cm->cmsg_type == SCM_RIGHTS) memcpy(got, CMSG_DATA(cm), sizeof *got);
    return n;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);

    // 1. A take installs the descriptors; the byte count is the message's.
    {
        int s, c; pair_seq(&s, &c);
        int p[2]; pipe(p);
        write(p[1], "z", 1);
        ssize_t sent = send_fd(c, p[0]);
        int fd = -1;
        ssize_t n = recv_fd(s, 8, 0, &fd);
        char b = '?';
        ssize_t via = fd >= 0 ? read(fd, &b, 1) : -1;
        printf("scm take: sent=%zd recv=%zd fd=%d read=%zd byte=%c\n",
               sent, n, fd, via, b);
        printf("scm take: the installed fd reads the pipe (%zd, '%c')\n", via, b);
        if (fd >= 0) close(fd);
        close(p[0]); close(p[1]); close(c); close(s);
    }

    // 2. A peek installs one set and leaves the record, so the take after it
    //    installs a second, different descriptor.
    {
        int s, c; pair_seq(&s, &c);
        int p[2]; pipe(p);
        send_fd(c, p[0]);
        int first = -1, second = -1;
        ssize_t a = recv_fd(s, 8, MSG_PEEK, &first);
        ssize_t b = recv_fd(s, 8, 0, &second);
        printf("scm peek: peek=%zd fd=%d, take=%zd fd=%d, distinct=%d\n",
               a, first, b, second, first != second);
        if (first >= 0) close(first);
        if (second >= 0) close(second);
        close(p[0]); close(p[1]); close(c); close(s);
    }

    // 3. A zero-length data room still receives the control data and consumes
    //    the message.
    {
        int s, c; pair_seq(&s, &c);
        int p[2]; pipe(p);
        send_fd(c, p[0]);
        int fd = -1;
        ssize_t n = recv_fd(s, 0, 0, &fd);
        printf("scm zero room: recv=%zd fd=%d\n", n, fd);
        nonblock: {
            int fl = fcntl(s, F_GETFL, 0);
            fcntl(s, F_SETFL, fl | O_NONBLOCK);
        }
        char z;
        struct iovec iov = {&z, 1};
        struct msghdr m;
        memset(&m, 0, sizeof m);
        m.msg_iov = &iov; m.msg_iovlen = 1;
        ssize_t after = recvmsg(s, &m, 0);
        printf("scm zero room: next=%zd errno=%d\n", after, errno);
        if (fd >= 0) close(fd);
        close(p[0]); close(p[1]); close(c); close(s);
    }

    return 0;
}
