// probe_fifo.c - what a FIFO *is* to a real Linux, asked through syscall(2)
// where the answer could be a libc's rather than the kernel's.
//
// `docs/uapi/` §5.2's head entry: `mknodat(S_IFIFO)` here makes a regular file,
// so a name Linux treats as a *rendezvous* (two processes meet at it, and the
// data crosses) is a plain file that reads end-of-file at once. The entry says
// the remaining decision is the node, so this probe measures the node's whole
// contract before anything is built:
//
//   1. what the name *is* (S_IFIFO, mode, size, nlink, blocks), what a second
//      `mknodat` on it answers, and what `fstat` of an opened description says;
//   2. the rendezvous - which opens block, which do not, what a `O_NONBLOCK`
//      open with no peer answers, and whether a *blocked* reader counts as a
//      reader for a writer that arrives;
//   3. what a reader sees with no writer, with a writer that has written
//      nothing, and after the last writer closes; and what a writer sees when
//      the last reader closes;
//   4. whether the channel outlives its opens, and which of the file-shaped
//      calls are refused.
//
// Every answer is read *immediately* after its call: `errno` is not an
// argument to a `printf` beside the call it belongs to, because the order in
// which a printf's arguments are evaluated is not the order they are written -
// the first draft of this probe printed `errno 0` for five refusals.
//
// Build: gcc -O0 -Wall -o /tmp/probe_fifo .workbuddy/probe_fifo.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int openat_raw(int dirfd, const char *path, long flags) {
    return (int)syscall(SYS_openat, dirfd, path, flags, 0644);
}
static int fstat_raw(int fd, struct stat *st) { return (int)syscall(SYS_fstat, fd, st); }
static long sys2(long nr, long a, long b) { return syscall(nr, a, b); }

/// Milliseconds since a fixed point, for the bounded waits below.
static long now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

/// Open in a child and report whether it came back inside `limit_ms`, so "this
/// open blocks" is a *measurement* and not a hang. The child writes the
/// elapsed time and the fd (or the negated errno) down a pipe; the parent
/// kills it if nothing arrives. -1 means it never came back.
static long timed_open(const char *path, long flags, long limit_ms) {
    int done[2];
    if (pipe(done) != 0) { perror("pipe"); return -2; }
    pid_t kid = fork();
    if (kid == 0) {
        close(done[0]);
        long start = now_ms();
        int fd = openat_raw(AT_FDCWD, path, flags);
        long took = now_ms() - start;
        int err = errno;
        long answer[3] = {took, fd, fd < 0 ? -err : 0};
        if (write(done[1], answer, sizeof(answer)) < 0) { /* the parent is gone */ }
        if (fd >= 0) close(fd);
        _exit(0);
    }
    close(done[1]);
    struct pollfd p = {.fd = done[0], .events = POLLIN};
    long answer[3] = {-1, -1, 0};
    if (poll(&p, 1, (int)limit_ms) > 0) {
        if (read(done[0], answer, sizeof(answer)) != (ssize_t)sizeof(answer)) { answer[0] = -1; }
    }
    close(done[0]);
    kill(kid, SIGKILL);
    waitpid(kid, NULL, 0);
    if (answer[0] < 0) {
        return -1;
    }
    if (answer[1] < 0) {
        printf("     (came back after %ld ms with errno %ld %s)\n", answer[0], -answer[1],
               strerror((int)-answer[1]));
    }
    return answer[0];
}

/// One open at once, with the errno read before anything else can move it.
static int show_open(const char *label, const char *path, long flags) {
    errno = 0;
    int fd = openat_raw(AT_FDCWD, path, flags);
    int e = errno;
    printf("%-44s -> %3d (%s)\n", label, fd,
           fd < 0 ? strerror(e) : "returned at once");
    return fd;
}

