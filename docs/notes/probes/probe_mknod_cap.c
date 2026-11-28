// What `mknod`/`mknodat` answer to a caller **without** `CAP_MKNOD`, and in
// what order the refusals come. Run as an unprivileged uid: every char/block
// device here is the capability's to refuse.
//
// usage: probe_mknod_cap
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <unistd.h>

static const char *DIR = "/tmp/opencode/mknod_probe";

static void case_(const char *label, const char *path, mode_t mode, dev_t dev) {
    errno = 0;
    int r = (int)syscall(SYS_mknodat, AT_FDCWD, path, mode, dev);
    const char *ans;
    if (r == 0) {
        struct stat st;
        if (stat(path, &st) == 0)
            ans = "0";
        else
            ans = "0 (but stat failed)";
        printf("%-46s -> 0   (made %s, mode %06o, rdev %u:%u)\n", label,
               S_ISCHR(st.st_mode)   ? "chr"
               : S_ISBLK(st.st_mode) ? "blk"
               : S_ISFIFO(st.st_mode) ? "fifo"
               : S_ISSOCK(st.st_mode) ? "sock"
               : S_ISREG(st.st_mode)  ? "reg"
               : S_ISDIR(st.st_mode)  ? "dir"
                                      : "?",
               st.st_mode & 07777, major(st.st_rdev), minor(st.st_rdev));
        unlink(path);
    } else {
        printf("%-46s -> %d (%s)\n", label, errno, strerror(errno));
    }
    (void)ans;
}

int main(void) {
    char p[256], q[256], ro[256], rof[256], missing[256];
    char rm[256];
    snprintf(rm, sizeof rm, "rm -rf %s", DIR);
    system(rm); // the probe's own scratch
    if (mkdir("/tmp/opencode", 0755) != 0 && errno != EEXIST)
        perror("mkdir /tmp/opencode");
    if (mkdir(DIR, 0755) != 0)
        perror("mkdir scratch");

    printf("uid=%d euid=%d\n", getuid(), geteuid());

    // --- the type gate, on fresh names ---
    snprintf(p, sizeof p, "%s/reg", DIR);
    case_("S_IFREG|0600", p, S_IFREG | 0600, 0);
    case_("mode 0", p, 0, 0);
    case_("S_IFIFO|0600", p, S_IFIFO | 0600, 0);
    case_("S_IFSOCK|0600", p, S_IFSOCK | 0600, 0);
    case_("S_IFCHR|0600 dev 1:3", p, S_IFCHR | 0600, makedev(1, 3));
    case_("S_IFCHR|0600 dev 0", p, S_IFCHR | 0600, 0);
    case_("S_IFBLK|0600 dev 7:0", p, S_IFBLK | 0600, makedev(7, 0));
    case_("S_IFDIR|0700", p, S_IFDIR | 0700, 0);
    case_("S_IFLNK type 0o120000", p, 0o120000 | 0700, 0);
    case_("unnamed type 0o160000", p, 0o160000 | 0600, 0);

    // --- the order: type gate vs an existing name ---
    snprintf(q, sizeof q, "%s/exists", DIR);
    int fd = open(q, O_CREAT | O_WRONLY, 0600);
    if (fd >= 0)
        close(fd);
    case_("chr over an existing name", q, S_IFCHR | 0600, makedev(1, 3));
    case_("dir type over an existing name", q, S_IFDIR | 0700, 0);
    case_("bad type over an existing name", q, 0o160000 | 0600, 0);
    case_("fifo over an existing name", q, S_IFIFO | 0600, 0);
    unlink(q);

    // --- the order: type gate vs the name's parent ---
    snprintf(missing, sizeof missing, "%s/nope/child", DIR);
    case_("chr in a missing directory", missing, S_IFCHR | 0600, makedev(1, 3));
    case_("dir type in a missing directory", missing, S_IFDIR | 0700, 0);

    // --- the order: the capability vs the directory's writability ---
    snprintf(ro, sizeof ro, "%s/ro", DIR);
    if (mkdir(ro, 0755) == 0)
        chmod(ro, 0555);
    snprintf(rof, sizeof rof, "%s/x", ro);
    case_("chr in an unwritable directory", rof, S_IFCHR | 0600, makedev(1, 3));
    case_("reg in an unwritable directory", rof, S_IFREG | 0600, 0);
    case_("dir type in an unwritable directory", rof, S_IFDIR | 0700, 0);

    // --- the same through the legacy `mknod(2)` spelling ---
    snprintf(p, sizeof p, "%s/legacy", DIR);
    errno = 0;
    printf("%-46s -> %s\n", "legacy mknod(S_IFCHR)", "see below");
    errno = 0;
    int r = (int)syscall(SYS_mknod, p, S_IFCHR | 0600, makedev(1, 3));
    printf("  mknod(2) S_IFCHR|0600 dev 1:3    -> %s\n",
           r == 0 ? "0" : strerror(errno));

    // --- which `dev` the capability's refusal turns on ---
    case_("chr dev 0:1", p, S_IFCHR | 0600, makedev(0, 1));
    case_("chr dev 1:0", p, S_IFCHR | 0600, makedev(1, 0));
    case_("chr dev 0:0 (makedev)", p, S_IFCHR | 0600, makedev(0, 0));
    case_("blk dev 0", p, S_IFBLK | 0600, 0);
    case_("blk dev 0:0 (makedev)", p, S_IFBLK | 0600, makedev(0, 0));
    case_("chr dev 0, in an unwritable dir", rof, S_IFCHR | 0600, 0);
    snprintf(q, sizeof q, "%s/dev0exists", DIR);
    fd = open(q, O_CREAT | O_WRONLY, 0600);
    if (fd >= 0)
        close(fd);
    case_("chr dev 0 over an existing name", q, S_IFCHR | 0600, 0);
    unlink(q);
    snprintf(missing, sizeof missing, "%s/nope/dev0", DIR);
    case_("chr dev 0 in a missing directory", missing, S_IFCHR | 0600, 0);

    return 0;
}
