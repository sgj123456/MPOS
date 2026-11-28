// probe_mknod_rdev.c - what a device node made by `mknod(2)` carries, and what
// `open(2)` says about one.
//
// The questions this answers, one per section:
//
//   1. `st_rdev`: is it the raw `dev` argument, or the argument decoded into a
//      (major, minor) pair and *re-encoded* the way Linux's `new_encode_dev`
//      lays it out? The two differ for a minor that does not fit in eight bits,
//      which is every pts above 255 and every device whose minor has a high
//      part at all.
//   2. the pair's own range: what does `(4095, 1048575)` - the whole of the
//      twelve-bit major and twenty-bit minor - report, and what does a *raw*
//      argument wider than 32 bits do (the uapi's `dev` is `unsigned`)?
//   3. the node's other words: does `mknod`'s mode survive (and does the umask
//      mask it), and is a *block* node reported as a block node?
//   4. `open(2)` of such a node: this kernel's placeholder behaves exactly like
//      `/dev/null` (reads end-of-file, writes swallowed). Linux has no driver
//      behind the number, so its answer should be `ENXIO` - measuring that is
//      the point of the last section. What `O_PATH` answers is beside it, since
//      that one asks no driver for anything.
//
// Every node is made on two filesystems - `/tmp` (tmpfs on this host, which is
// a trap recorded in docs/uapi/ §5.1 item 62) and a real ext4 tree - because a
// filesystem's `mknod` method is what writes `i_rdev` and they are different
// methods.
//
// Privilege: a device node needs `CAP_MKNOD`, so this runs as root. The
// unprivileged answers are already measured in probe_mknod_cap.c.
//
// Build: gcc -O0 -Wall -o /tmp/probe_mknod_rdev .workbuddy/probe_mknod_rdev.c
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

/// One node, made and read back through both doors.
///
/// `major`/`minor` are what the *caller* wants the number to mean; what it
/// hands the kernel is `gnu_dev_makedev`'s encoded word, which is the same
/// layout `new_encode_dev` uses, so the round trip through a pair that holds
/// the numbers rather than the word is what this prints.
static void make(const char *label, const char *dir, mode_t mode, unsigned maj, unsigned min) {
    char path[256];
    snprintf(path, sizeof path, "%s/p_%s", dir, label);
    unlink(path);
    unsigned encoded = makedev(maj, min);
    errno = 0;
    long r = syscall(SYS_mknodat, AT_FDCWD, path, mode, encoded);
    int e = errno;
    struct stat st;
    errno = 0;
    int have = syscall(SYS_newfstatat, AT_FDCWD, path, &st, 0) == 0;
    int se = errno;
    printf("%-28s dev=%u:%u word=0x%08x  mknod -> %ld/%d", label, maj, min, encoded, r,
           r < 0 ? e : 0);
    if (!have) {
        printf("  stat -> %d/%d (%s)\n", -1, se, strerror(se));
        return;
    }
    char kind = '?';
    switch (st.st_mode & S_IFMT) {
    case S_IFCHR: kind = 'C'; break;
    case S_IFBLK: kind = 'B'; break;
    case S_IFREG: kind = 'R'; break;
    default: kind = '-'; break;
    }
    printf("  [%c %04o]  st_rdev=0x%08llx -> %u:%u", kind, st.st_mode & 07777,
           (unsigned long long)st.st_rdev, gnu_dev_major(st.st_rdev),
           gnu_dev_minor(st.st_rdev));
    printf("\n");
    unlink(path);
}

/// `umask`'s reach on the node: the permission half only, or the type too?
static void masked(const char *dir) {
    char path[256];
    snprintf(path, sizeof path, "%s/p_masked", dir);
    unlink(path);
    mode_t was = umask(0027);
    errno = 0;
    long r = syscall(SYS_mknodat, AT_FDCWD, path, S_IFCHR | 0666, makedev(1, 3));
    int e = errno;
    umask(was);
    struct stat st;
    if (syscall(SYS_newfstatat, AT_FDCWD, path, &st, 0) != 0) {
        printf("%-28s  mknod -> %ld/%d, no node\n", "umask 027, mode 0666", r, r < 0 ? e : 0);
        return;
    }
    printf("%-28s  mknod -> %ld/%d  mode=%04o (type %o)\n", "umask 027, mode 0666", r,
           r < 0 ? e : 0, st.st_mode & 07777, (st.st_mode & S_IFMT) >> 12);
    unlink(path);
}

