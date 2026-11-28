// probe_ofd.c - measure Linux's F_OFD_* record-lock semantics before designing.
//
// Questions:
//   A. Owner: two independent open()s of one file in ONE process conflict on an
//      OFD write lock, while a dup shares it.
//   B. F_OFD_GETLK reports l_pid = -1 for the conflicting lock.
//   C. Do OFD and POSIX record locks conflict with each other (same domain)?
//   D. Does an OFD lock survive close() of a dup (dies with the LAST ref)?
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>
#include <string.h>
#include <errno.h>
#include <stdlib.h>

#ifndef F_OFD_GETLK
#define F_OFD_GETLK 36
#define F_OFD_SETLK 37
#define F_OFD_SETLKW 38
#endif

static struct flock flk(short type) {
    struct flock f;
    memset(&f, 0, sizeof f);
    f.l_type = type;
    f.l_whence = SEEK_SET;
    f.l_start = 0;
    f.l_len = 0; // whole file
    return f;
}

static int setlk(int fd, int cmd, short type, struct flock *out) {
    struct flock f = flk(type);
    int r = fcntl(fd, cmd, &f);
    if (out) *out = f;
    return r;
}

int main(void) {
    char path[] = "/tmp/probe_ofd.XXXXXX";
    int t = mkstemp(path);
    if (t < 0) { perror("mkstemp"); return 1; }
    close(t);
    unlink(path);

    int fd1 = open(path, O_RDWR | O_CREAT, 0644);
    int fd2 = open(path, O_RDWR);

    // A. OFD write lock on fd1, independent fd2 must conflict.
    int r1 = setlk(fd1, F_OFD_SETLK, F_WRLCK, NULL);
    int e1 = errno;
    int r2 = setlk(fd2, F_OFD_SETLK, F_WRLCK, NULL);
    int e2 = errno;
    printf("A ofd_setlk fd1 rc=%d errno=%d ; independent fd2 rc=%d errno=%d(%s)\n",
           r1, e1, r2, e2, r2 < 0 ? strerror(e2) : "ok");

    // A'. dup shares the description: OFD lock via dup succeeds.
    int dupfd = dup(fd1);
    int r3 = setlk(dupfd, F_OFD_SETLK, F_WRLCK, NULL);
    printf("A' ofd_setlk via dup rc=%d errno=%d(%s)\n", r3, errno,
           r3 < 0 ? strerror(errno) : "ok");

    // B. F_OFD_GETLK from fd2 (different description) sees fd1's lock; l_pid?
    struct flock out;
    int g = setlk(fd2, F_OFD_GETLK, F_WRLCK, &out);
    printf("B ofd_getlk fd2 rc=%d errno=%d l_type=%d l_pid=%ld\n",
           g, errno, g == 0 ? out.l_type : -99, g == 0 ? (long)out.l_pid : -99);

    // C. Domain: does a POSIX lock conflict with the OFD lock?
    //    fd2 is a separate description; take POSIX lock on fd2 over the file.
    int p = setlk(fd2, F_SETLK, F_WRLCK, NULL);
    int ep = errno;
    printf("C posix_setlk fd2 (vs ofd held) rc=%d errno=%d(%s)\n", p, ep,
           p < 0 ? strerror(ep) : "ok");

    // C'. Reverse: release OFD, take POSIX on fd1, then OFD on fd2.
    setlk(fd1, F_OFD_SETLK, F_UNLCK, NULL);
    int p2 = setlk(fd1, F_SETLK, F_WRLCK, NULL);
    int ep2 = errno;
    int o2 = setlk(fd2, F_OFD_SETLK, F_WRLCK, NULL);
    int eo2 = errno;
    printf("C' posix_setlk fd1 rc=%d errno=%d ; ofd_setlk fd2 rc=%d errno=%d(%s)\n",
           p2, ep2, o2, eo2, o2 < 0 ? strerror(eo2) : "ok");
    // And F_GETLK (POSIX query) sees an OFD holder, with what l_pid?
    struct flock out2;
    int g2 = setlk(fd2, F_GETLK, F_WRLCK, &out2);
    printf("C'' posix_getlk fd2 rc=%d errno=%d l_type=%d l_pid=%ld\n",
           g2, errno, g2 == 0 ? out2.l_type : -99, g2 == 0 ? (long)out2.l_pid : -99);

    // Clean slate.
    setlk(fd1, F_SETLK, F_UNLCK, NULL);

    // D. close(dup) must not release the OFD lock (last-ref rule).
    setlk(fd1, F_OFD_SETLK, F_WRLCK, NULL);
    close(dupfd);
    int o3 = setlk(fd2, F_OFD_SETLK, F_WRLCK, NULL);
    printf("D ofd_setlk fd2 after close(dup) rc=%d errno=%d(%s)\n", o3, errno,
           o3 < 0 ? strerror(errno) : "ok");

    // D'. close all refs of the description -> released.
    close(fd1);
    int o4 = setlk(fd2, F_OFD_SETLK, F_WRLCK, NULL);
    printf("D' ofd_setlk fd2 after close(fd1) rc=%d errno=%d(%s)\n", o4, errno,
           o4 < 0 ? strerror(errno) : "ok");

    close(fd2);
    unlink(path);
    return 0;
}