int main(void) {
    const char *path = "/tmp/probe_fifo";
    unlink(path);
    errno = 0;
    long r = syscall(SYS_mknodat, AT_FDCWD, path, S_IFIFO | 0644, 0);
    int e = errno;
    printf("mknodat(S_IFIFO|0644) = %ld (errno %d %s)\n", r, e, strerror(e));
    errno = 0;
    r = syscall(SYS_mknodat, AT_FDCWD, path, S_IFIFO | 0644, 0);
    e = errno;
    printf("mknodat on the existing name = %ld (errno %d %s)\n", r, e, strerror(e));
    errno = 0;
    r = syscall(SYS_mknodat, AT_FDCWD, path, S_IFREG | 0644, 0);
    e = errno;
    printf("mknodat(S_IFREG) on the existing name = %ld (errno %d %s)\n", r, e, strerror(e));

    printf("\n== what the name is ==\n");
    struct stat st;
    errno = 0;
    if (syscall(SYS_newfstatat, AT_FDCWD, path, &st, 0) == 0) {
        printf("stat: mode %06o size %lld nlink %llu blocks %lld\n", st.st_mode,
               (long long)st.st_size, (unsigned long long)st.st_nlink, (long long)st.st_blocks);
    } else {
        printf("stat answered errno %d (%s)\n", errno, strerror(errno));
    }
    // Opened for reading and nonblocking, then closed at once: the `what the
    // name is` section must not leave a reader alive, or every `O_WRONLY`
    // answer below would be about *this* descriptor (the first draft of this
    // probe did exactly that and printed "the writer opened" with no reader in
    // sight).
    int peek = openat_raw(AT_FDCWD, path, O_RDONLY | O_NONBLOCK);
    errno = 0;
    if (peek >= 0 && fstat_raw(peek, &st) == 0) {
        printf("fstat of an opened description: mode %06o size %lld\n", st.st_mode,
               (long long)st.st_size);
    }
    errno = 0;
    long seek = peek >= 0 ? syscall(SYS_lseek, peek, 0, SEEK_SET) : -1;
    int seek_err = errno;
    printf("lseek on it: %ld (errno %d %s)\n", seek, seek_err, strerror(seek_err));
    if (peek >= 0) close(peek);

    printf("\n== the rendezvous (300 ms of patience each) ==\n");
    long v = timed_open(path, O_RDONLY, 300);
    printf("  open(O_RDONLY)             -> %s\n", v == -1 ? "STILL BLOCKED" : "returned");
    v = timed_open(path, O_WRONLY, 300);
    printf("  open(O_WRONLY)             -> %s\n", v == -1 ? "STILL BLOCKED" : "returned");
    v = timed_open(path, O_RDWR, 300);
    printf("  open(O_RDWR)               -> %s\n", v == -1 ? "STILL BLOCKED" : "returned");
    int ro = show_open("open(O_RDONLY|O_NONBLOCK)", path, O_RDONLY | O_NONBLOCK);
    if (ro >= 0) close(ro);
    int wo = show_open("open(O_WRONLY|O_NONBLOCK)", path, O_WRONLY | O_NONBLOCK);
    if (wo >= 0) close(wo);

    // A reader blocked in open, then a writer arrives: does the blocked reader
    // count as a reader for the writer, and does the writer's arrival release
    // it? The child flushes its own report through the pipe, not through
    // stdout - `_exit` does not flush a stdio buffer.
    printf("\n  a reader blocked in open, then a writer arrives:\n");
    int done[2];
    pipe(done);
    pid_t kid = fork();
    if (kid == 0) {
        close(done[0]);
        long start = now_ms();
        int fd = openat_raw(AT_FDCWD, path, O_RDONLY);
        long took = now_ms() - start;
        char got[16] = {0};
        long n = fd >= 0 ? syscall(SYS_read, fd, got, sizeof(got)) : -1;
        long report[2] = {took, n};
        if (write(done[1], report, sizeof(report)) < 0) { /* the parent is gone */ }
        if (write(done[1], got, sizeof(got)) < 0) { /* ditto */ }
        if (fd >= 0) close(fd);
        _exit(0);
    }
    close(done[1]);
    struct timespec nap = {0, 200 * 1000 * 1000};
    nanosleep(&nap, NULL);
    int writer = openat_raw(AT_FDCWD, path, O_WRONLY);
    errno = 0;
    long wrote = writer >= 0 ? syscall(SYS_write, writer, "done", 4) : -1;
    printf("     the writer opened (fd %d) and wrote %ld bytes (errno %d)\n", writer, wrote, errno);
    long report[2] = {-1, -1};
    char got[16] = {0};
    if (read(done[0], report, sizeof(report)) != (ssize_t)sizeof(report)) { report[0] = -1; }
    if (read(done[0], got, sizeof(got)) != (ssize_t)sizeof(got)) { got[0] = 0; }
    printf("     the blocked reader's open returned after %ld ms and read %ld (%s)\n", report[0],
           report[1], got);
    close(done[0]);
    if (writer >= 0) close(writer);
    waitpid(kid, NULL, 0);

    printf("\n== what a reader sees ==\n");
    int rd = openat_raw(AT_FDCWD, path, O_RDONLY | O_NONBLOCK);
    char buf[32];
    errno = 0;
    long n = syscall(SYS_read, rd, buf, sizeof(buf));
    int re = errno;
    printf("nonblocking reader, no writer at all: read = %ld (errno %d %s)\n", n, re,
           n < 0 ? strerror(re) : "");
    int wr = openat_raw(AT_FDCWD, path, O_WRONLY | O_NONBLOCK);
    errno = 0;
    n = syscall(SYS_read, rd, buf, sizeof(buf));
    re = errno;
    printf("with a writer alive and nothing written: read = %ld (errno %d %s)\n", n, re,
           n < 0 ? strerror(re) : "");
    syscall(SYS_write, wr, "hello", 5);
    errno = 0;
    n = syscall(SYS_read, rd, buf, sizeof(buf));
    printf("  after the writer wrote 5 bytes: read = %ld, \"%.*s\"\n", n, (int)(n > 0 ? n : 0), buf);
    close(wr);
    errno = 0;
    n = syscall(SYS_read, rd, buf, sizeof(buf));
    re = errno;
    printf("  the last writer closed, so the next read = %ld (errno %d %s)\n", n, re,
           n < 0 ? strerror(re) : "");
    close(rd);

    // The writer's side of the same rule. SIGPIPE ignored, so the answer is the
    // errno rather than a death.
    signal(SIGPIPE, SIG_IGN);
    printf("\n  the reader's side closes first:\n");
    int rd2 = openat_raw(AT_FDCWD, path, O_RDONLY | O_NONBLOCK);
    int wr2 = openat_raw(AT_FDCWD, path, O_WRONLY | O_NONBLOCK);
    close(rd2);
    errno = 0;
    n = syscall(SYS_write, wr2, "x", 1);
    re = errno;
    printf("     the last reader closed, so write = %ld (errno %d %s)\n", n, re,
           n < 0 ? strerror(re) : "");
    close(wr2);

    printf("\n== does the channel outlive its opens? ==\n");
    int w3 = openat_raw(AT_FDCWD, path, O_WRONLY | O_NONBLOCK);
    int r3 = openat_raw(AT_FDCWD, path, O_RDONLY | O_NONBLOCK);
    if (w3 >= 0) syscall(SYS_write, w3, "abcdef", 6);
    char big[32];
    errno = 0;
    long got_n = r3 >= 0 ? syscall(SYS_read, r3, big, sizeof(big)) : -1;
    printf("a fresh pair moves %ld bytes (\"%.*s\")\n", got_n, (int)(got_n > 0 ? got_n : 0), big);
    if (w3 >= 0) close(w3);
    if (r3 >= 0) close(r3);
    // Both counts are zero now - the *buffer* is what this asks about.
    errno = 0;
    long stale = syscall(SYS_write, openat_raw(AT_FDCWD, path, O_WRONLY | O_NONBLOCK), "XY", 2);
    printf("writing with the buffer about to be discarded: %ld (errno %d)\n", stale, errno);
    int r4 = openat_raw(AT_FDCWD, path, O_RDONLY | O_NONBLOCK);
    errno = 0;
    n = syscall(SYS_read, r4, big, sizeof(big));
    re = errno;
    printf("reopened after both closed: read = %ld (errno %d %s) - the buffer is %s\n", n, re,
           n < 0 ? strerror(re) : "", (n == 0) ? "discarded" : "still there");
    close(r4);

    printf("\n== the file-shaped calls, on an opened FIFO ==\n");
    int fd = openat_raw(AT_FDCWD, path, O_RDWR | O_NONBLOCK);
    if (fd >= 0) {
        errno = 0;
        long t = syscall(SYS_ftruncate, fd, 4);
        int te = errno;
        printf("ftruncate(4) = %ld (errno %d %s)\n", t, te, strerror(te));
        errno = 0;
        long a = syscall(SYS_fallocate, fd, 0, 0, 1);
        int ae = errno;
        printf("fallocate(0,0,1) = %ld (errno %d %s)\n", a, ae, strerror(ae));
        errno = 0;
        long p = syscall(SYS_poll, (struct pollfd[]){{
                          .fd = fd, .events = POLLIN | POLLOUT}}, 1, 0);
        int pe = errno;
        printf("poll = %ld (errno %d %s)\n", p, pe, strerror(pe));
        close(fd);
    }
    errno = 0;
    long tr = syscall(SYS_truncate, path, 4);
    e = errno;
    printf("truncate(name, 4) = %ld (errno %d %s)\n", tr, e, strerror(e));
    errno = 0;
    long ex = syscall(SYS_execve, path, (char *const[]){NULL}, (char *const[]){NULL});
    e = errno;
    printf("execve(name) = %ld (errno %d %s)\n", ex, e, strerror(e));
    errno = 0;
    long un = syscall(SYS_unlinkat, AT_FDCWD, path, 0);
    e = errno;
    printf("unlinkat(name) = %ld (errno %d %s)\n", un, e, strerror(e));

    printf("\n== the mode the node is born with ==\n");
    unlink(path);
    mode_t was = umask(0);
    umask(was);
    errno = 0;
    syscall(SYS_mknodat, AT_FDCWD, path, S_IFIFO | 0666, 0);
    if (syscall(SYS_newfstatat, AT_FDCWD, path, &st, 0) == 0) {
        printf("mknodat(0666) with umask %03o -> mode %04o\n", was, st.st_mode & 07777);
    }
    unlink(path);
    return 0;
}
