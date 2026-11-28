// probe_inotify_access.c - what a read of a watched file reports on real Linux.
//
// One scenario per leaf: each forked into its own child so a watch left behind by
// the previous one cannot be read as this one's answer, and each with its own
// inotify instance (the queue is per-descriptor, but the registry is global).
//
// Prints one line per event: "scenario op mask=0x.... name='...'".
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/mman.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <sys/types.h>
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
    case IN_MOVED_FROM: return "MOVED_FROM";
    case IN_MOVED_TO: return "MOVED_TO";
    case IN_CREATE: return "CREATE";
    case IN_DELETE: return "DELETE";
    case IN_DELETE_SELF: return "DELETE_SELF";
    case IN_MOVE_SELF: return "MOVE_SELF";
    case IN_IGNORED: return "IGNORED";
    default: return "?";
    }
}

// Drain an instance's queue, printing every record. Reads non-blocking.
static void drain(const char *scen, const char *op, int fd) {
    char buf[8192];
    for (;;) {
        ssize_t n = read(fd, buf, sizeof buf);
        if (n <= 0) {
            if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) return;
            if (n < 0) { printf("%s %s read=%s\n", scen, op, strerror(errno)); }
            return;
        }
        for (ssize_t i = 0; i < n;) {
            struct inotify_event *e = (struct inotify_event *)(buf + i);
            printf("%s %s mask=0x%08x %s name='%s'\n", scen, op, e->mask,
                   bit_name(e->mask), e->len ? e->name : "");
            i += sizeof(struct inotify_event) + e->len;
        }
    }
}

static int g_fd;         // inotify instance
static int g_file;       // watched file fd
static char g_path[256];

static void watch(const char *scen, const char *path, uint32_t mask) {
    g_fd = inotify_init1(IN_NONBLOCK);
    if (g_fd < 0) { perror("inotify_init1"); exit(2); }
    int wd = inotify_add_watch(g_fd, path, mask);
    if (wd < 0) { printf("%s add_watch=%s\n", scen, strerror(errno)); exit(2); }
}

static void make_file(char *path, size_t n) {
    strcpy(path, "/tmp/inot-watch-XXXXXX");
    int d = mkstemp(path);
    if (d < 0) { perror("mkstemp"); exit(2); }
    char *p = calloc(1, n);
    memset(p, 'A', n);
    if (write(d, p, n) != (ssize_t)n) { perror("write"); exit(2); }
    free(p);
    close(d);
}

// Scenario A: IN_ACCESS alone; read 4, read 4, read at EOF, zero-length read.
static void scen_a(void) {
    make_file(g_path, 8);
    watch("A", g_path, IN_ACCESS);
    g_file = open(g_path, O_RDONLY);
    drain("A", "after-open", g_fd);
    char b[16];
    ssize_t r;
    r = read(g_file, b, 4); printf("A read4=%zd\n", r); drain("A", "read4", g_fd);
    r = read(g_file, b, 4); printf("A read4b=%zd\n", r); drain("A", "read4b", g_fd);
    r = read(g_file, b, 4); printf("A read-eof=%zd\n", r); drain("A", "read-eof", g_fd);
    r = read(g_file, b, 0); printf("A read0=%zd\n", r); drain("A", "read0", g_fd);
    lseek(g_file, 0, SEEK_SET);
    r = pread(g_file, b, 3, 0); printf("A pread=%zd\n", r); drain("A", "pread", g_fd);
    close(g_file);
    drain("A", "close", g_fd);
    unlink(g_path);
}

// Scenario B: the whole life with OPEN/ACCESS/CLOSE_NOWRITE all wanted.
static void scen_b(void) {
    make_file(g_path, 8);
    watch("B", g_path, IN_ACCESS | IN_OPEN | IN_CLOSE_NOWRITE);
    g_file = open(g_path, O_RDONLY);
    drain("B", "after-open", g_fd);
    char b[16];
    printf("B read=%zd\n", read(g_file, b, 8));
    drain("B", "after-read", g_fd);
    close(g_file);
    drain("B", "after-close", g_fd);
    unlink(g_path);
}

// Scenario C: IN_ALL_EVENTS; the read is the only op after the watch.
static void scen_c(void) {
    make_file(g_path, 8);
    watch("C", g_path, IN_ALL_EVENTS);
    g_file = open(g_path, O_RDONLY);
    drain("C", "after-open", g_fd);
    char b[16];
    printf("C read=%zd\n", read(g_file, b, 2));
    drain("C", "after-read", g_fd);
    close(g_file);
    drain("C", "after-close", g_fd);
    unlink(g_path);
}

