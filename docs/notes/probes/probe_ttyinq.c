/* The tty's FIONREAD, measured cleanly: does an incomplete canonical line
 * count, or only readable bytes? The earlier probe polluted the line
 * discipline (5 raw bytes left in the buffer) so the canonical figures were
 * unreadable. This uses a fresh pair per case.
 *
 * Run: gcc -O0 -o probe_ttyinq probe_ttyinq.c && ./probe_ttyinq
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <termios.h>
#include <sys/ioctl.h>
#include <unistd.h>

#ifndef FIONREAD
#define FIONREAD 0x541B
#endif

static int fresh(int *slave_out) {
    int m = posix_openpt(O_RDWR | O_NOCTTY);
    if (m < 0) { perror("posix_openpt"); exit(2); }
    grantpt(m);
    unlockpt(m);
    int sl = open(ptsname(m), O_RDWR | O_NOCTTY);
    if (sl < 0) { perror("open slave"); exit(2); }
    *slave_out = sl;
    return m;
}

static void q(const char *what, int fd) {
    int v = -7777;
    errno = 0;
    int r = ioctl(fd, FIONREAD, &v);
    if (r == 0) printf("%-44s -> 0   value=%d\n", what, v);
    else        printf("%-44s -> %d   errno=%d (%s)\n", what, r, errno, strerror(errno));
}

static void canon(int fd, int on) {
    struct termios t;
    tcgetattr(fd, &t);
    if (on) t.c_lflag |= ICANON;
    else    t.c_lflag &= ~ICANON;
    tcsetattr(fd, TCSANOW, &t);
}

int main(void) {
    int sl, m;
    char b[8];

    /* canonical: partial line */
    m = fresh(&sl);
    canon(sl, 1);
    write(m, "hi", 2);
    usleep(30000);
    q("canonical, 'hi' no newline (slave)", sl);
    (void)b;

    /* canonical: complete line */
    m = fresh(&sl);
    canon(sl, 1);
    write(m, "hi\n", 3);
    usleep(30000);
    q("canonical, 'hi\\n' (slave)", sl);

    /* canonical: two complete lines */
    m = fresh(&sl);
    canon(sl, 1);
    write(m, "ab\ncd\n", 6);
    usleep(30000);
    q("canonical, 'ab\\ncd\\n' (slave)", sl);

    /* raw: bytes */
    m = fresh(&sl);
    canon(sl, 0);
    write(m, "hello", 5);
    usleep(30000);
    q("raw, 'hello' (slave)", sl);

    /* raw: after a partial read */
    m = fresh(&sl);
    canon(sl, 0);
    write(m, "hello", 5);
    usleep(30000);
    if (read(sl, b, 2) == 2)
        q("raw, 5 sent, 2 read (slave)", sl);

    /* master's input queue: what the slave printed */
    m = fresh(&sl);
    canon(sl, 1);
    write(sl, "out", 3);
    usleep(30000);
    q("canonical, 3 output pending (master)", m);

    return 0;
}
