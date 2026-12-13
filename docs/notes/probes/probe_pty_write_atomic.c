// probe_pty_write_atomic.c - is one write to a pty master ever seen split by a
// reader on another CPU?
//
// A terminal write is expected to land as one buffer, not byte by byte: a
// program that writes "xyz" and a reader with VMIN=0 (take whatever is there)
// must not see "xy" and then "z". Linux's `n_tty_receive_buf` holds the tty
// lock across the write's bytes, so the reader cannot run in the middle of one
// write. This probe makes the two sides two threads on different CPUs, writes a
// known three-byte pattern many times, and reports the first short read.
//
// Build: cc -O2 -pthread -o probe_pty_write_atomic probe_pty_write_atomic.c
// Run:   ./probe_pty_write_atomic

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <termios.h>
#include <unistd.h>

static int master = -1;
static int slave = -1;
static volatile int stop = 0;
static long reads_seen = 0;
static long short_reads = 0;
static int first_short = -1;

static void *writer(void *unused) {
    (void)unused;
    for (long i = 0; i < 200000 && !stop; i++) {
        ssize_t n = write(master, "xyz", 3);
        if (n != 3) {
            printf("writer: write answered %zd errno=%d\n", n, errno);
            break;
        }
    }
    stop = 1;
    return NULL;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    char name[64];
    master = posix_openpt(O_RDWR | O_NOCTTY);
    if (master < 0 || grantpt(master) != 0 || unlockpt(master) != 0 ||
        ptsname_r(master, name, sizeof name) != 0) {
        printf("pty open failed errno=%d\n", errno);
        return 1;
    }
    slave = open(name, O_RDWR | O_NOCTTY);
    if (slave < 0) {
        printf("slave open failed errno=%d\n", errno);
        return 1;
    }
    struct termios tio;
    if (tcgetattr(slave, &tio) != 0) {
        printf("tcgetattr failed errno=%d\n", errno);
        return 1;
    }
    // Non-canonical with VMIN=0/VTIME=1: return whatever is there as soon as
    // it is there (canonical mode ignores both and waits for a line).
    tio.c_lflag &= ~ICANON;
    tio.c_cc[VMIN] = 0;
    tio.c_cc[VTIME] = 1;
    if (tcsetattr(slave, TCSANOW, &tio) != 0) {
        printf("tcsetattr failed errno=%d\n", errno);
        return 1;
    }

    pthread_t thread;
    if (pthread_create(&thread, NULL, writer, NULL) != 0) {
        printf("pthread_create failed\n");
        return 1;
    }
    long expected = 0;
    for (;;) {
        char buf[3];
        ssize_t n = read(slave, buf, sizeof buf);
        if (n < 0) {
            if (errno == EINTR)
                continue;
            printf("reader: read answered %zd errno=%d\n", n, errno);
            break;
        }
        if (n == 0) {
            if (stop)
                break;
            continue;
        }
        reads_seen++;
        if (n != 3 || memcmp(buf, "xyz", 3) != 0) {
            if (first_short < 0) {
                first_short = (int)n;
                printf("first split read at read %ld: n=%zd bytes=[%.*s]\n",
                       reads_seen, n, (int)n, buf);
            }
            short_reads++;
        }
        expected += n;
    }
    stop = 1;
    pthread_join(thread, NULL);
    printf("reads %ld bytes %ld short %ld first %d\n", reads_seen, expected,
           short_reads, first_short);
    close(slave);
    close(master);
    return 0;
}
