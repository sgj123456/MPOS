// Which doors see the thing a mount point *covers*, and which are refused?
//
// `docs/uapi/` §5.2 names one symptom of this kernel's `resolve_no_follow`: it
// splits the last name off its parent and looks it up there, so the mount
// crossing the ordinary walk performs on every child it looks up never happens
// for the last component - `lstat("/proc")` answers the ramfs directory the
// initramfs created where Linux answers the mounted root. The entry says the
// fix is not two lines because one helper answers two questions: the stat doors
// want the crossing, the make-or-remove doors want the *covered* name (Linux's
// `rmdir` of a mount point is `EBUSY`). This probe is what turns "the stat
// doors" and "the make-or-remove doors" into a list, and it measures the second
// half - the refusals - which this kernel has nowhere at all.
//
// Four things it has to settle on a real kernel before any of it is written:
//
//   1. **The reading doors cross.** A tmpfs is mounted over a directory whose
//      own mode differs from the mounted root's, so one `st_mode` (and one
//      `st_dev`) says which inode was answered - `stat`, `lstat`, `statx`
//      (`AT_SYMLINK_NOFOLLOW` too), `fstatat`, `open`, `access`.
//   2. **A mount of a *file* is the same rule**, which is how `lstat` of a
//      mount point can answer a regular file whose mode differs from the
//      covered name's.
//   3. **The make-or-remove doors answer `EBUSY`** - `rmdir`, `unlink`
//      (of a file mount point), `rename` (either end), and the make doors
//      answer `EEXIST` because the name is taken.
//   4. **A plain bind covers the crossing up.** Linux clones no submounts into
//      a non-recursive bind, so the *same* name inside a bind alias of its
//      parent answers the covered directory - which is why a no-follow walk
//      that just consults the table would be wrong inside an alias.
//
//   cc -O0 -o probe_mountpoint_doors probe_mountpoint_doors.c
//   sudo ./probe_mountpoint_doors
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#include <sys/wait.h>

static char base[128], d[160], cf[160], tf[160], alias[160], moved[160], pf[160];

static void show_stat(const char *label, const char *path, int follow) {
    struct stat st;
    errno = 0;
    int rc = follow ? stat(path, &st) : lstat(path, &st);
    if (rc != 0) {
        printf("  %-38s -> %s (%d)\n", label, strerror(errno), errno);
        return;
    }
    printf("  %-38s -> dev %-6llu ino %-10llu mode %04o\n", label,
           (unsigned long long)st.st_dev, (unsigned long long)st.st_ino,
           (unsigned)(st.st_mode & 07777));
}

static void show_statx(const char *label, const char *path, int flags) {
    struct statx stx;
    errno = 0;
    long rc = syscall(SYS_statx, AT_FDCWD, path, flags, STATX_BASIC_STATS, &stx);
    if (rc != 0) {
        printf("  %-38s -> %s (%d)\n", label, strerror(errno), errno);
        return;
    }
    printf("  %-38s -> dev %llu:%llu ino %-10llu mode %04o\n", label,
           (unsigned long long)stx.stx_dev_major,
           (unsigned long long)stx.stx_dev_minor,
           (unsigned long long)stx.stx_ino, (unsigned)(stx.stx_mode & 07777));
}

// One call, one line: `ok` or the errno. Every caller resets errno first.
static void outcome(const char *label, long rc) {
    if (rc == 0) {
        printf("  %-38s -> ok\n", label);
    } else {
        printf("  %-38s -> %s (%d)\n", label, strerror(errno), errno);
    }
}

