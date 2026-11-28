// What Linux's devtmpfs answers when a caller makes and removes names in /dev.
//
// `docs/uapi/` §5.2 carries the divergence this table closes: `rmdir` inside
// the device tree answered `EOPNOTSUPP` here (measured on a boot:
// `mpos: syscall 84 (path /dev/dri/by-path) -> EOPNOTSUPP`), where devtmpfs
// removes the directory - udev's per-boot idiom for `/dev/dri/by-path` is
// exactly mkdir-then-rmdir, and a by-path reader finds that directory only if
// the kernel published it. The question is the whole *removal* table rather
// than the one call that was logged, because the same two doors answer for a
// file, a symlink, a device node and a mount point in words of their own.
//
// Run as root, because /dev is 0755 root:root on every machine:
//
// Build: cc -O0 -o probe_devfs_doors probe_devfs_doors.c
// Run:   sudo ./probe_devfs_doors

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

static const char *word(long r) {
    static char b[80];
    if (r < 0) {
        snprintf(b, sizeof b, "-1 errno %d (%s)", errno, strerror(errno));
    } else {
        snprintf(b, sizeof b, "%ld", r);
    }
    return b;
}

static void one(const char *what, long r) { printf("%-52s %s\n", what, word(r)); }

int main(void) {
    struct stat st;

    printf("== mkdir, and the shape of what it makes ==\n");
    errno = 0;
    one("mkdir(\"/dev/probe-mkdir\", 0755)", mkdir("/dev/probe-mkdir", 0755));
    errno = 0;
    one("mkdir again (same name)", mkdir("/dev/probe-mkdir", 0755));
    if (stat("/dev/probe-mkdir", &st) == 0) {
        printf("  stat: mode %04o (umask is 0%03o), uid %d gid %d nlink %ld\n",
               st.st_mode & 07777, 022, st.st_uid, st.st_gid, (long)st.st_nlink);
    }
    errno = 0;
    one("mkdir(\"/dev/probe-a/b\")  (parent absent)",
        mkdir("/dev/probe-a/b", 0755));

    printf("\n== mkdir below a caller-made directory, the mdev idiom ==\n");
    errno = 0;
    one("mkdir(\"/dev/probe-mkdir/inner\", 0755)",
        mkdir("/dev/probe-mkdir/inner", 0755));
    errno = 0;
    one("mkdir(\"/dev/dri/probe-by-path\", 0755)  (below a driver's dir)",
        mkdir("/dev/dri/probe-by-path", 0755));

    printf("\n== rmdir: the empty one goes, the non-empty one is refused ==\n");
    errno = 0;
    one("rmdir(\"/dev/probe-mkdir\")  (inner still there)",
        rmdir("/dev/probe-mkdir"));
    errno = 0;
    one("rmdir(\"/dev/probe-mkdir/inner\")", rmdir("/dev/probe-mkdir/inner"));
    errno = 0;
    one("rmdir(\"/dev/dri/probe-by-path\")", rmdir("/dev/dri/probe-by-path"));
    errno = 0;
    one("rmdir(\"/dev/probe-mkdir\")  (now empty)", rmdir("/dev/probe-mkdir"));

    printf("\n== the words for the other kinds, through both doors ==\n");
    errno = 0;
    one("rmdir(\"/dev/null\")  (character node)", rmdir("/dev/null"));
    errno = 0;
    one("unlink(\"/dev/null\")  (the other door, a real device)",
        unlink("/dev/null"));
    errno = 0;
    one("rmdir(\"/dev/probe-nope\")  (never existed)",
        rmdir("/dev/probe-nope"));
    errno = 0;
    one("unlink(\"/dev/probe-nope\")", unlink("/dev/probe-nope"));

    // A regular file in the device tree, so the two doors can be asked about
    // one: rmdir is ENOTDIR, and that is the *split* the pair exists for.
    int fd = open("/dev/probe-reg", O_CREAT | O_WRONLY, 0644);
    printf("  (open(\"/dev/probe-reg\", O_CREAT) = %s)\n", fd < 0 ? "failed" : "ok");
    if (fd >= 0) close(fd);
    errno = 0;
    one("rmdir(\"/dev/probe-reg\")  (regular file)", rmdir("/dev/probe-reg"));
    errno = 0;
    one("unlink(\"/dev/probe-reg\")  (regular file)", unlink("/dev/probe-reg"));

    // A symlink to a directory: `rmdir` does not follow the final component,
    // so the link's own kind is what answers.
    int made = mkdir("/dev/probe-target", 0755) == 0 &&
               symlink("/dev/probe-target", "/dev/probe-link") == 0;
    printf("  (mkdir target + symlink to it = %s)\n", made ? "ok" : "failed");
    errno = 0;
    one("rmdir(\"/dev/probe-link\")  (symlink to a dir)", rmdir("/dev/probe-link"));
    errno = 0;
    one("unlink(\"/dev/probe-link\")  (symlink to a dir)",
        unlink("/dev/probe-link"));
    errno = 0;
    one("rmdir(\"/dev/probe-target\")", rmdir("/dev/probe-target"));

    printf("\n== a directory with contents, and the names that are mounts ==\n");
    errno = 0;
    one("rmdir(\"/dev/block\")  (a populated directory)",
        rmdir("/dev/block"));
    errno = 0;
    one("rmdir(\"/dev\")  (the mount point itself)", rmdir("/dev"));
    errno = 0;
    one("rmdir(\"/dev/shm\")  (a mount on top)", rmdir("/dev/shm"));
    errno = 0;
    one("unlink(\"/dev/shm\")  (a mount on top, other door)",
        unlink("/dev/shm"));

    printf("\n== cleanup: everything above must be gone again ==\n");
    errno = 0;
    one("unlink(\"/dev/probe-reg\")  [control: nothing there]",
        unlink("/dev/probe-reg"));
    errno = 0;
    one("rmdir(\"/dev/probe-mkdir\")  [control: nothing there]",
        rmdir("/dev/probe-mkdir"));
    return 0;
}
