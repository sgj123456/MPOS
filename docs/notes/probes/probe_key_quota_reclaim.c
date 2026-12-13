// probe_key_quota_reclaim.c - whether Linux gives a key's quota back.
//
// Run as root: each phase needs a fresh uid (a `key_user` row must start at 0)
// and `setuid`. The unprivileged quota is 200 keys / 20 000 bytes.
//
// A. create+unlink 5000 keys in a loop on a fresh uid. If unlink drops the last
//    reference (the key GC), the loop passes the 200-key ceiling.
// B. fill a fresh uid's quota, invalidate every key made, then retry a small
//    add for up to two seconds. Linux's invalidate schedules the key's
//    destruction; the question is whether the quota comes back while the
//    program is still running.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define KEY_SPEC_PROCESS_KEYRING -2
#define KEYCTL_INVALIDATE 21
#define KEYCTL_UNLINK 9

static long keyctl(int op, unsigned long a2, unsigned long a3, unsigned long a4,
                   unsigned long a5) {
    return syscall(SYS_keyctl, op, a2, a3, a4, a5);
}

static long add_key(const char *type, const char *desc, const void *payload,
                    size_t plen, int ring) {
    return syscall(SYS_add_key, type, desc, payload, plen, ring);
}

static double now_s(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + (double)ts.tv_nsec / 1e9;
}

static void expect_uid(unsigned long uid) {
    if (setgid(uid) != 0 || setuid(uid) != 0) {
        fprintf(stderr, "setuid %lu: %s\n", uid, strerror(errno));
        exit(2);
    }
}

// A borrowed from the earlier probe: a serial list the process itself owns.
#define MAX_SERIALS 512
struct serials {
    long v[MAX_SERIALS];
    int n;
};

static void report(const char *tag, struct serials *s) {
    printf("%s: made %d", tag, s->n);
    if (s->n > 0) {
        printf(", first=%ld last=%ld", s->v[0], s->v[s->n - 1]);
    }
    printf("\n");
}

static void phase_unlink_loop(void) {
    long ring = keyctl(0, KEY_SPEC_PROCESS_KEYRING, 1, 0, 0);
    printf("A process ring=%ld\n", ring);
    long made = 0;
    int stop_errno = 0;
    long stopped = -1;
    for (long i = 0; i < 5000; i++) {
        char desc[32];
        snprintf(desc, sizeof desc, "loop-%ld", i);
        long serial = add_key("user", desc, "x", 1, KEY_SPEC_PROCESS_KEYRING);
        if (serial < 0) {
            stopped = i;
            stop_errno = errno;
            break;
        }
        if (keyctl(KEYCTL_UNLINK, serial, KEY_SPEC_PROCESS_KEYRING, 0, 0) != 0) {
            printf("A unlink %ld errno=%d\n", serial, errno);
            break;
        }
        made++;
    }
    printf("A add+unlink loop=%ld stopped=%ld errno=%d\n", made, stopped, stop_errno);
}

static void phase_invalidate(void) {
    struct serials made = {.n = 0};
    long ring = keyctl(0, KEY_SPEC_PROCESS_KEYRING, 1, 0, 0);
    printf("B process ring=%ld\n", ring);
    int fill_errno = 0;
    for (int i = 0; i < 300; i++) {
        char desc[32];
        snprintf(desc, sizeof desc, "fill-%d", i);
        long serial = add_key("user", desc, "x", 1, KEY_SPEC_PROCESS_KEYRING);
        if (serial < 0) {
            fill_errno = errno;
            break;
        }
        if (made.n < MAX_SERIALS) {
            made.v[made.n++] = serial;
        }
    }
    report("B filled", &made);
    printf("B fill errno=%d\n", fill_errno);
    int invalidated = 0;
    for (int i = 0; i < made.n; i++) {
        if (keyctl(KEYCTL_INVALIDATE, made.v[i], 0, 0, 0) == 0) {
            invalidated++;
        }
    }
    printf("B invalidated %d of %d\n", invalidated, made.n);
    double start = now_s();
    long retry = -1;
    int retry_errno = 0;
    for (int i = 0; i < 200; i++) {
        char desc[32];
        snprintf(desc, sizeof desc, "after-%d", i);
        long serial = add_key("user", desc, "y", 1, KEY_SPEC_PROCESS_KEYRING);
        if (serial >= 0) {
            retry = i;
            break;
        }
        retry_errno = errno;
        struct timespec ts = {.tv_sec = 0, .tv_nsec = 10 * 1000 * 1000};
        nanosleep(&ts, NULL);
    }
    printf("B first add after invalidate: attempt=%ld errno=%d after=%.3fs\n",
           retry, retry_errno, now_s() - start);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    pid_t a = fork();
    if (a == 0) {
        expect_uid(54323);
        phase_unlink_loop();
        _exit(0);
    }
    waitpid(a, NULL, 0);
    pid_t b = fork();
    if (b == 0) {
        expect_uid(54324);
        phase_invalidate();
        _exit(0);
    }
    waitpid(b, NULL, 0);
    return 0;
}
