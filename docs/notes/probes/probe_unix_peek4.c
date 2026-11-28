#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <unistd.h>
static void o(const char *n, long v) { printf("%-52s %ld errno=%d (%s)\n", n, v, errno, strerror(errno)); }
int main(void) {
    int sv[2]; ssize_t n;
    socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    send(sv[0], "abcdefghij", 10, 0);
    void *bad = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    errno = 0; n = recv(sv[1], bad, 4, MSG_TRUNC);
    o("stream recv TRUNC into PROT_NONE", n);
    errno = 0; n = recv(sv[1], NULL, 0, MSG_TRUNC);
    o("stream recv 0|TRUNC into NULL", n);
    errno = 0; n = recv(sv[1], bad, 4, MSG_PEEK);
    o("stream peek 4 into PROT_NONE", n);
    errno = 0; n = recv(sv[1], NULL, 0, MSG_PEEK);
    o("stream peek 0 into NULL", n);
    errno = 0; n = recv(sv[1], bad, 4, MSG_PEEK|MSG_TRUNC);
    o("stream peek 4|TRUNC into PROT_NONE", n);
    char b[16];
    errno = 0; n = recv(sv[1], b, 10, 0);
    o("stream read all (what is left)", n);

    socketpair(AF_UNIX, SOCK_DGRAM, 0, sv);
    send(sv[0], "abcdefghij", 10, 0);
    errno = 0; n = recv(sv[1], bad, 4, MSG_PEEK);
    o("dgram peek 4 into PROT_NONE", n);
    errno = 0; n = recv(sv[1], bad, 0, MSG_PEEK);
    o("dgram peek 0 into NULL/PROT", n);
    errno = 0; n = recv(sv[1], bad, 4, 0);
    o("dgram read 4 into PROT_NONE", n);
    errno = 0; n = recv(sv[1], b, 10, MSG_DONTWAIT);
    o("dgram next read", n);
    return 0;
}
