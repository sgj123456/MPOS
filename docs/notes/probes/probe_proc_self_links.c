// What *is* `/proc/self`, `/proc/thread-self` and `/proc/mounts`?
//
// `docs/uapi/` §5.2's item 37 named this as one of the three consequences of
// that pass: Linux answers a `0777` **symlink** for all three, where this
// kernel answers a directory (`MirrorDir` - a mirror of the reading process)
// for the first two and a plain file for the third. The entry says "their word
// follows from the shape and stays as it is", so the shape is what has to be
// measured before it can be made Linux's.
//
// Six things, and the third is the one a table cannot guess:
//
//   1. the `lstat` of each name: kind, the mode word, and whether `st_size` is
//      the *target's length* (which is what a symlink's size is);
//   2. the `readlink` text, exactly - the reader's pid, `<pid>/task/<tid>`, and
//      `self/mounts`;
//   3. whether the pid is the reader's number **in its own pid namespace** -
//      the same `pid_vnr` rule the namespace rung measured for `NSpid` - so the
//      probe forks into a fresh one and reads the link again;
//   4. what the name is followed *to*: a directory for the first two, a regular
//      file for `/proc/mounts`;
//   5. the `d_type` a listing reports for each name, since a directory and a
//      link are different answers to `readdir` as well;
//   6. and, as a control, that a name reached *through* the link still answers
//      what it answers today (`/proc/self/status`, `/proc/self/fd/0`).
//
//   cc -O0 -o probe_proc_self_links probe_proc_self_links.c
//   ./probe_proc_self_links            # the pid-namespace section wants root
#define _GNU_SOURCE
#include <dirent.h>
#include <sys/mount.h>
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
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
    errno = 0;
    int rc = follow ? stat(path, &st) : lstat(path, &st);
    if (rc != 0) {
        printf("  %-34s -> %s (%d)\n", label, strerror(errno), errno);
        return;
    }
    printf("  %-34s -> %-9s mode %04o size %lld ino %llu\n", label, what(st.st_mode),
           (unsigned)(st.st_mode & 07777), (long long)st.st_size,
           (unsigned long long)st.st_ino);
}

static void show_readlink(const char *label, const char *path) {
    char text[256];
    errno = 0;
    ssize_t n = readlink(path, text, sizeof text - 1);
    if (n < 0) {
        printf("  %-34s -> %s (%d)\n", label, strerror(errno), errno);
        return;
    }
    text[n] = 0;
    printf("  %-34s -> \"%s\" (len %zd)\n", label, text, n);
}

/// The kinds a `/proc` listing reports, so a symlink that is listed as a
/// directory is visible rather than merely suspected.
static void list_kind(const char *dir, const char *name) {
    DIR *d = opendir(dir);
    if (d == NULL) {
        printf("  opendir(%s): %s\n", dir, strerror(errno));
        return;
    }
    struct dirent *e;
    while ((e = readdir(d)) != NULL) {
        if (strcmp(e->d_name, name) != 0) continue;
        const char *kind = "unknown";
        switch (e->d_type) {
        case DT_DIR: kind = "DT_DIR"; break;
        case DT_LNK: kind = "DT_LNK"; break;
        case DT_REG: kind = "DT_REG"; break;
        default: break;
        }
        printf("  %-34s -> d_type %s (%d)\n", name, kind, (int)e->d_type);
        break;
    }
    closedir(d);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);

    printf("== 1. the shape, as lstat answers it\n");
    show_stat("lstat(/proc/self)", "/proc/self", 0);
    show_stat("lstat(/proc/thread-self)", "/proc/thread-self", 0);
    show_stat("lstat(/proc/mounts)", "/proc/mounts", 0);

    printf("\n== 2. the target text, as readlink answers it\n");
    show_readlink("readlink(/proc/self)", "/proc/self");
    show_readlink("readlink(/proc/thread-self)", "/proc/thread-self");
    show_readlink("readlink(/proc/mounts)", "/proc/mounts");
    printf("  (getpid %d, gettid %ld)\n", (int)getpid(), (long)syscall(SYS_gettid));

    printf("\n== 3. what each name is followed to\n");
    show_stat("stat(/proc/self)", "/proc/self", 1);
    show_stat("stat(/proc/thread-self)", "/proc/thread-self", 1);
    show_stat("stat(/proc/mounts)", "/proc/mounts", 1);

    printf("\n== 4. the kind a listing reports\n");
    list_kind("/proc", "self");
    list_kind("/proc", "thread-self");
    list_kind("/proc", "mounts");

    printf("\n== 5. a name reached *through* the link (the controls)\n");
    {
        char buf[128];
        int fd = open("/proc/self/status", O_RDONLY);
        if (fd < 0) {
            printf("  open(/proc/self/status): %s (%d)\n", strerror(errno), errno);
        } else {
            ssize_t n = read(fd, buf, sizeof buf - 1);
            int nl = 0;
            for (ssize_t i = 0; i < n && i < (ssize_t)sizeof buf - 1; i++)
                if (buf[i] == '\n') { nl = (int)i; break; }
            buf[nl > 0 ? (size_t)nl : 0] = 0;
            printf("  %-34s -> \"%s\"\n", "open(/proc/self/status)", buf);
            close(fd);
        }
    }
    show_readlink("readlink(/proc/self/fd/0)", "/proc/self/fd/0");
    show_stat("stat(/proc/self/fd/0)", "/proc/self/fd/0", 0);
    show_readlink("readlink(/proc/self/exe)", "/proc/self/exe");

    printf("\n== 6. the number is the reader's, in its own pid namespace\n");
    if (geteuid() != 0) {
        printf("  skip: unshare(CLONE_NEWPID) wants root\n");
        return 0;
    }
    fflush(stdout);
    pid_t child = fork();
    if (child == 0) {
        if (unshare(CLONE_NEWPID) != 0) {
            printf("  unshare(CLONE_NEWPID): %s (%d)\n", strerror(errno), errno);
            _exit(0);
        }
        pid_t inner = fork();
        if (inner == 0) {
            printf("  inside, getpid() is %d\n", (int)getpid());
            show_readlink("  readlink(/proc/self)  [the host's mount]", "/proc/self");
            show_readlink("  readlink(/proc/thread-self)", "/proc/thread-self");
            // The rule the number follows is not "the reader's namespace" but
            // "the namespace the *procfs mount* was made for": mount a fresh
            // /proc from inside and read the same name there.
            mkdir("/tmp/probe-proc-ns", 0755);
            if (mount("proc", "/tmp/probe-proc-ns", "proc", 0, NULL) != 0) {
                printf("  mount -t proc inside: %s (%d)\n", strerror(errno), errno);
            } else {
                show_readlink("  readlink(fresh mount's self)", "/tmp/probe-proc-ns/self");
                show_readlink("  readlink(fresh mount's thread-self)",
                              "/tmp/probe-proc-ns/thread-self");
                umount("/tmp/probe-proc-ns");
            }
            rmdir("/tmp/probe-proc-ns");
            _exit(0);
        }
        int status = 0;
        waitpid(inner, &status, 0);
        _exit(0);
    }
    if (child > 0) {
        int status = 0;
        waitpid(child, &status, 0);
    }
    return 0;
}
