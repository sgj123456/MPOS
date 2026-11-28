/* probe_tcp_rcvbuf.c - what SO_RCVBUF does to a TCP connection.
 *
 * 1. Does an accepted socket inherit the listener's SO_RCVBUF (set before
 *    listen vs after listen)?
 * 2. The effect: with a small client SO_SNDBUF, how many bytes can the client
 *    push into a server that never reads, as the server's SO_RCVBUF grows?
 * 3. Does setting SO_RCVBUF after connect change the reported number?
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

static int listen_on(int rcvbuf, int set_after_listen, int *port_out) {
    int s = socket(AF_INET, SOCK_STREAM, 0);
    if (rcvbuf > 0 && !set_after_listen) {
        if (setsockopt(s, SOL_SOCKET, SO_RCVBUF, &rcvbuf, sizeof rcvbuf)) perror("setsockopt pre");
    }
    struct sockaddr_in a; memset(&a, 0, sizeof a);
    a.sin_family = AF_INET; a.sin_addr.s_addr = htonl(INADDR_LOOPBACK); a.sin_port = 0;
    if (bind(s, (struct sockaddr *)&a, sizeof a)) { perror("bind"); exit(2); }
    if (listen(s, 1)) { perror("listen"); exit(2); }
    if (rcvbuf > 0 && set_after_listen) {
        if (setsockopt(s, SOL_SOCKET, SO_RCVBUF, &rcvbuf, sizeof rcvbuf)) perror("setsockopt post");
    }
    socklen_t al = sizeof a; getsockname(s, (struct sockaddr *)&a, &al);
    *port_out = ntohs(a.sin_port);
    return s;
}

static unsigned long push(int client, int chunk, unsigned long cap) {
    char buf[8192]; memset(buf, 'x', sizeof buf);
    int fl = fcntl(client, F_GETFL, 0);
    fcntl(client, F_SETFL, fl | O_NONBLOCK);
    unsigned long total = 0;
    while (total < cap) {
        ssize_t n = send(client, buf, chunk, 0);
        if (n < 0) {
            if (errno == EAGAIN || errno == EWOULDBLOCK) break;
            perror("send"); break;
        }
        if (n == 0) break;
        total += (unsigned long)n;
    }
    fcntl(client, F_SETFL, fl);
    return total;
}

static void one(const char *label, int srv_rcvbuf, int set_after_listen, int cli_sndbuf) {
    int port;
    int l = listen_on(srv_rcvbuf, set_after_listen, &port);
    int c = socket(AF_INET, SOCK_STREAM, 0);
    if (cli_sndbuf > 0) {
        if (setsockopt(c, SOL_SOCKET, SO_SNDBUF, &cli_sndbuf, sizeof cli_sndbuf))
            perror("client sndbuf");
    }
    struct sockaddr_in a; memset(&a, 0, sizeof a);
    a.sin_family = AF_INET; a.sin_addr.s_addr = htonl(INADDR_LOOPBACK); a.sin_port = htons(port);
    if (connect(c, (struct sockaddr *)&a, sizeof a)) { perror("connect"); exit(2); }
    int s = accept(l, NULL, NULL);
    int srv_got = 0, cli_got = 0, cli_snd = 0;
    socklen_t ol = sizeof srv_got;
    getsockopt(s, SOL_SOCKET, SO_RCVBUF, &srv_got, &ol);
    ol = sizeof cli_got; getsockopt(c, SOL_SOCKET, SO_RCVBUF, &cli_got, &ol);
    ol = sizeof cli_snd; getsockopt(c, SOL_SOCKET, SO_SNDBUF, &cli_snd, &ol);
    unsigned long pushed = push(c, 4096, 16UL * 1024 * 1024);
    printf("%-34s listener_ask=%7d accepted_rcvbuf=%7d client_sndbuf=%7d pushed=%8lu\n",
           label, srv_rcvbuf, srv_got, cli_snd, pushed);
    close(s); close(c); close(l);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("probe_tcp_rcvbuf\n");

    /* 1. inheritance, before and after listen */
    one("default listener", 0, 0, 4096);
    one("rcvbuf 2048 before listen", 2048, 0, 4096);
    one("rcvbuf 32768 before listen", 32768, 0, 4096);
    one("rcvbuf 262144 before listen", 262144, 0, 4096);
    one("rcvbuf 262144 after listen", 262144, 1, 4096);

    /* 2. the client's own number after connect */
    {
        int port;
        int l = listen_on(0, 0, &port);
        int c = socket(AF_INET, SOCK_STREAM, 0);
        struct sockaddr_in a; memset(&a, 0, sizeof a);
        a.sin_family = AF_INET; a.sin_addr.s_addr = htonl(INADDR_LOOPBACK); a.sin_port = htons(port);
        connect(c, (struct sockaddr *)&a, sizeof a);
        int s = accept(l, NULL, NULL);
        int before = 0; socklen_t ol = sizeof before;
        getsockopt(c, SOL_SOCKET, SO_RCVBUF, &before, &ol);
        int ask = 4096;
        setsockopt(c, SOL_SOCKET, SO_RCVBUF, &ask, sizeof ask);
        int after = 0; ol = sizeof after;
        getsockopt(c, SOL_SOCKET, SO_RCVBUF, &after, &ol);
        printf("client connected: rcvbuf before=%d after ask 4096=%d\n", before, after);
        close(s); close(c); close(l);
    }

    return 0;
}
