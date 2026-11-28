// probe_mknod.c - what `mknod(2)`/`mknodat(2)` answer for every `S_IFMT` field a
// caller can put in the mode, and what the node it makes carries.
//
// `docs/uapi/` §5.2's head entry is about `mknodat(S_IFIFO)` making a regular
// file here, but the *door* has a whole vocabulary, and this kernel's
// `mknod_kind` refuses most of it (`S_IFREG`, a plain permission word,
// `S_IFLNK`, `S_IFDIR`) while accepting a FIFO as a file - so which of those
// are Linux's refusals and which are this kernel's is the first question.
//
// Nothing here needs privilege except `S_IFSOCK` and a *device* node, so those
// two are measured as the refusal an unprivileged caller gets.
//
// Build: gcc -O0 -Wall -o /tmp/probe_mknod .workbuddy/probe_mknod.c
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <sys/types.h>
#include <unistd.h>

/// One `mknodat` on a fresh name, with the answer and the node it left.
static void try_mode(const char *label, mode_t mode, unsigned dev) {
    const char *path = "/tmp/probe_mknod_node";
    unlink(path);
    errno = 0;
    long r = syscall(SYS_mknodat, AT_FDCWD, path, mode, dev);
    int e = errno;
    struct stat st;
    int made = syscall(SYS_newfstatat, AT_FDCWD, path, &st, 0) == 0;
    printf("%-30s -> %3ld (errno %2d %-16s)", label, r, e, strerror(e));
    if (made) {
        char kind = '?';
        switch (st.st_mode & S_IFMT) {
        case S_IFREG: kind = 'R'; break;
        case S_IFDIR: kind = 'D'; break;
        case S_IFLNK: kind = 'L'; break;
        case S_IFIFO: kind = 'P'; break;
        case S_IFCHR: kind = 'C'; break;
        case S_IFBLK: kind = 'B'; break;
        case S_IFSOCK: kind = 'S'; break;
        }
        printf(" node: kind=%c mode=%04o rdev=%u:%u", kind, st.st_mode & 07777,
               major(st.st_rdev), minor(st.st_rdev));
    }
    printf("\n");
    unlink(path);
}

