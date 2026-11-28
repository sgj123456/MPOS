// probe_fdlink.c - what a descriptor's *second name* means to a real Linux,
// asked through syscall(2) so no libc's rewrite can be mistaken for the
// kernel's rule.
//
// `/proc/<pid>/fd/<N>` is a "magic link": its `readlink` answers a report (the
// path it was opened by, or `pipe:[ino]` for an anonymous channel), and every
// *path* operation on it - `stat`, `open`, `truncate`, `chmod` - is really an
// operation on the file the descriptor holds. mpos's walk hands a
// payload-carrying link back to its caller instead of splicing it, so this
// probe settles three questions:
//
//   1. what each door answers through the name (stat/lstat/truncate/open/
//      chmod/chown/utimensat/access), for a file, a pipe, a device, a
//      directory and a deleted file;
//   2. whether the answer depends on which process the link belongs to;
//   3. what happens when the link is *inside* a path rather than at its end -
//      the `/proc/self/fd/<dirfd>/<name>` spelling glibc's `*at` fallbacks
//      build, which is the shape a FIFO's or a directory's name is reached by.
//
// Build: gcc -O0 -Wall -o /tmp/probe_fdlink .workbuddy/probe_fdlink.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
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

// Every call below goes through the bare syscall: glibc's `stat`/`fstatat`
// reach for `statx` on a modern host, its `chmod` is `fchmodat`, and its
// `open` is `openat` with rewriting of its own - any of which would measure the
// libc rather than the kernel.
static int newfstatat(int dirfd, const char *path, struct stat *st, int flags) {
    return (int)syscall(SYS_newfstatat, dirfd, path, st, flags);
}
static int fstat_raw(int fd, struct stat *st) { return (int)syscall(SYS_fstat, fd, st); }
static long truncate_raw(const char *path, long len) {
    return syscall(SYS_truncate, path, len);
}
static int openat_raw(int dirfd, const char *path, long flags) {
    return (int)syscall(SYS_openat, dirfd, path, flags, 0644);
}
static long fchmodat_raw(const char *path, long mode) {
    return syscall(SYS_fchmodat, AT_FDCWD, path, mode);
}

// The one thing a `struct stat` has to say here: does it name the file, or the
// link? `st_mode`'s S_IFMT field is the answer, and `st_dev`/`st_ino` say which
// object - the *link*'s are procfs's, the *file*'s are its own filesystem's.
static void describe(struct stat *st) {
    char kind = '?';
    switch (st->st_mode & S_IFMT) {
    case S_IFLNK: kind = 'L'; break;
    case S_IFREG: kind = 'R'; break;
    case S_IFIFO: kind = 'P'; break;
    case S_IFCHR: kind = 'C'; break;
    case S_IFDIR: kind = 'D'; break;
    case S_IFSOCK: kind = 'S'; break;
    }
    printf("kind=%c dev=%llu ino=%llu size=%lld mode=%04o", kind,
           (unsigned long long)st->st_dev, (unsigned long long)st->st_ino,
           (long long)st->st_size, (unsigned)(st->st_mode & 07777));
}

static void report_stat(const char *label, const char *path) {
    struct stat st;
    errno = 0;
    int r = newfstatat(AT_FDCWD, path, &st, 0);
    int e = errno;
    printf("%-28s stat  = %3d (errno %2d %-16s) ", label, r, e, strerror(e));
    if (r == 0) describe(&st);
    printf("\n");
    errno = 0;
    r = newfstatat(AT_FDCWD, path, &st, AT_SYMLINK_NOFOLLOW);
    e = errno;
    printf("%-28s lstat = %3d (errno %2d %-16s) ", label, r, e, strerror(e));
    if (r == 0) describe(&st);
    printf("\n");
}

static void report_readlink(const char *label, const char *path) {
    char buf[256];
    errno = 0;
    long n = syscall(SYS_readlinkat, AT_FDCWD, path, buf, sizeof(buf) - 1);
    int e = errno;
    if (n < 0) {
        printf("%-28s readlink -> errno %d (%s)\n", label, e, strerror(e));
    } else {
        buf[n] = 0;
        printf("%-28s readlink -> \"%s\"\n", label, buf);
    }
}