int main(void) {
    printf("uid=%d\n\n", geteuid());

    // Section 1 and 2: the number, on both filesystems.
    static const char *dirs[] = {"/tmp", "/home/mp/mpos/.workbuddy/probe-ext4"};
    for (unsigned d = 0; d < 2; d++) {
        printf("== %s ==\n", dirs[d]);
        make("zero", dirs[d], S_IFCHR | 0666, 0, 0);        // the overlayfs whiteout
        make("null-shape", dirs[d], S_IFCHR | 0666, 1, 3);  // /dev/null's own number
        make("pts-300", dirs[d], S_IFCHR | 0666, 136, 300); // minor above eight bits
        make("drm-render", dirs[d], S_IFCHR | 0666, 226, 128);
        make("max", dirs[d], S_IFCHR | 0666, 4095, 1048575); // the whole field
        make("blk", dirs[d], S_IFBLK | 0660, 8, 1);          // /dev/sda1's shape
        make("blk-big", dirs[d], S_IFBLK | 0660, 254, 70000);
        masked(dirs[d]);
        printf("\n");
    }

    // A raw argument wider than the uapi's `unsigned`: the whole `dev` is the
    // low 32 bits, so a plausible pair in the high half must leave the node's
    // number alone.
    {
        const char *path = "/tmp/p_high";
        unlink(path);
        unsigned long wide = 0x0000010300000103UL; // low word: major 1, minor 3
        errno = 0;
        long r = syscall(SYS_mknodat, AT_FDCWD, path, S_IFCHR | 0666, wide);
        int e = errno;
        struct stat st;
        if (syscall(SYS_newfstatat, AT_FDCWD, path, &st, 0) == 0) {
            printf("dev with a high word set  -> %ld/%d  st_rdev=%u:%u (0x%llx)\n", r,
                   r < 0 ? e : 0, gnu_dev_major(st.st_rdev), gnu_dev_minor(st.st_rdev),
                   (unsigned long long)st.st_rdev);
        } else {
            printf("dev with a high word set  -> %ld/%d, no node\n", r, r < 0 ? e : 0);
        }
        unlink(path);
    }

    // Section 3: `statx` agrees with `stat` about the same node.
    unlink("/tmp/p_statx");
    if (syscall(SYS_mknodat, AT_FDCWD, "/tmp/p_statx", S_IFCHR | 0666, makedev(136, 300)) == 0) {
        struct statx sx;
        memset(&sx, 0, sizeof sx);
        if (syscall(SYS_statx, AT_FDCWD, "/tmp/p_statx", 0, STATX_BASIC_STATS, &sx) == 0) {
            printf("statx says major=%u minor=%u rdev=0x%08x mode=%04o\n", sx.stx_rdev_major,
                   sx.stx_rdev_minor, (unsigned)((sx.stx_rdev_major << 8) | sx.stx_rdev_minor),
                   sx.stx_mode & 07777);
        }
        unlink("/tmp/p_statx");
    }

    // Section 4: what opening such a node answers - a number no driver owns.
    // The control beside it is `/dev/null`, whose number *is* owned.
    //
    // The mount's own `nodev` is the first answer and it is the reason this
    // section walks **two** directories: this host's `/tmp` is a `nodev` tmpfs,
    // and there a device node is `EACCES` whatever its number is, while the
    // ext4 root of `/` is not, and there the *number* is what answers (and it
    // answers `ENXIO` for one no driver owns). Neither is the "nonexistent
    // device" refusal this kernel lacks; each is a different question, asked
    // in that order by Linux's `may_open`.
    for (unsigned d = 0; d < 2; d++) {
        printf("== opens in %s ==\n", dirs[d]);
        static const unsigned pairs[][2] = {{1, 3}, {4095, 4095}, {136, 300}};
        for (unsigned i = 0; i < 3; i++) {
            unsigned maj = pairs[i][0], min = pairs[i][1];
            char path[256];
            snprintf(path, sizeof path, "%s/p_open_%u_%u", dirs[d], maj, min);
            unlink(path);
            if (syscall(SYS_mknodat, AT_FDCWD, path, S_IFCHR | 0666, makedev(maj, min)) != 0)
                continue;
            errno = 0;
            int fd = syscall(SYS_openat, AT_FDCWD, path, O_RDONLY);
            printf("  chr %4u:%-7u read -> fd %3d errno %2d (%s)\n", maj, min, fd, errno,
                   strerror(errno));
            if (fd >= 0) close(fd);
            errno = 0;
            fd = syscall(SYS_openat, AT_FDCWD, path, O_WRONLY);
            printf("  chr %4u:%-7u write-> fd %3d errno %2d (%s)\n", maj, min, fd, errno,
                   strerror(errno));
            if (fd >= 0) close(fd);
            errno = 0;
            fd = syscall(SYS_openat, AT_FDCWD, path, O_PATH);
            printf("  chr %4u:%-7u O_PATH-> fd %3d errno %2d (%s)\n", maj, min, fd, errno,
                   strerror(errno));
            if (fd >= 0) close(fd);
            unlink(path);
        }
        char bpath[256];
        snprintf(bpath, sizeof bpath, "%s/p_open_blk", dirs[d]);
        unlink(bpath);
        if (syscall(SYS_mknodat, AT_FDCWD, bpath, S_IFBLK | 0660, makedev(254, 70000)) == 0) {
            errno = 0;
            int fd = syscall(SYS_openat, AT_FDCWD, bpath, O_RDONLY);
            printf("  blk  254:70000  read -> fd %3d errno %2d (%s)\n", fd, errno, strerror(errno));
            if (fd >= 0) close(fd);
            unlink(bpath);
        }
        printf("\n");
    }
    errno = 0;
    int real = open("/dev/null", O_RDONLY);
    printf("open /dev/null (1:3)  -> fd %d errno %d (%s) [the control]\n", real, errno,
           strerror(errno));
    if (real >= 0) close(real);
    return 0;
}