static void show_fd_open(const char *label, const char *path, int flags) {
    errno = 0;
    int fd = open(path, flags);
    if (fd < 0) {
        printf("  %-38s -> %s (%d)\n", label, strerror(errno), errno);
        return;
    }
    printf("  %-38s -> fd %d\n", label, fd);
    close(fd);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (geteuid() != 0) {
        printf("this probe mounts: run it as root\n");
        return 1;
    }

    snprintf(base, sizeof base, "/tmp/probe-mp-%d", (int)getpid());
    snprintf(d, sizeof d, "%s/d", base);
    snprintf(cf, sizeof cf, "%s/cf", base);
    snprintf(tf, sizeof tf, "%s/tf", base);
    snprintf(alias, sizeof alias, "%s/alias", base);
    snprintf(moved, sizeof moved, "%s/moved", base);
    snprintf(pf, sizeof pf, "%s/pf", base);

    // The covered directory is 0755 and the mounted root will be 0705, so one
    // mode word says which of the two inodes answered. The two files differ
    // the same way, for the file-mount case.
    mkdir(base, 0755);
    mkdir(d, 0755);
    mkdir(alias, 0755);
    int fd = open(cf, O_CREAT | O_WRONLY, 0600);
    close(fd);
    fd = open(tf, O_CREAT | O_WRONLY, 0640);
    close(fd);
    fd = open(pf, O_CREAT | O_WRONLY, 0644);
    close(fd);

    if (mount("tmpfs", d, "tmpfs", 0, "mode=0705") != 0) {
        printf("mount tmpfs on %s: %s (%d)\n", d, strerror(errno), errno);
        return 1;
    }
    if (mount(tf, cf, NULL, MS_BIND, NULL) != 0) {
        printf("bind %s on %s: %s (%d)\n", tf, cf, strerror(errno), errno);
        return 1;
    }
    if (mount(base, alias, NULL, MS_BIND, NULL) != 0) {
        printf("bind %s on %s: %s (%d)\n", base, alias, strerror(errno), errno);
        return 1;
    }

    printf("== setup: covered dir %s is 0755, tmpfs root mounted on it is 0705\n", d);
    printf("         covered file %s is 0600, file bound on it is 0640\n", cf);
    // The two inode numbers every later line is read against.
    show_stat("reference: lstat(base)", base, 0);

    printf("\n== 1. the reading doors at a *directory* mount point\n");
    show_stat("lstat(d)", d, 0);
    show_stat("stat(d)", d, 1);
    show_statx("statx(d, 0)", d, 0);
    show_statx("statx(d, AT_SYMLINK_NOFOLLOW)", d, AT_SYMLINK_NOFOLLOW);
    {
        struct stat st;
        errno = 0;
        long rc = syscall(SYS_newfstatat, AT_FDCWD, d, &st, AT_SYMLINK_NOFOLLOW);
        outcome("newfstatat(d, AT_SYMLINK_NOFOLLOW)", rc);
        if (rc == 0)
            printf("      and its mode is %04o\n", (unsigned)(st.st_mode & 07777));
    }
    show_fd_open("open(d, O_RDONLY|O_DIRECTORY)", d, O_RDONLY | O_DIRECTORY);
    show_fd_open("open(d, O_RDONLY|O_DIRECTORY|O_NOFOLLOW)", d,
                 O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
    {
        char buf[128];
        errno = 0;
        ssize_t n = readlink(d, buf, sizeof buf);
        outcome("readlink(d)", n < 0 ? -1 : 0);
    }
#ifdef SYS_faccessat2
    errno = 0;
    outcome("faccessat2(d, X_OK, AT_SYMLINK_NOFOLLOW)",
            syscall(SYS_faccessat2, AT_FDCWD, d, X_OK, AT_SYMLINK_NOFOLLOW));
    errno = 0;
    outcome("faccessat2(d, W_OK, AT_SYMLINK_NOFOLLOW)",
            syscall(SYS_faccessat2, AT_FDCWD, d, W_OK, AT_SYMLINK_NOFOLLOW));
#endif

    printf("\n== 2. a mount of a *file*: the covered name answers the file\n");
    show_stat("lstat(cf)", cf, 0);
    show_stat("stat(cf)", cf, 1);

    printf("\n== 3. the same name inside a plain bind of its parent\n");
    show_stat("lstat(alias)", alias, 0);
    // The same name spelled through the alias: `alias/d` is the *same* covered
    // directory inode as `d` was before the mount, so its mode (0755, not the
    // tmpfs root's 0705) is what says a plain bind copied no submounts.
    {
        char aliased[192];
        snprintf(aliased, sizeof aliased, "%s/d", alias);
        show_stat("lstat(alias/d)  [covered?]", aliased, 0);
        show_stat("stat(alias/d)   [covered?]", aliased, 1);
    }

    printf("\n== 4. the make-or-remove doors answer EBUSY / EEXIST\n");
    errno = 0;
    outcome("rmdir(d)", rmdir(d));
    errno = 0;
    outcome("rmdir(alias)", rmdir(alias));
    errno = 0;
    outcome("unlink(cf)  [a file mount point]", unlink(cf));
    errno = 0;
    outcome("rename(d, moved)", rename(d, moved));
    errno = 0;
    outcome("rename(cf, moved)", rename(cf, moved));
    errno = 0;
    outcome("rename(alias, moved)", rename(alias, moved));
    errno = 0;
    outcome("rename(pf, d)  [onto a mount point]", rename(pf, d));
    errno = 0;
    outcome("rename(pf, cf)  [onto a file mount point]", rename(pf, cf));
    errno = 0;
    outcome("mkdir(d)", mkdir(d, 0755));
    errno = 0;
    outcome("mknod(d, S_IFREG|0644)", mknod(d, S_IFREG | 0644, 0));
    errno = 0;
    outcome("symlink(\"x\", d)", symlink("x", d));
    errno = 0;
    outcome("unlinkat(d, AT_REMOVEDIR)", unlinkat(AT_FDCWD, d, AT_REMOVEDIR));

    printf("\n== 5. the type question comes before the mount question\n");
    // A plain directory and a plain file, neither a mount point, beside the two
    // that are - so the pairs are (type mismatch) and (type match, mount point)
    // and the errno says which question was asked first.
    {
        char dr[160], fr[160];
        snprintf(dr, sizeof dr, "%s/dr", base);
        snprintf(fr, sizeof fr, "%s/fr", base);
        mkdir(dr, 0755);
        int f = open(fr, O_CREAT | O_WRONLY, 0644);
        close(f);
        errno = 0;
        outcome("rename(fr, dr)  [file onto dir]", rename(fr, dr));
        errno = 0;
        outcome("rename(dr, fr)  [dir onto file]", rename(dr, fr));
        errno = 0;
        outcome("rename(fr, d)  [file onto a *mounted* dir]", rename(fr, d));
        errno = 0;
        outcome("rename(d, fr)  [a mounted dir onto a file]", rename(d, fr));
        errno = 0;
        outcome("rename(dr, d)  [a dir onto a mounted dir]", rename(dr, d));
        errno = 0;
        outcome("rename(d, dr)  [a mounted dir onto a dir]", rename(d, dr));
        errno = 0;
        outcome("rename(fr, cf)  [file onto a *file* mount point]", rename(fr, cf));
        unlink(fr);
        rmdir(dr);
    }

    printf("\n== 6. the doors that *alter* a mount point alter the mounted root\n");
    {
        struct stat before, after;
        lstat(d, &before);
        errno = 0;
        outcome("chmod(d, 0700)", chmod(d, 0700));
        lstat(d, &after);
        printf("      mode was %04o, now %04o (the covered dir is separate)\n",
               (unsigned)(before.st_mode & 07777), (unsigned)(after.st_mode & 07777));
    }
#ifdef AT_SYMLINK_NOFOLLOW
    {
        errno = 0;
        long rc = syscall(SYS_utimensat, AT_FDCWD, d, NULL, AT_SYMLINK_NOFOLLOW);
        outcome("utimensat(d, NULL, AT_SYMLINK_NOFOLLOW)", rc);
    }
#endif

    printf("\n== 7. the covered directory comes back when the mount goes\n");
    errno = 0;
    outcome("umount(alias)", umount(alias));
    errno = 0;
    outcome("umount(cf)", umount(cf));
    errno = 0;
    outcome("umount(d)", umount(d));
    show_stat("lstat(d) after umount", d, 0);
    show_stat("lstat(cf) after umount", cf, 0);

    // A second tree, because these calls *remove* what they touch. The question
    // is whether the refusals of §4 follow the inode or the *view*: inside a
    // plain bind of its parent, a name whose outer spelling is a mount point is
    // not one, so Linux's `rmdir`/`rename` of it are ordinary calls - and a
    // check keyed on the inode alone would refuse them.
    printf("\n== 8. the same names in the alias's own view (a second tree)\n");
    {
        char b2[128], e[160], alias2[160], moved2[160], e2[160];
        snprintf(b2, sizeof b2, "/tmp/probe-mp2-%d", (int)getpid());
        snprintf(e, sizeof e, "%s/e", b2);
        snprintf(alias2, sizeof alias2, "%s/alias", b2);
        snprintf(moved2, sizeof moved2, "%s/moved", b2);
        snprintf(e2, sizeof e2, "%s/e2", b2);
        mkdir(b2, 0755);
        mkdir(e, 0755);
        mkdir(alias2, 0755);
        if (mount("tmpfs", e, "tmpfs", 0, "mode=0705") != 0 ||
            mount(b2, alias2, NULL, MS_BIND, NULL) != 0) {
            printf("  second tree setup failed: %s\n", strerror(errno));
        } else {
            char aliased_e[192], aliased_e2[192];
            snprintf(aliased_e, sizeof aliased_e, "%s/e", alias2);
            snprintf(aliased_e2, sizeof aliased_e2, "%s/e2", alias2);
            show_stat("lstat(alias2/e)  [covered?]", aliased_e, 0);
            if (0) printf("%s %s\n", e2, moved2);
            errno = 0;
            outcome("mkdir(alias2/e)", mkdir(aliased_e, 0755));
            errno = 0;
            outcome("rename(alias2/e, alias2/e2)", rename(aliased_e, aliased_e2));
            errno = 0;
            outcome("rename(alias2/e, outer ...)", rename(aliased_e, moved2));
            errno = 0;
            outcome("rmdir(alias2/e)  [not a mp here]", rmdir(aliased_e));
            show_stat("lstat(e) after that rmdir", e, 0);
            errno = 0;
            outcome("rmdir(e)  [still a mp outside]", rmdir(e));
            umount(alias2);
            umount(e);
            rmdir(alias2);
            rmdir(e);
            rmdir(b2);
        }
    }

    // The last corner, and the one that decides where the refusal sits in the
    // kernel: a caller who *also* lacks permission on the directory holding the
    // mount point. The directory is 0555 and root's, the child is nobody, so
    // the two rules are both violated and the errno says which one Linux asks
    // first.
    printf("\n== 9. the refusal against the permission check, for an unprivileged caller\n");
    {
        char p[160], pm[160], p_other[160];
        snprintf(p, sizeof p, "%s/p", base);
        snprintf(pm, sizeof pm, "%s/p/m", base);
        snprintf(p_other, sizeof p_other, "%s/p/other", base);
        mkdir(p, 0755);
        mkdir(pm, 0755);
        if (mount("tmpfs", pm, "tmpfs", 0, "mode=0705") != 0) {
            printf("  third tree setup failed: %s\n", strerror(errno));
        } else {
            chmod(p, 0555);
            fflush(stdout);
            pid_t child = fork();
            if (child == 0) {
                setgid(65534);
                setuid(65534);
                printf("  as nobody (uid %d):\n", (int)getuid());
                errno = 0;
                outcome("rmdir(p/m)", rmdir(pm));
                errno = 0;
                outcome("unlink(p/m)", unlink(pm));
                errno = 0;
                outcome("rename(p/m, p/other)", rename(pm, p_other));
                errno = 0;
                outcome("mkdir(p/m)", mkdir(pm, 0755));
                errno = 0;
                outcome("mkdir(p/fresh)", mkdir(p_other, 0755));
                show_stat("lstat(p/m)  [the reading door]", pm, 0);
                _exit(0);
            }
            if (child > 0) {
                int status;
                waitpid(child, &status, 0);
            }
            chmod(p, 0755);
            umount(pm);
            rmdir(pm);
            rmdir(p);
        }
    }

    unlink(cf);
    unlink(tf);
    rmdir(alias);
    rmdir(d);
    rmdir(base);
    return 0;
}