// The size-changing call through the name, and the size after it: a call that
// answers 0 has to have moved the file, or the zero is a lie.
static void report_truncate(const char *label, const char *path, int size_fd) {
    struct stat before, after;
    fstat_raw(size_fd, &before);
    errno = 0;
    long r = truncate_raw(path, 4);
    int e = errno;
    fstat_raw(size_fd, &after);
    printf("%-28s truncate(4) = %3ld (errno %2d %-16s) size %lld -> %lld\n", label, r, e,
           strerror(e), (long long)before.st_size, (long long)after.st_size);
}

// Opening the name: does it hand back the same *file* (shared position), and
// what does a write-mode open of an anonymous channel do?
static void report_open(const char *label, const char *path, int original, long flags) {
    errno = 0;
    int fd = openat_raw(AT_FDCWD, path, flags);
    int e = errno;
    if (fd < 0) {
        printf("%-28s open(0x%x) -> errno %d (%s)\n", label, (unsigned)flags, e, strerror(e));
        return;
    }
    struct stat opened, held;
    fstat_raw(fd, &opened);
    fstat_raw(original, &held);
    int same_file = opened.st_ino == held.st_ino && opened.st_dev == held.st_dev;
    off_t pos = lseek(original, 0, SEEK_CUR);
    printf("%-28s open(0x%x) -> fd %d, same ino=%d dev=%d, position of the original=%lld\n",
           label, (unsigned)flags, fd, same_file, opened.st_dev == held.st_dev, (long long)pos);
    close(fd);
}

// Every door that *acts on* the object a name denotes, through the name, with
// the answer read back off the descriptor the caller already holds. The mode
// and the times are put back the way they were, so the section is repeatable.
static void report_mutators(const char *label, const char *path, int fd) {
    struct stat st;
    fstat_raw(fd, &st);
    errno = 0;
    long c = fchmodat_raw(path, 0600);
    int ce = errno;
    struct stat after_mode;
    fstat_raw(fd, &after_mode);
    printf("%-28s chmod(0600) = %3ld (errno %2d %-16s) mode %04o -> %04o\n", label, c, ce,
           strerror(ce), (unsigned)(st.st_mode & 07777), (unsigned)(after_mode.st_mode & 07777));
    fchmodat_raw(path, st.st_mode & 07777);

    errno = 0;
    long h = syscall(SYS_fchownat, AT_FDCWD, path, (long)st.st_uid, (long)st.st_gid, 0);
    int he = errno;
    printf("%-28s chown(self)  = %3ld (errno %2d %s)\n", label, h, he, strerror(he));

    // `utimensat` through the name with both times set to the epoch, then read
    // back: a stamp that moved is an operation on the file.
    struct timespec ts[2] = {{0, 0}, {0, 0}};
    errno = 0;
    long u = syscall(SYS_utimensat, AT_FDCWD, path, ts, 0);
    int ue = errno;
    struct stat after_time;
    fstat_raw(fd, &after_time);
    printf("%-28s utimensat(0) = %3ld (errno %2d %-16s) mtime %lld -> %lld\n", label, u, ue,
           strerror(ue), (long long)st.st_mtime, (long long)after_time.st_mtime);
    struct timespec back[2] = {{st.st_atime, 0}, {st.st_mtime, 0}};
    syscall(SYS_utimensat, AT_FDCWD, path, back, 0);

    errno = 0;
    long a = syscall(SYS_faccessat, AT_FDCWD, path, F_OK, 0);
    int ae = errno;
    printf("%-28s access(F_OK) = %3ld (errno %2d %s)\n", label, a, ae, strerror(ae));
}