// Scenario D: mmap the whole file and touch one page; is that IN_ACCESS?
static void scen_d(void) {
    make_file(g_path, 4096);
    watch("D", g_path, IN_ALL_EVENTS);
    g_file = open(g_path, O_RDONLY);
    drain("D", "after-open", g_fd);
    char *m = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, g_file, 0);
    if (m == MAP_FAILED) { perror("mmap"); exit(2); }
    volatile char c = m[0]; (void)c;
    printf("D touched=%c\n", c);
    drain("D", "after-touch", g_fd);
    c = m[2048]; (void)c;
    drain("D", "after-touch2", g_fd);
    munmap(m, 4096);
    close(g_file);
    drain("D", "after-close", g_fd);
    unlink(g_path);
}

// Scenario E: read via the readv door and via sendfile's source.
static void scen_e(void) {
    make_file(g_path, 64);
    watch("E", g_path, IN_ALL_EVENTS);
    g_file = open(g_path, O_RDONLY);
    drain("E", "after-open", g_fd);
    char b[16]; struct iovec iov = { b, 8 };
    printf("E readv=%zd\n", readv(g_file, &iov, 1));
    drain("E", "after-readv", g_fd);
    // sendfile's source question: copy 8 bytes to a pipe.
    int p[2]; pipe(p);
    lseek(g_file, 0, SEEK_SET);
    ssize_t sf = sendfile(p[1], g_file, NULL, 8);
    printf("E sendfile=%zd\n", sf);
    drain("E", "after-sendfile", g_fd);
    close(p[0]); close(p[1]);
    close(g_file);
    drain("E", "after-close", g_fd);
    unlink(g_path);
}

// Scenario F: does a read of an unwatched *second* open of the same file still
// report? (One inode, two descriptions.)
static void scen_f(void) {
    make_file(g_path, 8);
    watch("F", g_path, IN_ACCESS);
    int a = open(g_path, O_RDONLY);
    int b = open(g_path, O_RDONLY);
    drain("F", "after-open", g_fd);
    char x[8];
    printf("F read-a=%zd\n", read(a, x, 4));
    drain("F", "read-a", g_fd);
    printf("F read-b=%zd\n", read(b, x, 4));
    drain("F", "read-b", g_fd);
    close(a); close(b);
    unlink(g_path);
}

// Scenario G: O_WRONLY cannot read; control that the refusal emits nothing.
static void scen_g(void) {
    make_file(g_path, 8);
    watch("G", g_path, IN_ACCESS);
    int w = open(g_path, O_WRONLY);
    char x[8];
    ssize_t r = read(w, x, 4);
    printf("G read-on-writeonly=%zd errno=%d\n", r, errno);
    drain("G", "after-bad-read", g_fd);
    close(w);
    unlink(g_path);
}

// Scenario H: read a *directory* (EISDIR) - does that emit ACCESS?
static void scen_h(void) {
    char dir[] = "/tmp/inot-dir-XXXXXX";
    if (!mkdtemp(dir)) { perror("mkdtemp"); exit(2); }
    watch("H", dir, IN_ALL_EVENTS);
    int d = open(dir, O_RDONLY | O_DIRECTORY);
    drain("H", "after-open", g_fd);
    char x[64];
    ssize_t r = read(d, x, sizeof x);
    printf("H read-dir=%zd errno=%d\n", r, errno);
    drain("H", "after-bad-read", g_fd);
    close(d);
    rmdir(dir);
}

// Scenario I: sendfile with an explicit offset pointer (the other branch).
static void scen_i(void) {
    make_file(g_path, 64);
    watch("I", g_path, IN_ALL_EVENTS);
    g_file = open(g_path, O_RDONLY);
    drain("I", "after-open", g_fd);
    int p[2]; pipe(p);
    off_t off = 0;
    ssize_t sf = sendfile(p[1], g_file, &off, 8);
    printf("I sendfile-off=%zd off=%lld\n", sf, (long long)off);
    drain("I", "after-sendfile-off", g_fd);
    close(p[0]); close(p[1]);
    close(g_file);
    unlink(g_path);
}

