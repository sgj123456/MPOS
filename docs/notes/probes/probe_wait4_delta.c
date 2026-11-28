// The bound on "delta RUSAGE_CHILDREN minus the wait4 record": each side is an
// independent ns -> usec truncation, so the difference is a carry, not zero.
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <sys/resource.h>
#include <sys/time.h>
#include <unistd.h>
#include <time.h>

static long us(const struct timeval *tv) { return tv->tv_sec * 1000000L + tv->tv_usec; }
static long cpu_us(const struct rusage *r) { return us(&r->ru_utime) + us(&r->ru_stime); }
static long now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1000000000L + ts.tv_nsec;
}

int main(int argc, char **argv) {
    long ms = argc > 1 ? atol(argv[1]) : 150;
    long best = 0, worst = 0;
    for (int n = 0; n < 200; n++) {
        struct rusage before, after, ru;
        getrusage(RUSAGE_CHILDREN, &before);
        pid_t p = fork();
        if (p == 0) {
            long s = now_ns();
            volatile unsigned long acc = 0;
            while (now_ns() - s < ms * 1000000L) acc = acc * 31 + 7;
            _exit(0);
        }
        int st;
        wait4(p, &st, 0, &ru);
        getrusage(RUSAGE_CHILDREN, &after);
        long d = cpu_us(&after) - cpu_us(&before) - cpu_us(&ru);
        if (n == 0 || d < best) best = d;
        if (n == 0 || d > worst) worst = d;
    }
    printf("200 runs, delta-rusage in [%ld, %ld] usec\n", best, worst);
    return 0;
}