int main(void) {
    char path[] = "/tmp/probe_fdlinkXXXXXX";
    int tmp = mkstemp(path);
    if (tmp < 0) { perror("mkstemp"); return 1; }
    write(tmp, "hello world", 11);
    close(tmp);
    chmod(path, 0644);

    printf("== the control: the file by its own name ==\n");
    report_stat("path", path);

    printf("\n== a regular file, through its own descriptor's name ==\n");
    int file = openat_raw(AT_FDCWD, path, O_RDWR);
    char name[64];
    snprintf(name, sizeof(name), "/proc/self/fd/%d", file);
    report_readlink("file", name);
    report_stat("file", name);
    report_truncate("file", name, file);
    report_open("file", name, file, O_RDWR);
    report_mutators("file", name, file);

    printf("\n== the same name reached through /dev/fd ==\n");
    char devname[64];
    snprintf(devname, sizeof(devname), "/dev/fd/%d", file);
    report_readlink("/dev/fd", devname);
    report_stat("/dev/fd", devname);

    printf("\n== another process's descriptor (the child holds it) ==\n");
    int pipe_ends[2];
    if (pipe(pipe_ends) != 0) { perror("pipe"); return 1; }
    pid_t child = fork();
    if (child == 0) {
        pause();
        _exit(0);
    }
    // The child inherited both ends plus `file`; the parent reaches them by the
    // child's pid, and the answer decides whether a *foreign* descriptor is
    // nameable at all.
    char child_name[64];
    snprintf(child_name, sizeof(child_name), "/proc/%d/fd/%d", (int)child, pipe_ends[1]);
    report_readlink("child pipe write end", child_name);
    report_stat("child pipe write end", child_name);
    snprintf(child_name, sizeof(child_name), "/proc/%d/fd/%d", (int)child, file);
    report_readlink("child file", child_name);
    report_stat("child file", child_name);
    report_truncate("child file", child_name, file);
    kill(child, SIGKILL);
    waitpid(child, NULL, 0);

    printf("\n== a pipe, both ends, through the name ==\n");
    snprintf(name, sizeof(name), "/proc/self/fd/%d", pipe_ends[1]);
    report_readlink("pipe write end", name);
    report_stat("pipe write end", name);
    report_truncate("pipe write end", name, pipe_ends[1]);
    report_open("pipe write end", name, pipe_ends[1], O_WRONLY | O_NONBLOCK);
    snprintf(name, sizeof(name), "/proc/self/fd/%d", pipe_ends[0]);
    report_readlink("pipe read end", name);
    report_stat("pipe read end", name);
    report_truncate("pipe read end", name, pipe_ends[0]);
    report_open("pipe read end", name, pipe_ends[0], O_RDONLY | O_NONBLOCK);

    printf("\n== a character device, through the name ==\n");
    int dev = openat_raw(AT_FDCWD, "/dev/null", O_RDWR);
    snprintf(name, sizeof(name), "/proc/self/fd/%d", dev);
    report_readlink("/dev/null", name);
    report_stat("/dev/null", name);
    report_truncate("/dev/null", name, dev);
    report_open("/dev/null", name, dev, O_WRONLY);

    printf("\n== a deleted file, whose name no longer resolves ==\n");
    int gone = openat_raw(AT_FDCWD, path, O_RDWR);
    syscall(SYS_unlinkat, AT_FDCWD, path, 0);
    snprintf(name, sizeof(name), "/proc/self/fd/%d", gone);
    report_readlink("deleted file", name);
    report_stat("deleted file", name);
    report_truncate("deleted file", name, gone);

    printf("\n== a directory, through the name ==\n");
    int dir = openat_raw(AT_FDCWD, "/tmp", O_RDONLY | O_DIRECTORY);
    snprintf(name, sizeof(name), "/proc/self/fd/%d", dir);
    report_readlink("directory", name);
    report_stat("directory", name);
    report_truncate("directory", name, dir);
    report_mutators("directory", name, dir);

    // The mid-path spelling glibc's `*at` fallbacks build, and the one place a
    // payload link has to be *walked through* rather than stopped at. The
    // fixture is a fresh file, so the answer is about the name and not about
    // the unlink above.
    char nested[] = "/tmp/probe_fdlink-nested";
    int nested_fd = openat_raw(AT_FDCWD, nested, O_RDWR | O_CREAT | O_TRUNC);
    close(nested_fd);
    char inside[96];
    snprintf(inside, sizeof(inside), "/proc/self/fd/%d/%s", dir, "probe_fdlink-nested");
    report_stat("mid-path through the dir", inside);
    errno = 0;
    long nc = truncate_raw(inside, 4);
    printf("%-28s truncate(4) = %3ld (errno %2d %s)\n", "mid-path through the dir", nc, errno,
           strerror(errno));

    // `chdir` through the name: the last component has to be a directory, and
    // Linux's walk is what makes the descriptor's own directory reachable.
    errno = 0;
    long ch = syscall(SYS_chdir, name);
    printf("%-28s chdir = %3ld (errno %2d %s)\n", "directory", ch, errno, strerror(errno));
    syscall(SYS_chdir, "/");
    unlinkat(AT_FDCWD, nested, 0);

    printf("\n== a descriptor nothing is open on ==\n");
    report_stat("closed fd", "/proc/self/fd/1000");
    report_readlink("closed fd", "/proc/self/fd/1000");
    report_truncate("closed fd", "/proc/self/fd/1000", file);

    // `..` after the name: is the parent the *file's* or the name's directory?
    // Linux jumps the walk to the file, so the parent is the file's own.
    printf("\n== `..` after the name ==\n");
    int somewhere = openat_raw(AT_FDCWD, "/tmp", O_RDONLY | O_DIRECTORY);
    snprintf(name, sizeof(name), "/proc/self/fd/%d/..", somewhere);
    report_stat("/tmp's fd then ..", name);
    report_stat("the control: /tmp/..", "/tmp/..");
    close(somewhere);

    // Does opening the name hand back the *same* description (one position, as
    // a `dup` shares) or a fresh one on the same file? Read through the new
    // descriptor and ask where both stand - the answer decides whether a door
    // can reach the file through the *inode* or has to reach the description
    // itself.
    printf("\n== does the opened name share the description? ==\n");
    char share[] = "/tmp/probe_fdlink-share";
    int sfd = openat_raw(AT_FDCWD, share, O_RDWR | O_CREAT | O_TRUNC);
    write(sfd, "abcdefghij", 10);
    snprintf(name, sizeof(name), "/proc/self/fd/%d", sfd);
    int duped = openat_raw(AT_FDCWD, name, O_RDWR);
    char four[8] = {0};
    long got = syscall(SYS_read, duped, four, 4);
    printf("open(name, O_RDWR), then read 4 through it: read=%ld bytes=\"%s\"\n", got, four);
    printf("  the original now stands at %lld, the new descriptor at %lld\n",
           (long long)lseek(sfd, 0, SEEK_CUR), (long long)lseek(duped, 0, SEEK_CUR));
    printf("  -> read 4 bytes and the original unmoved = a FRESH description;\n");
    printf("     read nothing and the original moved = the SAME description (a dup)\n");
    // The status flags, which a `dup` would carry over: the original is plain
    // O_RDWR, so ask what the name's own open produces beside it.
    int append = openat_raw(AT_FDCWD, share, O_RDWR | O_APPEND);
    write(append, "xy", 2);
    snprintf(name, sizeof(name), "/proc/self/fd/%d", append);
    int named = openat_raw(AT_FDCWD, name, O_WRONLY);
    errno = 0;
    long nf = syscall(SYS_fcntl, named, F_GETFL, 0);
    long of = syscall(SYS_fcntl, append, F_GETFL, 0);
    printf("original opened O_RDWR|O_APPEND: F_GETFL=%#lx; the name opened O_WRONLY: "
           "F_GETFL=%#lx (errno %d)\n",
           (unsigned long)of, (unsigned long)nf, errno);
    close(named);
    close(append);
    close(duped);
    close(sfd);
    unlinkat(AT_FDCWD, share, 0);

    return 0;
}
