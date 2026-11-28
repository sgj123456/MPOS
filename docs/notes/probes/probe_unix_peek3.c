#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>
static void o(const char *n, long v) { printf("%-50s %ld errno=%d\n", n, v, errno); }
int main(void) {
    int sv[2]; char b[64]; ssize_t n;
    socketpair(AF_UNIX, SOCK_DGRAM, 0, sv);
    send(sv[0], "abcdefghij", 10, 0);
    errno = 0; n = recv(sv[1], b, 4, MSG_TRUNC); o("dgram recv 4|TRUNC", n);
    errno = 0; n = recv(sv[1], b, 10, MSG_DONTWAIT); o("dgram next read", n);
    send(sv[0], "abcdefghij", 10, 0);
    struct iovec iov = { .iov_base = b, .iov_len = 4 };
    struct msghdr mh = {0}; mh.msg_iov = &iov; mh.msg_iovlen = 1;
    errno = 0; n = recvmsg(sv[1], &mh, MSG_TRUNC); o("dgram recvmsg 4|TRUNC", n);
    o("  msg_flags", mh.msg_flags);
    close(sv[0]); close(sv[1]);
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    send(sv[0], "abcdefghij", 10, 0);
    errno = 0; n = recv(sv[1], b, 4, MSG_TRUNC); o("stream recv 4|TRUNC", n);
    errno = 0; n = recv(sv[1], b, 10, MSG_DONTWAIT); o("stream next read", n);
    close(sv[0]); close(sv[1]);
    return 0;
}
