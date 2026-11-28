/* Measure Linux's own answers for times(2)/getrusage(2), so the migrated
 * t-times pins measurements rather than the no-std file's memory of them.
 * Build: cc -O0 -o .workbuddy/probe_times .workbuddy/probe_times.c
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <errno.h>
#include <string.h>
#include <time.h>
#include <sys/times.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

static void says(const char *what, long r) {
    if (r == -1) printf("%-56s -> -1 errno=%d\n", what, errno);
    else         printf("%-56s -> %ld\n", what, r);
}

static volatile unsigned long sink;
static void burn(void) {
    unsigned long a = 1;
    for (unsigned long i = 0; i < 200000; i++) { a = a * 31 + i; }
    sink = a;
}

int main(void) {
    long hz = sysconf(_SC_CLK_TCK);
    printf("USER_HZ=%ld sizeof(struct tms)=%zu sizeof(struct rusage)=%zu\n",
           hz, sizeof(struct tms), sizeof(struct rusage));
    printf("RUSAGE_SELF=%d RUSAGE_CHILDREN=%d\n\n", RUSAGE_SELF, RUSAGE_CHILDREN);

    struct tms t0;
    memset(&t0, 0xAA, sizeof t0);
    errno = 0; long e0 = times(&t0);
    says("times(&t0) first", e0);
    printf("   utime=%ld stime=%ld cutime=%ld cstime=%ld\n",
           (long)t0.tms_utime, (long)t0.tms_stime, (long)t0.tms_cutime, (long)t0.tms_cstime);

    for (int i = 0; i < 200; i++) burn();
    struct tms t1;
    memset(&t1, 0xAA, sizeof t1);
    errno = 0; long e1 = times(&t1);
    says("times(&t1) after a user spin", e1);
    printf("   utime=%ld stime=%ld  (delta u=%ld s=%ld)\n",
           (long)t1.tms_utime, (long)t1.tms_stime,
           (long)(t1.tms_utime - t0.tms_utime), (long)(t1.tms_stime - t0.tms_stime));

    errno = 0; says("times(NULL)", times(NULL));

    printf("\n== getrusage(SELF) ==\n");
    struct rusage r0;
    memset(&r0, 0xAA, sizeof r0);
    errno = 0; says("getrusage(RUSAGE_SELF)", getrusage(RUSAGE_SELF, &r0));
    printf("   ru_utime=%ld.%06ld ru_stime=%ld.%06ld maxrss=%ld\n",
           (long)r0.ru_utime.tv_sec, (long)r0.ru_utime.tv_usec,
           (long)r0.ru_stime.tv_sec, (long)r0.ru_stime.tv_usec, (long)r0.ru_maxrss);

    printf("\n== getrusage(CHILDREN) with no children waited ==\n");
    struct rusage rc;
    memset(&rc, 0xAA, sizeof rc);
    errno = 0; says("getrusage(RUSAGE_CHILDREN)", getrusage(RUSAGE_CHILDREN, &rc));
    unsigned char *raw = (unsigned char *)&rc;
    int all_zero = 1, first_nonzero = -1;
    for (size_t i = 0; i < sizeof rc; i++) {
        if (raw[i] != 0) { all_zero = 0; if (first_nonzero < 0) first_nonzero = (int)i; }
    }
    printf("   whole struct zeroed=%d first_nonzero_byte=%d\n", all_zero, first_nonzero);
    printf("   ru_utime=%ld.%06ld ru_stime=%ld.%06ld\n",
           (long)rc.ru_utime.tv_sec, (long)rc.ru_utime.tv_usec,
           (long)rc.ru_stime.tv_sec, (long)rc.ru_stime.tv_usec);

    printf("\n== an unknown who ==\n");
    errno = 0; says("getrusage(7)", getrusage(7, &rc));
    errno = 0; says("getrusage(-2)", getrusage(-2, &rc));

    printf("\n== a reaped child's CPU ==\n");
    pid_t p = fork();
    if (p == 0) {
        for (int i = 0; i < 400; i++) burn();
        _exit(0);
    }
    int st = 0;
    waitpid(p, &st, 0);
    struct rusage rc2;
    memset(&rc2, 0xAA, sizeof rc2);
    errno = 0; says("getrusage(RUSAGE_CHILDREN) after a reap", getrusage(RUSAGE_CHILDREN, &rc2));
    printf("   ru_utime=%ld.%06ld\n", (long)rc2.ru_utime.tv_sec, (long)rc2.ru_utime.tv_usec);
    struct tms t2;
    times(&t2);
    printf("   times() cutime=%ld\n", (long)t2.tms_cutime);
    return 0;
}
