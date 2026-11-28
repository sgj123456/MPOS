// probe_inotify_modify.c - what a kernel copy's write reports on real Linux.
//
// The write half of probe_inotify_access.c: a copy *out of* a file is a read
// of the source (already measured); a copy *into* a file is a write of the
// destination, and the question here is whether a watcher on the destination
// hears IN_MODIFY - and whether a copy cut into several 4096-byte chunks
// reports one record or one per chunk.
//
// One scenario per forked child, each with its own queue. Prints one line per
// event.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *bit_name(unsigned m) {
    switch (m) {
    case IN_ACCESS: return "ACCESS";
    case IN_MODIFY: return "MODIFY";
    case IN_ATTRIB: return "ATTRIB";
    case IN_CLOSE_WRITE: return "CLOSE_WRITE";
    case IN_CLOSE_NOWRITE: return "CLOSE_NOWRITE";
    case IN_OPEN: return "OPEN";
    default: return "?";
    }
}

static void drain(const char *scen, const char *op, int fd) {
    char buf[8192];
    for (;;) {
        ssize_t n = read(fd, buf, sizeof buf);
        if (n <= 0) return;
        for (ssize_t i = 0; i < n;) {
            struct inotify_event *e = (struct inotify_event *)(buf + i);
            printf("%s %s mask=0x%08x %s name='%s'\n", scen, op, e->mask,
                   bit_name(e->mask), e->len ? e->name : "");
            i += sizeof(struct inotify_event) + e->len;
        }
    }
}

// Count the records so far, draining; used to compare per-call vs per-chunk.
static int count(const char *scen, const char *op, int fd, uint32_t want) {
    char buf[65536];
    int n = 0;
    ssize_t r;
    while ((r = read(fd, buf, sizeof buf)) > 0) {
        for (ssize_t i = 0; i < r;) {
            struct inotify_event *e = (struct inotify_event *)(buf + i);
            if (e->mask & want) n++;
            printf("%s %s mask=0x%08x %s\n", scen, op, e->mask, bit_name(e->mask));
            i += sizeof(struct inotify_event) + e->len;
        }
    }
    printf("%s %s %s-records=%d\n", scen, op, bit_name(want), n);
    return n;
}

static void make_file(char *path, size_t n) {
    strcpy(path, "/tmp/inotm-XXXXXX");
    int d = mkstemp(path);
    if (d < 0) { perror("mkstemp"); exit(2); }
    char *p = malloc(n);
    memset(p, 'A', n);
    if (write(d, p, n) != (ssize_t)n) { perror("write"); exit(2); }
    free(p);
    close(d);
}

// N: copy_file_range source->dst, watch the *destination*.
static void scen_n(size_t bytes) {
    char src[256], dst[256];
    make_file(src, bytes);
    strcpy(dst, "/tmp/inotm-dst-XXXXXX");
    int d = mkstemp(dst);
    int q = inotify_init1(IN_NONBLOCK);
    inotify_add_watch(q, dst, IN_ALL_EVENTS);
    int s = open(src, O_RDONLY);
    off_t oi = 0, oo = 0;
    ssize_t c = copy_file_range(s, &oi, d, &oo, bytes, 0);
    printf("N bytes=%zu copy_file_range=%zd errno=%d\n", bytes, c, errno);
    count("N", "after", q, IN_MODIFY);
    close(s); close(d); unlink(src); unlink(dst);
}

// O: sendfile out=file (a real file destination), watch the destination.
static void scen_o(size_t bytes) {
    char src[256], dst[256];
    make_file(src, bytes);
    strcpy(dst, "/tmp/inotm-dst-XXXXXX");
    int d = mkstemp(dst);
    int q = inotify_init1(IN_NONBLOCK);
    inotify_add_watch(q, dst, IN_ALL_EVENTS);
    int s = open(src, O_RDONLY);
    ssize_t r = sendfile(d, s, NULL, bytes);
    printf("O bytes=%zu sendfile=%zd errno=%d\n", bytes, r, errno);
    count("O", "after", q, IN_MODIFY);
    close(s); close(d); unlink(src); unlink(dst);
}

// P: splice pipe->file, watch the destination file.
static void scen_p(size_t bytes) {
    char dst[256];
    strcpy(dst, "/tmp/inotm-dst-XXXXXX");
    int d = mkstemp(dst);
    int q = inotify_init1(IN_NONBLOCK);
    inotify_add_watch(q, dst, IN_ALL_EVENTS);
    int p[2]; pipe(p);
    char *p2 = malloc(bytes);
    memset(p2, 'B', bytes);
    write(p[1], p2, bytes);
    free(p2);
    loff_t off = 0;
    ssize_t s = splice(p[0], NULL, d, &off, bytes, 0);
    printf("P bytes=%zu splice=%zd errno=%d\n", bytes, s, errno);
    count("P", "after", q, IN_MODIFY);
    close(p[0]); close(p[1]); close(d); unlink(dst);
}

