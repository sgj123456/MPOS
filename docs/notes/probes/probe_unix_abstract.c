/* probe_unix_abstract.c - what Linux answers for the abstract namespace.
 *
 * Run on the host; the claims `t-unix` will make come from here rather than
 * from a man page. The questions are the ones this kernel has to match:
 *
 *   1. `bind` an explicit abstract name (`sun_path[0] == 0`, a name after it)
 *   2. `bind` the same name again
 *   3. what `getsockname` reports afterwards: the bytes, and `addrlen`
 *   4. `listen` + `connect` + `accept` over the name
 *   5. `connect` to a name nobody bound (stream)
 *   6. `connect` to a name nobody bound (datagram)
 *   7. an empty path: `addrlen == sizeof(sa_family_t)`
 *   8. a name with an interior NUL byte
 *   9. a name that is only a NUL (`addrlen == 3`)
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static int e(void) { return errno; }

/* A sockaddr_un with an abstract name: family, NUL, then `len` name bytes. */
static socklen_t abs_addr(struct sockaddr_un *sa, const char *name, size_t len) {
    memset(sa, 0, sizeof *sa);
    sa->sun_family = AF_UNIX;
    memcpy(sa->sun_path + 1, name, len);
    return (socklen_t)(2 + 1 + len);
}

