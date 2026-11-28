/* `SO_LINGER{on, 0}`'s egress reset, and what a listener's close does to the
 * connections still sitting in its accept queue.
 *
 * MPOS records `SO_LINGER` as *record-only* and says why: "smoltcp's resets are
 * emitted in reply to an arriving packet, so an unsolicited reset is not
 * something this stack can send" (`docs/notes/` 4.3.4). The same sentence is
 * the recorded reason closing a *listener* answers a `FIN` where Linux answers
 * `RST`. Before building anything, this probe measures what Linux actually
 * does, so the implementation is Linux's shape rather than a guess:
 *
 *   A  default (`{0,0}`) close                  -> peer read returns 0 (EOF)
 *   B  `{1,0}` close, nothing sent              -> peer read returns -1 ECONNRESET
 *   C  `{1,0}` close, unread data in the buffer -> peer read returns -1 ECONNRESET
 *      (the queued bytes are discarded)
 *   D  `{1,5}` close, data sent                 -> peer reads the bytes, then EOF
 *   E  `{1,0}` close on a half-closed (CLOSE_WAIT) connection -> reset too
 *   F  close a *listener* with an unaccepted connection -> that client is reset
 *
 * Run unprivileged.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static int listen_on_loopback(struct sockaddr_in *out) {
    int l = socket(AF_INET, SOCK_STREAM, 0);
    int one = 1;
    setsockopt(l, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    struct sockaddr_in a;
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    a.sin_port = 0;
    if (bind(l, (struct sockaddr *)&a, sizeof a) != 0) {
        perror("bind");
        exit(2);
    }
    if (listen(l, 8) != 0) {
        perror("listen");
        exit(2);
    }
    socklen_t len = sizeof a;
    getsockname(l, (struct sockaddr *)&a, &len);
    *out = a;
    return l;
}

static void set_linger(int fd, int on, int sec) {
    struct linger lg = {.l_onoff = on, .l_linger = sec};
    if (setsockopt(fd, SOL_SOCKET, SO_LINGER, &lg, sizeof lg) != 0)
        perror("setsockopt SO_LINGER");
}

static void report(const char *tag, ssize_t n, const char *buf) {
    if (n > 0)
        printf("  %-44s read -> %zd bytes %.*s\n", tag, n, (int)n, buf);
    else if (n == 0)
        printf("  %-44s read -> 0 (EOF)\n", tag);
    else
        printf("  %-44s read -> -1 errno %d (%s)\n", tag, errno, strerror(errno));
}

int main(void) {
    signal(SIGPIPE, SIG_IGN);
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("== SO_LINGER / close ==\n");

    struct {
        const char *tag;
        int on, sec;
        const char *payload;
        int client_half_closes;
    } cases[] = {
        {"A default {0,0} close, nothing sent", 0, 0, "", 0},
        {"B {1,0} close, nothing sent", 1, 0, "", 0},
        {"C {1,0} close, data queued unread", 1, 0, "hello", 0},
        {"D {1,5} close, data sent", 1, 5, "hello", 0},
        {"E {1,0} close after client half-close", 1, 0, "", 1},
    };
    for (unsigned i = 0; i < sizeof cases / sizeof cases[0]; i++) {
        struct sockaddr_in a;
        int l = listen_on_loopback(&a);
        pid_t p = fork();
        if (p == 0) {
            int c = accept(l, NULL, NULL);
            if (c < 0)
                _exit(3);
            close(l);
            usleep(100 * 1000);
            set_linger(c, cases[i].on, cases[i].sec);
            if (*cases[i].payload)
                write(c, cases[i].payload, strlen(cases[i].payload));
            close(c);
            _exit(0);
        }
        int s = socket(AF_INET, SOCK_STREAM, 0);
        if (connect(s, (struct sockaddr *)&a, sizeof a) != 0) {
            perror("connect");
            exit(2);
        }
        if (cases[i].client_half_closes) {
            usleep(50 * 1000);
            shutdown(s, SHUT_WR);
        }
        usleep(300 * 1000);
        char buf[64];
        for (int r = 0; r < 3; r++) {
            ssize_t n = read(s, buf, sizeof buf);
            char tag[96];
            snprintf(tag, sizeof tag, "%s [read %d]", cases[i].tag, r + 1);
            report(tag, n, buf);
            if (n <= 0)
                break;
        }
        close(s);
        waitpid(p, NULL, 0);
        close(l);
    }

    printf("\n== the peer's write after a {1,0} reset ==\n");
    {
        struct sockaddr_in a;
        int l = listen_on_loopback(&a);
        pid_t p = fork();
        if (p == 0) {
            int c = accept(l, NULL, NULL);
            if (c < 0)
                _exit(3);
            close(l);
            usleep(100 * 1000);
            set_linger(c, 1, 0);
            close(c);
            _exit(0);
        }
        int s = socket(AF_INET, SOCK_STREAM, 0);
        if (connect(s, (struct sockaddr *)&a, sizeof a) != 0) {
            perror("connect");
            exit(2);
        }
        usleep(300 * 1000);
        char buf[8];
        (void)read(s, buf, sizeof buf);
        ssize_t w = write(s, "x", 1);
        if (w < 0)
            printf("  %-44s write -> -1 errno %d (%s)\n", "J after reset", errno,
                   strerror(errno));
        else
            printf("  %-44s write -> %zd\n", "J after reset", w);
        close(s);
        waitpid(p, NULL, 0);
        close(l);
    }

    printf("\n== close a listener with an unaccepted connection ==\n");
    {
        struct sockaddr_in a;
        int l = listen_on_loopback(&a);
        int s = socket(AF_INET, SOCK_STREAM, 0);
        if (connect(s, (struct sockaddr *)&a, sizeof a) != 0) {
            perror("connect");
            exit(2);
        }
        usleep(100 * 1000);
        /* Never accept: the connection sits in the accept queue. */
        close(l);
        usleep(200 * 1000);
        char buf[16];
        ssize_t n = read(s, buf, sizeof buf);
        report("F listener closed", n, buf);
        ssize_t w = write(s, "x", 1);
        if (w < 0)
            printf("  %-44s write -> -1 errno %d (%s)\n", "F listener closed", errno,
                   strerror(errno));
        else
            printf("  %-44s write -> %zd\n", "F listener closed", w);
        close(s);
    }
    printf("\n== read on a socket that never had a connection ==\n");
    {
        int s = socket(AF_INET, SOCK_STREAM, 0);
        char buf[8];
        errno = 0;
        ssize_t n = read(s, buf, sizeof buf);
        printf("  %-44s read -> %zd errno %d (%s)\n", "G never connected", n, errno,
               strerror(errno));
        close(s);
    }
    {
        int s = socket(AF_INET, SOCK_STREAM, 0);
        struct sockaddr_in a;
        memset(&a, 0, sizeof a);
        a.sin_family = AF_INET;
        a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        a.sin_port = htons(1); /* almost certainly nothing listens on port 1 */
        int c = connect(s, (struct sockaddr *)&a, sizeof a);
        char buf[8];
        errno = 0;
        ssize_t n = read(s, buf, sizeof buf);
        printf("  %-44s connect %d, read -> %zd errno %d (%s)\n",
               "H connect refused", c, n, errno, strerror(errno));
        close(s);
    }
    return 0;
}
