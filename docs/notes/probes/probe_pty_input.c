/*
 * A pty's input queue, measured against a real Linux tty.
 *
 * Why: `PtyMaster::write_at` fed the slave's line discipline byte by byte with
 * no bound, so a program that wrote to a pty master it never read could grow
 * the kernel heap until the global allocator stopped the machine
 * (`docs/notes/` §8.0). The kernel now holds a ceiling; this probe is where
 * Linux's ceiling came from.
 *
 *   raw        one-byte non-blocking writes stop at 20480 with EAGAIN; the
 *              slave drains exactly 20480 and the next write is accepted.
 *   canonical  no stop by 16 MiB: a canonical line grows under memory
 *              pressure rather than at a fixed tty buffer. This kernel caps it
 *              at 64 KiB instead, because its allocator answers pressure by
 *              ending the machine; that divergence is named in §8.0.
 *
 * Build: cc -O2 -o probe_pty_input probe_pty_input.c
 * Run:   ./probe_pty_input
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <termios.h>
#include <unistd.h>

static void run(int raw) {
    int m = posix_openpt(O_RDWR | O_NOCTTY);
    grantpt(m);
    unlockpt(m);
    int s = open(ptsname(m), O_RDWR | O_NOCTTY);
    struct termios tio;
    tcgetattr(s, &tio);
    if (raw) {
        cfmakeraw(&tio);
    } else {
        tio.c_lflag |= ICANON;
    }
    tcsetattr(s, TCSANOW, &tio);
    fcntl(m, F_SETFL, fcntl(m, F_GETFL) | O_NONBLOCK);
    fcntl(s, F_SETFL, fcntl(s, F_GETFL) | O_NONBLOCK);
    long wrote = 0;
    for (;;) {
        ssize_t n = write(m, "x", 1);
        if (n < 0) {
            printf("%s write stop total=%ld errno=%d\n", raw ? "raw" : "canon", wrote, errno);
            break;
        }
        wrote += n;
        if (wrote > (16L << 20)) {
            printf("%s no stop by %ld\n", raw ? "raw" : "canon", wrote);
            break;
        }
    }
    char rb[4096];
    long drained = 0;
    for (;;) {
        ssize_t n = read(s, rb, sizeof rb);
        if (n <= 0) {
            printf("drain stop total=%ld n=%zd errno=%d\n", drained, n, errno);
            break;
        }
        drained += n;
    }
    ssize_t again = write(m, "y", 1);
    printf("after drain write=%zd errno=%d\n", again, errno);
    close(s);
    close(m);
}

int main(void) {
    run(1);
    run(0);
    return 0;
}