// Q: control - the *source* of copy_file_range gets no IN_MODIFY.
static void scen_q(void) {
    char src[256], dst[256];
    make_file(src, 64);
    strcpy(dst, "/tmp/inotm-dst-XXXXXX");
    int d = mkstemp(dst);
    int q = inotify_init1(IN_NONBLOCK);
    inotify_add_watch(q, src, IN_ALL_EVENTS);
    int s = open(src, O_RDONLY);
    off_t oi = 0, oo = 0;
    copy_file_range(s, &oi, d, &oo, 64, 0);
    count("Q", "source-after", q, IN_MODIFY);
    close(s); close(d); unlink(src); unlink(dst);
}

// R: writev with two iovecs to a watched file - one record or two?
static void scen_r(void) {
    char dst[256];
    strcpy(dst, "/tmp/inotm-dst-XXXXXX");
    int d = mkstemp(dst);
    int q = inotify_init1(IN_NONBLOCK);
    inotify_add_watch(q, dst, IN_ALL_EVENTS);
    char a[8], b[8];
    struct iovec iov[2] = {{a, 8}, {b, 8}};
    ssize_t n = writev(d, iov, 2);
    printf("R writev=%zd\n", n);
    count("R", "after", q, IN_MODIFY);
    close(d); unlink(dst);
}

// S: pwritev with two iovecs at offset 0.
static void scen_s(void) {
    char dst[256];
    strcpy(dst, "/tmp/inotm-dst-XXXXXX");
    int d = mkstemp(dst);
    int q = inotify_init1(IN_NONBLOCK);
    inotify_add_watch(q, dst, IN_ALL_EVENTS);
    char a[8], b[8];
    struct iovec iov[2] = {{a, 8}, {b, 8}};
    ssize_t n = pwritev(d, iov, 2, 0);
    printf("S pwritev=%zd\n", n);
    count("S", "after", q, IN_MODIFY);
    close(d); unlink(dst);
}

// T: pwritev2 with two iovecs at offset 0, flags 0.
static void scen_t(void) {
    char dst[256];
    strcpy(dst, "/tmp/inotm-dst-XXXXXX");
    int d = mkstemp(dst);
    int q = inotify_init1(IN_NONBLOCK);
    inotify_add_watch(q, dst, IN_ALL_EVENTS);
    char a[8], b[8];
    struct iovec iov[2] = {{a, 8}, {b, 8}};
    ssize_t n = pwritev2(d, iov, 2, 0, 0);
    printf("T pwritev2=%zd\n", n);
    count("T", "after", q, IN_MODIFY);
    close(d); unlink(dst);
}

// U: control - a plain write is one record.
static void scen_u(void) {
    char dst[256];
    strcpy(dst, "/tmp/inotm-dst-XXXXXX");
    int d = mkstemp(dst);
    int q = inotify_init1(IN_NONBLOCK);
    inotify_add_watch(q, dst, IN_ALL_EVENTS);
    ssize_t n = write(d, "hello", 5);
    printf("U write=%zd\n", n);
    count("U", "after", q, IN_MODIFY);
    close(d); unlink(dst);
}

int main(void) {
    struct { const char *name; void (*fn)(void); } z[] = {
        {"N8",   (void (*)(void))0},
        {"N9k",  (void (*)(void))0},
    };
    (void)z;
    // Small and multi-chunk copies for each door.
    struct { const char *name; void (*fn)(size_t); size_t n; } big[] = {
        {"N", scen_n, 8},   {"N", scen_n, 10000},
        {"O", scen_o, 8},   {"O", scen_o, 10000},
        {"P", scen_p, 8},   {"P", scen_p, 10000},
    };
    for (size_t i = 0; i < sizeof big / sizeof big[0]; i++) {
        pid_t pid = fork();
        if (pid == 0) { big[i].fn(big[i].n); fflush(stdout); _exit(0); }
        int st; waitpid(pid, &st, 0); fflush(stdout);
    }
    pid_t pid = fork();
    if (pid == 0) { scen_q(); fflush(stdout); _exit(0); }
    int st; waitpid(pid, &st, 0); fflush(stdout);
    struct { const char *name; void (*fn)(void); } v[] = {
        {"R", scen_r}, {"S", scen_s}, {"T", scen_t}, {"U", scen_u},
    };
    for (size_t i = 0; i < sizeof v / sizeof v[0]; i++) {
        pid_t p = fork();
        if (p == 0) { v[i].fn(); fflush(stdout); _exit(0); }
        waitpid(p, &st, 0); fflush(stdout);
    }
    return 0;
}