int main(void) {
    struct sockaddr_un sa, back;
    socklen_t backlen;
    int fd, fd2, fd3, c;

    /* 1. an explicit abstract name */
    fd = socket(AF_UNIX, SOCK_STREAM, 0);
    socklen_t n = abs_addr(&sa, "mpos-probe", 10);
    errno = 0;
    int r = bind(fd, (struct sockaddr *)&sa, n);
    printf("1 bind abstract      -> %d (errno %d)\n", r, r ? e() : 0);
    if (r != 0) return 1;

    /* 2. the same name again */
    fd2 = socket(AF_UNIX, SOCK_STREAM, 0);
    errno = 0;
    r = bind(fd2, (struct sockaddr *)&sa, n);
    printf("2 bind again         -> %d (errno %d)\n", r, r ? e() : 0);

    /* 3. getsockname */
    memset(&back, 0, sizeof back);
    backlen = sizeof back;
    errno = 0;
    r = getsockname(fd, (struct sockaddr *)&back, &backlen);
    printf("3 getsockname        -> %d addrlen %u first %02x-%02x name \"%.*s\" (errno %d)\n",
           r, backlen, (unsigned char)back.sun_path[0], (unsigned char)back.sun_path[1],
           (int)(backlen > 3 ? backlen - 3 : 0), back.sun_path + 2, r ? e() : 0);

    /* 4. listen, connect, accept */
    errno = 0;
    r = listen(fd, 4);
    printf("4 listen             -> %d (errno %d)\n", r, r ? e() : 0);
    fd3 = socket(AF_UNIX, SOCK_STREAM, 0);
    errno = 0;
    r = connect(fd3, (struct sockaddr *)&sa, n);
    printf("4 connect            -> %d (errno %d)\n", r, r ? e() : 0);
    errno = 0;
    c = accept(fd, NULL, NULL);
    printf("4 accept             -> %d (errno %d)\n", c, c < 0 ? e() : 0);
    if (c >= 0) close(c);
    close(fd3);

    /* 5. a stream connect to a name nobody bound */
    fd3 = socket(AF_UNIX, SOCK_STREAM, 0);
    socklen_t m = abs_addr(&sa, "mpos-nobody", 11);
    errno = 0;
    r = connect(fd3, (struct sockaddr *)&sa, m);
    printf("5 stream->missing    -> %d (errno %d)\n", r, r ? e() : 0);
    close(fd3);

    /* 6. the same for a datagram socket */
    fd3 = socket(AF_UNIX, SOCK_DGRAM, 0);
    errno = 0;
    r = connect(fd3, (struct sockaddr *)&sa, m);
    printf("6 dgram->missing     -> %d (errno %d)\n", r, r ? e() : 0);
    close(fd3);

    /* 7. no name at all: `addrlen` is only the family */
    fd3 = socket(AF_UNIX, SOCK_STREAM, 0);
    memset(&sa, 0, sizeof sa);
    sa.sun_family = AF_UNIX;
    errno = 0;
    r = bind(fd3, (struct sockaddr *)&sa, sizeof(sa_family_t));
    printf("7 bind addrlen==2    -> %d (errno %d)\n", r, r ? e() : 0);
    if (r == 0) {
        memset(&back, 0, sizeof back);
        backlen = sizeof back;
        if (getsockname(fd3, (struct sockaddr *)&back, &backlen) == 0) {
            printf("7   autobound name   addrlen %u first %02x\n", backlen,
                   (unsigned char)back.sun_path[0]);
        }
    }
    close(fd3);

    /* 8. a name with an interior NUL */
    fd3 = socket(AF_UNIX, SOCK_STREAM, 0);
    memset(&sa, 0, sizeof sa);
    sa.sun_family = AF_UNIX;
    sa.sun_path[1] = 'a';
    sa.sun_path[2] = 'b';
    sa.sun_path[3] = 'c';
    errno = 0;
    r = bind(fd3, (struct sockaddr *)&sa, 2 + 1 + 5);
    printf("8 interior NUL       -> %d (errno %d)\n", r, r ? e() : 0);
    close(fd3);

    /* 9. a name that is only the NUL */
    fd3 = socket(AF_UNIX, SOCK_STREAM, 0);
    memset(&sa, 0, sizeof sa);
    sa.sun_family = AF_UNIX;
    errno = 0;
    r = bind(fd3, (struct sockaddr *)&sa, 3);
    printf("9 bind addrlen==3    -> %d (errno %d)\n", r, r ? e() : 0);
    close(fd3);

    /* 10. connect with `addrlen == 2`: no name at all */
    fd3 = socket(AF_UNIX, SOCK_STREAM, 0);
    memset(&sa, 0, sizeof sa);
    sa.sun_family = AF_UNIX;
    errno = 0;
    r = connect(fd3, (struct sockaddr *)&sa, sizeof(sa_family_t));
    printf("10 connect addrlen==2 -> %d (errno %d)\n", r, r ? e() : 0);
    close(fd3);

    /* 11. a datagram `sendto` an abstract name (dbus's shape) */
    fd3 = socket(AF_UNIX, SOCK_DGRAM, 0);
    socklen_t n2 = abs_addr(&sa, "mpos-dgram", 10);
    errno = 0;
    r = sendto(fd3, "x", 1, 0, (struct sockaddr *)&sa, n2);
    printf("11 dgram sendto missing -> %d (errno %d)\n", r, r ? e() : 0);
    close(fd3);

    /* 12. is the abstract namespace one namespace across socket types? */
    fd3 = socket(AF_UNIX, SOCK_DGRAM, 0);
    socklen_t n3 = abs_addr(&sa, "mpos-probe", 10);   /* the stream name from 1 */
    errno = 0;
    r = bind(fd3, (struct sockaddr *)&sa, n3);
    printf("12 dgram bind same name -> %d (errno %d)\n", r, r ? e() : 0);
    close(fd3);

    /* 13. a datagram `sendto` with `addrlen == 2` (no name) */
    fd3 = socket(AF_UNIX, SOCK_DGRAM, 0);
    memset(&sa, 0, sizeof sa);
    sa.sun_family = AF_UNIX;
    errno = 0;
    r = sendto(fd3, "x", 1, 0, (struct sockaddr *)&sa, sizeof(sa_family_t));
    printf("13 dgram sendto addrlen==2 -> %d (errno %d)\n", r, r ? e() : 0);
    close(fd3);

    close(fd2);
    close(fd);
    return 0;
}
