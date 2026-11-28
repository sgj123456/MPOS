/* Host probe: exactly which clocks a time namespace offsets.
 *
 * Parent unshares, sets the offsets, forks, and both read every clock at as
 * close to the same instant as they can. The difference is the answer.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef CLONE_NEWTIME
#define CLONE_NEWTIME 0x80
#endif

static void show(const char *who, double *out) {
    struct timespec ts;
    int ids[] = {CLOCK_REALTIME, CLOCK_MONOTONIC, CLOCK_PROCESS_CPUTIME_ID,
                 CLOCK_THREAD_CPUTIME_ID, CLOCK_MONOTONIC_RAW, CLOCK_MONOTONIC_COARSE,
                 CLOCK_BOOTTIME, CLOCK_REALTIME_COARSE, CLOCK_TAI};
    const char *names[] = {"REALTIME", "MONOTONIC", "PROCESS_CPUTIME", "THREAD_CPUTIME",
                           "MONOTONIC_RAW", "MONOTONIC_COARSE", "BOOTTIME", "REALTIME_COARSE",
                           "TAI"};
    printf("%-7s", who);
    for (int i = 0; i < 9; i++) {
        if (clock_gettime(ids[i], &ts) != 0) {
            printf("  %s=err", names[i]);
            continue;
        }
        double v = (double)ts.tv_sec + (double)ts.tv_nsec / 1e9;
        out[i] = v;
        printf("  %s=%.6f", names[i], v);
    }
    printf("\n");
}

int main(void) {
    double p[9], c[9];
    if (unshare(CLONE_NEWTIME) != 0) {
        printf("unshare: %s\n", strerror(errno));
        return 1;
    }
    int fd = open("/proc/self/timens_offsets", O_WRONLY);
    if (fd < 0) {
        printf("open: %s\n", strerror(errno));
        return 1;
    }
    const char *set = "monotonic 100000 0\nboottime 200000 0\n";
    if (write(fd, set, strlen(set)) < 0) {
        printf("write: %s\n", strerror(errno));
        return 1;
    }
    close(fd);
    /* What the file says now, and what the child will see in it. */
    {
        int r = open("/proc/self/timens_offsets", O_RDONLY);
        char b[256];
        ssize_t n = read(r, b, sizeof b - 1);
        if (n < 0) n = 0;
        b[n] = 0;
        printf("parent file after write: [%s]\n", b);
        close(r);
    }
    /* Probe 1 wrote twice and its child was offset; this one writes once and
     * its child was not. Is the second write what makes it stick? */
    {
        int w2 = open("/proc/self/timens_offsets", O_WRONLY);
        ssize_t n2 = write(w2, "monotonic 7 0\n", 14);
        printf("second write: %zd %s\n", n2, n2 < 0 ? strerror(errno) : "");
        close(w2);
    }

    int up[2];
    pipe(up);
    /* Probe 1 had several syscalls between the last write and the fork and its
     * child *was* offset; this one forks immediately and its child was not. If
     * a pause here changes the answer, the commit is not synchronous with the
     * write. */
    usleep(100000);
    fflush(stdout);
    pid_t kid = fork();
    if (kid == 0) {
        close(up[0]);
        {
            char b[256];
            ssize_t n = readlink("/proc/self/ns/time", b, sizeof b - 1);
            if (n > 0) { b[n] = 0; printf("child ns/time -> %s\n", b); }
            n = readlink("/proc/self/ns/time_for_children", b, sizeof b - 1);
            if (n > 0) { b[n] = 0; printf("child ns/time_for_children -> %s\n", b); }
        }
        {
            int r = open("/proc/self/timens_offsets", O_RDONLY);
            char b[256];
            ssize_t n = read(r, b, sizeof b - 1);
            if (n < 0) n = 0;
            b[n] = 0;
            printf("child offsets file: [%s]\n", b);
            close(r);
        }
        show("child", c);
        size_t off = 0;
        char buf[sizeof(double) * 9];
        memcpy(buf, c, sizeof buf);
        while (off < sizeof buf) {
            ssize_t w = write(up[1], buf + off, sizeof buf - off);
            if (w <= 0) break;
            off += (size_t)w;
        }
        close(up[1]);
        fflush(stdout);
        _exit(0);
    }
    close(up[1]);
    show("parent", p);
    double cbuf[9] = {0};
    size_t off = 0;
    while (off < sizeof cbuf) {
        ssize_t n = read(up[0], ((char *)cbuf) + off, sizeof cbuf - off);
        if (n <= 0) break;
        off += (size_t)n;
    }
    close(up[0]);
    waitpid(kid, NULL, 0);
    show("child", cbuf);

    const char *names[] = {"REALTIME", "MONOTONIC", "PROCESS_CPUTIME", "THREAD_CPUTIME",
                           "MONOTONIC_RAW", "MONOTONIC_COARSE", "BOOTTIME", "REALTIME_COARSE",
                           "TAI"};
    printf("\nchild - parent (the offset each clock got):\n");
    for (int i = 0; i < 9; i++) {
        if (cbuf[i] == 0 && p[i] == 0) continue;
        double d = cbuf[i] - p[i];
        printf("  %-16s %+.6f%s\n", names[i], d,
               (d > 99999.0 && d < 100001.0) ? "   <- monotonic offset"
               : (d > 199999.0 && d < 200001.0) ? "   <- boottime offset"
               : (d > -0.5 && d < 0.5) ? "   <- unchanged" : "");
    }
    return 0;
}
