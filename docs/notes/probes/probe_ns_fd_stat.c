// What *is* a namespace descriptor, and does it pin what it named?
//
// `docs/uapi/` §5.2 names this kernel's divergence: `open("/proc/self/ns/mnt")`
// here is re-resolved by `(pid, entry)` at `setns` time, so the descriptor
// follows the process rather than naming the namespace it was opened in. Linux
// opens the link into an `nsfs` inode whose private data is the namespace
// object, and that is what makes `setns(fd)` a join rather than a question
// about where the maker stands now.
//
// Three things have to be measured before the shape can be written down, and
// the third is the one a table cannot guess:
//
//   1. the three stats - `lstat` of the path (the procfs *link*), `stat` of the
//      path (what the link is followed to), and `fstat` of the *opened*
//      descriptor - which is what this kernel's inode has to report;
//   2. the two refusals an ns descriptor answers: a read is `EINVAL`, a seek is
//      `ESPIPE` (this kernel already answers both, so they are controls);
//   3. whether the descriptor *pins*: open it, `unshare(CLONE_NEWNS)` into a
//      copy, then `setns` back through it and ask which namespace the caller is
//      in now - the descriptor's, or the copy's.
//
//   cc -O0 -o probe_ns_fd_stat probe_ns_fd_stat.c && ./probe_ns_fd_stat
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static const char *what(mode_t m) {
    if (S_ISREG(m)) return "regular";
    if (S_ISDIR(m)) return "directory";
    if (S_ISLNK(m)) return "symlink";
    if (S_ISCHR(m)) return "char";
    return "other";
}

static void show_stat(const char *label, const char *path, int follow) {
    struct stat st;
    int rc = follow ? stat(path, &st) : lstat(path, &st);
    if (rc != 0) {
        printf("  %-30s -> %s\n", label, strerror(errno));
        return;
    }
    printf("  %-30s -> %s %04o size %lld ino %llu\n", label, what(st.st_mode),
           (unsigned)(st.st_mode & 07777), (long long)st.st_size,
           (unsigned long long)st.st_ino);
}

static void show_current(const char *label) {
    char text[256];
    ssize_t n = readlink("/proc/self/ns/mnt", text, sizeof text - 1);
    if (n < 0) {
        printf("  %-30s -> %s\n", label, strerror(errno));
        return;
    }
    text[n] = 0;
    printf("  %-30s -> %s\n", label, text);
}

int main(void) {
    show_stat("lstat /proc/self/ns/mnt", "/proc/self/ns/mnt", 0);
    show_stat("stat /proc/self/ns/mnt", "/proc/self/ns/mnt", 1);

    int fd = open("/proc/self/ns/mnt", O_RDONLY);
    if (fd < 0) {
        printf("  open: %s\n", strerror(errno));
        return 1;
    }
    struct stat st;
    if (fstat(fd, &st) == 0) {
        printf("  %-30s -> %s %04o size %lld ino %llu\n", "fstat of the descriptor",
               what(st.st_mode), (unsigned)(st.st_mode & 07777), (long long)st.st_size,
               (unsigned long long)st.st_ino);
    }
    char byte;
    ssize_t n = read(fd, &byte, 1);
    printf("  %-30s -> %zd%s%s\n", "read on the descriptor", n, n < 0 ? " " : "",
           n < 0 ? strerror(errno) : "");
    errno = 0;
    off_t off = lseek(fd, 0, SEEK_SET);
    printf("  %-30s -> %lld%s%s\n", "lseek on the descriptor", (long long)off,
           off < 0 ? " " : "", off < 0 ? strerror(errno) : "");

    printf("--- does it pin? ---\n");
    show_current("the descriptor was opened in");
    if (unshare(CLONE_NEWNS) != 0) {
        printf("  unshare(CLONE_NEWNS): %s\n", strerror(errno));
        return 1;
    }
    show_current("after the unshare (the copy)");
    int rc = setns(fd, CLONE_NEWNS);
    printf("  %-30s -> %d%s%s\n", "setns through the descriptor", rc, rc < 0 ? " " : "",
           rc < 0 ? strerror(errno) : "");
    show_current("after the join");
    return 0;
}
