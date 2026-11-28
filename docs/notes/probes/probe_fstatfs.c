/* probe_fstatfs.c - what fstatfs(2) names for a file *inside* a mount.
 *
 * The question: a descriptor records no path, so which filesystem does it
 * report? Linux associates the vfsmount with the open file at open time, so
 * a descriptor opened through /proc or /dev/shm reports THAT mount, not the
 * root - and it agrees with statfs(2) on the same path.
 *
 * Build: cc -o probe_fstatfs probe_fstatfs.c && ./probe_fstatfs
 */
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/vfs.h>
#include <stdint.h>

static const char *path_of(unsigned long m)
{
    switch (m) {
    case 0x00009fa0: return "PROC_SUPER_MAGIC";
    case 0x01021994: return "TMPFS_MAGIC";
    case 0x858458f6: return "RAMFS_MAGIC";
    case 0x0000ef53: return "EXT4_SUPER_MAGIC";
    case 0x9123683e: return "BTRFS_SUPER_MAGIC";
    case 0x5346414f: return "BCACHEFS";
    default: return "?";
    }
}

static void row(const char *what, const char *p, unsigned long by_fd, int ok_fd,
                int err_fd)
{
    struct statfs sb;
    unsigned long by_path = 0;
    int okP = 0, errP = 0;
    if (statfs(p, &sb) == 0) { by_path = (unsigned long)sb.f_type; okP = 1; }
    else errP = errno;

    printf("%-34s path=%-22s\n", what, p);
    if (okP)
        printf("   statfs(path)   magic=0x%08lx %s\n", by_path, path_of(by_path));
    else
        printf("   statfs(path)   errno=%d %s\n", errP, strerror(errP));
    if (ok_fd)
        printf("   fstatfs(fd)    magic=0x%08lx %s\n", by_fd, path_of(by_fd));
    else
        printf("   fstatfs(fd)    errno=%d %s\n", err_fd, strerror(err_fd));
    if (okP && ok_fd)
        printf("   agree          %s\n", by_path == by_fd ? "YES" : "NO");
    putchar('\n');
}

/* A descriptor opened through a path that is NOT the mount's root inode. */
static void inside(const char *what, const char *p)
{
    struct statfs sb;
    int fd = open(p, O_RDONLY);
    int ok = 0, err = 0;
    unsigned long m = 0;
    if (fd < 0) { err = errno; }
    else if (fstatfs(fd, &sb) != 0) { err = errno; close(fd); }
    else { m = (unsigned long)sb.f_type; ok = 1; close(fd); }
    row(what, p, m, ok, err);
}

static void dir_at(const char *what, const char *p)
{
    inside(what, p);
}

int main(void)
{
    printf("probe_fstatfs: which filesystem does a descriptor name?\n\n");

    /* The root itself, and a plain directory on it. */
    inside("root directory (mount root)", "/");
    inside("a regular file on the root", "/etc/hostname");

    /* procfs: the mount's root, and a file deep inside it. */
    inside("procfs, the mount's root inode", "/proc");
    inside("procfs, a file inside it", "/proc/self/status");

    /* tmpfs / shm: again the root and a file inside. */
    inside("shm mount root", "/dev/shm");
    {
        char buf[64];
        snprintf(buf, sizeof buf, "/dev/shm/probe_fstatfs.%ld", (long)getpid());
        FILE *f = fopen(buf, "w");
        if (f) { fputs("x", f); fclose(f); }
        inside("shm, a regular file inside it", buf);
        unlink(buf);
    }

    /* /tmp, which may or may not be its own mount here. */
    dir_at("/tmp mount root", "/tmp");
    {
        char buf[64];
        snprintf(buf, sizeof buf, "/tmp/probe_fstatfs.%ld", (long)getpid());
        FILE *f = fopen(buf, "w");
        if (f) { fputs("x", f); fclose(f); }
        inside("tmp, a regular file inside it", buf);
        unlink(buf);
    }

    /* The refuse door: a descriptor that is not open. */
    {
        struct statfs sb;
        errno = 0;
        int r = fstatfs(99, &sb);
        printf("%-34s ret=%d errno=%d %s\n\n", "fstatfs on a closed fd", r, errno,
               strerror(errno));
    }

    /* Size words: how big is Linux's struct statfs, and where is f_type? */
    printf("sizeof(struct statfs)=%zu offsetof(f_type)=%zu offsetof(f_bsize)=%zu\n",
           sizeof(struct statfs), __builtin_offsetof(struct statfs, f_type),
           __builtin_offsetof(struct statfs, f_bsize));
    return 0;
}