// Scenario J: copy_file_range with the watched file as source.
static void scen_j(void) {
    make_file(g_path, 64);
    char dst[] = "/tmp/inot-cfr-dst-XXXXXX";
    int d = mkstemp(dst);
    watch("J", g_path, IN_ALL_EVENTS);
    g_file = open(g_path, O_RDONLY);
    drain("J", "after-open", g_fd);
    off_t oi = 0, oo = 0;
    ssize_t c = copy_file_range(g_file, &oi, d, &oo, 8, 0);
    printf("J copy_file_range=%zd errno=%d\n", c, errno);
    drain("J", "after-cfr", g_fd);
    close(g_file); close(d);
    unlink(dst); unlink(g_path);
}

// Scenario K: splice from the watched file into a pipe.
static void scen_k(void) {
    make_file(g_path, 64);
    watch("K", g_path, IN_ALL_EVENTS);
    g_file = open(g_path, O_RDONLY);
    drain("K", "after-open", g_fd);
    int p[2]; pipe(p);
    loff_t off = 0;
    ssize_t s = splice(g_file, &off, p[1], NULL, 8, 0);
    printf("K splice=%zd errno=%d\n", s, errno);
    drain("K", "after-splice", g_fd);
    close(p[0]); close(p[1]);
    close(g_file);
    unlink(g_path);
}

// Scenario L: readv with two iovecs, both filled - one event or two?
static void scen_l(void) {
    make_file(g_path, 64);
    watch("L", g_path, IN_ACCESS);
    g_file = open(g_path, O_RDONLY);
    drain("L", "after-open", g_fd);
    char a[8], b[8];
    struct iovec iov[2] = {{a, 8}, {b, 8}};
    ssize_t n = readv(g_file, iov, 2);
    printf("L readv2=%zd\n", n);
    int count = 0;
    char buf[8192];
    for (;;) {
        ssize_t r = read(g_fd, buf, sizeof buf);
        if (r <= 0) break;
        for (ssize_t i = 0; i < r;) {
            struct inotify_event *e = (struct inotify_event *)(buf + i);
            count++;
            printf("L after-readv mask=0x%08x %s\n", e->mask, bit_name(e->mask));
            i += sizeof(struct inotify_event) + e->len;
        }
    }
    printf("L access-records=%d\n", count);
    // preadv with two iovecs at offset 0.
    lseek(g_file, 0, SEEK_SET);
    off_t off = 0;
    struct iovec pv[2] = {{a, 8}, {b, 8}};
    n = preadv(g_file, pv, 2, off);
    printf("L preadv2=%zd\n", n);
    count = 0;
    for (;;) {
        ssize_t r = read(g_fd, buf, sizeof buf);
        if (r <= 0) break;
        for (ssize_t i = 0; i < r;) {
            struct inotify_event *e = (struct inotify_event *)(buf + i);
            count++;
            printf("L after-preadv mask=0x%08x %s\n", e->mask, bit_name(e->mask));
            i += sizeof(struct inotify_event) + e->len;
        }
    }
    printf("L preadv access-records=%d\n", count);
    close(g_file);
    unlink(g_path);
}

// Scenario M: splice from a pipe into the watched file - the file is written,
// so a watcher should hear MODIFY and no ACCESS.
static void scen_m(void) {
    make_file(g_path, 64);
    int w = open(g_path, O_WRONLY | O_TRUNC);
    watch("M", g_path, IN_ALL_EVENTS);
    drain("M", "after-watch", g_fd);
    int p[2]; pipe(p);
    write(p[1], "xxxxxxxx", 8);
    loff_t off = 0;
    ssize_t s = splice(p[0], NULL, w, &off, 8, 0);
    printf("M splice-pipe-to-file=%zd errno=%d\n", s, errno);
    drain("M", "after-splice", g_fd);
    close(p[0]); close(p[1]); close(w);
    unlink(g_path);
}

int main(void) {
    struct { const char *name; void (*fn)(void); } scens[] = {
        {"A", scen_a}, {"B", scen_b}, {"C", scen_c}, {"D", scen_d},
        {"E", scen_e}, {"F", scen_f}, {"G", scen_g}, {"H", scen_h},
        {"I", scen_i}, {"J", scen_j}, {"K", scen_k}, {"L", scen_l},
        {"M", scen_m},
    };
    for (size_t i = 0; i < sizeof scens / sizeof scens[0]; i++) {
        pid_t pid = fork();
        if (pid == 0) {
            scens[i].fn();
            fflush(stdout);
            _exit(0);
        }
        int st;
        waitpid(pid, &st, 0);
        fflush(stdout);
    }
    return 0;
}
