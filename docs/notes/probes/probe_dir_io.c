// What Linux answers when the *file* in a byte operation is a directory.
//
// `docs/uapi/` §5.2 names two refusals this kernel got wrong - a directory's
// `read(2)` (measured `EISDIR` on the host, answered `EOPNOTSUPP` here) and a
// `sendfile(2)` whose source is one (`EINVAL` there, `EOPNOTSUPP` here) - and
// this probe is the whole table those two were slices of, so the fix is the
// table rather than the two cases. A directory is not a byte stream: the
// question is which door says so and in which word, and whether the *count*
// (a zero-length read) is asked before or after the kind is.
//
// Build: cc -O0 -o probe_dir_io probe_dir_io.c
// Run:   ./probe_dir_io

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/sendfile.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

static const char *word(long r) {
    static char b[64];
    if (r < 0) {
        snprintf(b, sizeof b, "-1 errno %d (%s)", errno, strerror(errno));
    } else {
        snprintf(b, sizeof b, "%ld", r);
    }
    return b;
}

static int dir, reg, sink;

static void one(const char *what, long r) { printf("%-46s %s\n", what, word(r)); }

int main(void) {
    char buf[64] = {0};
    dir = open("/tmp", O_RDONLY | O_DIRECTORY);
    reg = open("/etc/hostname", O_RDONLY);
    sink = open("/dev/null", O_WRONLY);
    if (dir < 0 || reg < 0 || sink < 0) {
        perror("open");
        return 1;
    }

    // The two the entry carries, first.
    errno = 0;
    one("read(dir, buf, 16)", read(dir, buf, 16));
    errno = 0;
    one("sendfile(/dev/null, dir, NULL, 16)", sendfile(sink, dir, NULL, 16));

    // The count question: does count 0 reach the kind check at all?
    errno = 0;
    one("read(dir, buf, 0)", read(dir, buf, 0));
    errno = 0;
    one("write(dir, buf, 0)", write(dir, buf, 0));

    // The rest of the byte doors, in both directions.
    errno = 0;
    one("pread64(dir, buf, 16, 0)", pread64(dir, buf, 16, 0));
    errno = 0;
    one("readv(dir, iov[1] 16)", readv(dir, &(struct iovec){(void *)buf, 16}, 1));
    errno = 0;
    one("preadv(dir, iov[1] 16, 0)", preadv(dir, &(struct iovec){(void *)buf, 16}, 1, 0));

    errno = 0;
    one("write(dir, \"x\", 1)", write(dir, "x", 1));
    errno = 0;
    one("pwrite64(dir, \"x\", 1, 0)", pwrite64(dir, "x", 1, 0));
    errno = 0;
    one("writev(dir, iov[1] 1)", writev(dir, &(struct iovec){(void *)"x", 1}, 1));
    errno = 0;
    one("pwritev(dir, iov[1] 1, 0)", pwritev(dir, &(struct iovec){(void *)"x", 1}, 1, 0));

    // The other half of sendfile: the directory as the *destination*.
    errno = 0;
    one("sendfile(dir, /etc/hostname, NULL, 16)", sendfile(dir, reg, NULL, 16));

    // Does sendfile's count-0 answer come before its own kind check?
    errno = 0;
    one("sendfile(/dev/null, dir, NULL, 0)", sendfile(sink, dir, NULL, 0));
    // And why the write half of every table above is EBADF rather than
    // EISDIR: a directory cannot be *opened* for writing at all.
    errno = 0;
    one("open(\"/tmp\", O_RDWR)", open("/tmp", O_RDWR));
    errno = 0;
    one("open(\"/tmp\", O_WRONLY)", open("/tmp", O_WRONLY));

    // Controls: the same doors on a real file, so a refusal below is the kind
    // and not the probe. `lseek` back to the start each time.
    errno = 0;
    lseek(reg, 0, SEEK_SET);
    one("read(file, buf, 16)            [control]", read(reg, buf, 16));
    errno = 0;
    lseek(reg, 0, SEEK_SET);
    one("pread64(file, buf, 16, 0)      [control]", pread64(reg, buf, 16, 0));
    errno = 0;
    one("write(file, buf, 0)            [control]", write(reg, buf, 0));
    return 0;
}
