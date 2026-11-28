/* What does Linux report to the surviving end of a Unix connection when
 * the peer's descriptor is closed?  Measured for SOCK_SEQPACKET and
 * SOCK_STREAM, through poll(2) and epoll_wait(2), for both a socketpair
 * half and a named listener's accepted connection.  The udev shape is the
 * named SEQPACKET one: `udevadm settle` polls its connected socket after
 * the daemon has accepted, read the ping and closed its end.
 */
#define _GNU_SOURCE
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/epoll.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <fcntl.h>

static void report(const char *tag, int poll_n, short revents, int ep_n,
                   unsigned ep_events, ssize_t recv_n, int recv_errno,
                   int recv_flags) {
    printf("%-34s poll=%d revents=0x%03x  epoll=%d events=0x%08x  recv=%zd"
           " recv_errno=%d flags=0x%x\n",
           tag, poll_n, (unsigned short)revents, ep_n, ep_events,
           recv_n, recv_errno, recv_flags);
}

static void pair_test(int type, const char *name) {
    int sv[2];
    if (socketpair(AF_UNIX, type, 0, sv) < 0) { printf("%s socketpair errno=%d\n", name, errno); return; }
    int ep = epoll_create1(0);
    struct epoll_event ev = { .events = EPOLLIN, .data.u64 = 7 };
    epoll_ctl(ep, EPOLL_CTL_ADD, sv[0], &ev);
    close(sv[1]);
    char b = 0;
    short re = 0;
    struct pollfd p = { .fd = sv[0], .events = POLLIN };
    int pn = poll(&p, 1, 1000);
    re = p.revents;
    struct epoll_event out = {0};
    int en = epoll_wait(ep, &out, 1, 1000);
    errno = 0;
    ssize_t r = recv(sv[0], &b, 1, MSG_DONTWAIT);
    int e = errno;
    report(name, pn, re, en, en > 0 ? out.events : 0, r, e, 0);
    close(sv[0]);
    close(ep);
}

/* The named-connection shape: child connects and then polls; parent
 * accepts, reads one message and closes.  Ordering is by sleep plus a
 * pipe handshake so the close happens before the child's poll. */
static void named_test(int type, const char *name) {
    const char *path = type == SOCK_SEQPACKET ? "/tmp/linuxprobe-seq.sock" : "/tmp/linuxprobe-str.sock";
    unlink(path);
    int l = socket(AF_UNIX, type | SOCK_CLOEXEC, 0);
    struct sockaddr_un a = { .sun_family = AF_UNIX };
    strncpy(a.sun_path, path, sizeof a.sun_path - 1);
    bind(l, (void *)&a, sizeof a);
    listen(l, 8);
    int sync_pipe[2];
    pipe(sync_pipe);
    pid_t pid = fork();
    if (pid == 0) {
        close(sync_pipe[1]);
        int c = socket(AF_UNIX, type | SOCK_CLOEXEC, 0);
        connect(c, (void *)&a, sizeof a);
        char m = 'P';
        send(c, &m, 1, 0);
        int ep = epoll_create1(0);
        struct epoll_event ev = { .events = EPOLLIN, .data.u64 = 9 };
        epoll_ctl(ep, EPOLL_CTL_ADD, c, &ev);
        char go;
        read(sync_pipe[0], &go, 1);   /* parent: accepted, read, closed */
        short re = 0;
        struct pollfd p = { .fd = c, .events = POLLIN };
        int pn = poll(&p, 1, 1000);
        re = p.revents;
        struct epoll_event out = {0};
        int en = epoll_wait(ep, &out, 1, 1000);
        errno = 0;
        char b = 0;
        ssize_t r = recv(c, &b, 1, MSG_DONTWAIT);
        int e = errno;
        report(name, pn, re, en, en > 0 ? out.events : 0, r, e, 0);
        _exit(0);
    }
    close(sync_pipe[0]);
    sleep(1);                          /* let the child connect and send */
    int s = accept4(l, NULL, NULL, SOCK_CLOEXEC);
    char b = 0;
    recv(s, &b, 1, 0);
    close(s);                          /* the daemon's close */
    write(sync_pipe[1], "x", 1);
    waitpid(pid, NULL, 0);
    close(l);
    close(sync_pipe[1]);
    unlink(path);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    pair_test(SOCK_SEQPACKET, "socketpair seqpacket, peer closed");
    pair_test(SOCK_STREAM, "socketpair stream, peer closed");
    named_test(SOCK_SEQPACKET, "named seqpacket, server closed");
    named_test(SOCK_STREAM, "named stream, server closed");
    return 0;
}