int main(void) {
    printf("== the S_IFMT field's whole vocabulary, on a free name ==\n");
    try_mode("S_IFREG|0644", S_IFREG | 0644, 0);
    try_mode("0644 (no type at all)", 0644, 0);
    try_mode("0 (no mode at all)", 0, 0);
    try_mode("S_IFIFO|0644", S_IFIFO | 0644, 0);
    try_mode("S_IFDIR|0755", S_IFDIR | 0755, 0);
    try_mode("S_IFLNK|0777", S_IFLNK | 0777, 0);
    try_mode("S_IFSOCK|0644", S_IFSOCK | 0644, 0);
    try_mode("S_IFCHR|0666 dev 1:3", S_IFCHR | 0666, makedev(1, 3));
    try_mode("S_IFBLK|0660 dev 8:1", S_IFBLK | 0660, makedev(8, 1));

    printf("\n== the mode the node is born with ==\n");
    mode_t was = umask(0);
    umask(was);
    printf("the umask here is %03o\n", was);
    const char *path = "/tmp/probe_mknod_node";
    unlink(path);
    syscall(SYS_mknodat, AT_FDCWD, path, S_IFIFO | 0666, 0);
    struct stat st;
    if (syscall(SYS_newfstatat, AT_FDCWD, path, &st, 0) == 0) {
        printf("mknodat(S_IFIFO|0666) -> mode %04o\n", st.st_mode & 07777);
    }
    // And the *file* type's own answer for the same question.
    unlink(path);
    syscall(SYS_mknodat, AT_FDCWD, path, S_IFREG | 0666, 0);
    if (syscall(SYS_newfstatat, AT_FDCWD, path, &st, 0) == 0) {
        printf("mknodat(S_IFREG|0666) -> mode %04o (S_IFREG is kept: %s)\n", st.st_mode & 07777,
               (st.st_mode & S_IFREG) ? "yes" : "no");
    }
    unlink(path);

    printf("\n== a device number, as the field means it ==\n");
    // The call that writes `st_rdev` is `mknod`, and an unprivileged caller
    // cannot make one - so the number is read off a node that already exists,
    // which is what the field is for.
    if (syscall(SYS_newfstatat, AT_FDCWD, "/dev/null", &st, 0) == 0) {
        printf("/dev/null: rdev %u:%u (makedev(1,3) is %u)\n", major(st.st_rdev), minor(st.st_rdev),
               (unsigned)makedev(1, 3));
    }
    errno = 0;
    long r = syscall(SYS_mknodat, AT_FDCWD, "/tmp/probe_mknod_node", S_IFCHR | 0666, makedev(1, 3));
    printf("an unprivileged device node: %ld (errno %d %s)\n", r, errno, strerror(errno));

    printf("\n== the precedence: the name, the type, or the name's existence ==\n");
    // The name is first (an empty one is ENOENT whatever the type is), and the
    // question left is which of the *type*'s rules and the *existence* check
    // answers next. The fixture is one existing FIFO, and each line asks for a
    // type Linux would refuse on a free name.
    unlink(path);
    syscall(SYS_mknodat, AT_FDCWD, path, S_IFIFO | 0644, 0);
    struct {
        const char *label;
        mode_t mode;
        unsigned dev;
    } asks[] = {
        {"over it, S_IFREG (a type it serves)", S_IFREG | 0600, 0},
        {"over it, S_IFIFO (a type it serves)", S_IFIFO | 0600, 0},
        {"over it, S_IFSOCK (a type it serves)", S_IFSOCK | 0600, 0},
        {"over it, S_IFDIR (a type it refuses)", S_IFDIR | 0755, 0},
        {"over it, S_IFLNK (a type it refuses)", S_IFLNK | 0777, 0},
        {"over it, S_IFCHR (a type needing CAP)", S_IFCHR | 0666, makedev(1, 3)},
    };
    for (size_t i = 0; i < sizeof(asks) / sizeof(asks[0]); i++) {
        errno = 0;
        long answer = syscall(SYS_mknodat, AT_FDCWD, path, asks[i].mode, asks[i].dev);
        int err = errno;
        printf("%-42s -> %3ld (errno %2d %s)\n", asks[i].label, answer, err, strerror(err));
    }
    // And an empty name beside all of that: the name answers before the type.
    for (size_t i = 0; i < sizeof(asks) / sizeof(asks[0]); i++) {
        errno = 0;
        long answer = syscall(SYS_mknodat, AT_FDCWD, "", asks[i].mode, asks[i].dev);
        int err = errno;
        printf("(empty name, %-30s -> %3ld (errno %2d %s)\n", asks[i].label, answer, err,
               strerror(err));
    }
    // The last two checks a device node's creation lands between: the
    // directory's own writability, and `CAP_MKNOD`.
    errno = 0;
    long answer = syscall(SYS_mknodat, AT_FDCWD, "/probe_mknod_root", S_IFCHR | 0666,
                          makedev(1, 3));
    printf("%-42s -> %3ld (errno %2d %s)\n", "a device node in / (no write, no CAP)", answer, errno,
           strerror(errno));
    errno = 0;
    answer = syscall(SYS_mknodat, AT_FDCWD, "/tmp/probe_mknod_dev", S_IFCHR | 0666, makedev(1, 3));
    printf("%-42s -> %3ld (errno %2d %s)\n", "a device node in /tmp (write, no CAP)", answer, errno,
           strerror(errno));
    errno = 0;
    answer = syscall(SYS_mknodat, AT_FDCWD, "/tmp/probe_mknod_dev", S_IFIFO | 0644, 0);
    printf("%-42s -> %3ld (errno %2d %s)\n", "with the device name now taken (write, no CAP)",
           answer, errno, strerror(errno));
    unlink("/tmp/probe_mknod_dev");

    printf("\n== the name's own answers ==\n");
    unlink(path);
    syscall(SYS_mknodat, AT_FDCWD, path, S_IFIFO | 0644, 0);
    errno = 0;
    r = syscall(SYS_mknodat, AT_FDCWD, path, S_IFIFO | 0600, 0);
    printf("mknodat again, S_IFIFO, over the FIFO: %ld (errno %d %s)\n", r, errno, strerror(errno));
    errno = 0;
    r = syscall(SYS_mknodat, AT_FDCWD, path, S_IFREG | 0600, 0);
    printf("mknodat over the FIFO as a regular file: %ld (errno %d %s)\n", r, errno, strerror(errno));
    errno = 0;
    r = syscall(SYS_mknod, path, S_IFIFO | 0600, 0); // the legacy spelling
    printf("mknod (the legacy call, 133) over it:  %ld (errno %d %s)\n", r, errno, strerror(errno));
    unlink(path);
    errno = 0;
    r = syscall(SYS_mknodat, AT_FDCWD, "no-such-dir/x", S_IFIFO | 0644, 0);
    printf("mknodat in a directory that is not there: %ld (errno %d %s)\n", r, errno,
           strerror(errno));
    errno = 0;
    r = syscall(SYS_mknodat, AT_FDCWD, path, S_IFIFO | 0644, 0);
    printf("mknodat of a FIFO where it may not write (/) : ");
    errno = 0;
    r = syscall(SYS_mknodat, AT_FDCWD, "/probe_mknod_root", S_IFIFO | 0644, 0);
    printf("%ld (errno %d %s)\n", r, errno, strerror(errno));
    unlink(path);
    return 0;
}
