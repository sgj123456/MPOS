// What a growing `fallocate` does to a regular file besides making it longer:
// the set-id bits, the timestamps, and the two node flags that refuse a write.
//
// This kernel's `fallocate` reaches the inode's `truncate` directly, so it
// passes none of the three doors a `ftruncate` passes: `may_alter` (immutable,
// append-only), `remove_privs` (the set-id bits) and the IN_MODIFY event. The
// question this probe answers is which of those three Linux actually applies on
// this path - the bits and the flags are the two that a caller can see.
//
// `fallocate` IS a write for the set-id question, or it is not; that is the
// measurement. Timestamps are set to a known old value first so "updated" and
// "kept" are one comparison apart.

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static char path_buf[512] = "/tmp/probe_fallocate_target";
static const char *path = path_buf;

static long raw_fallocate(int fd, int mode, off_t off, off_t len) {
    return syscall(SYS_fallocate, fd, mode, off, len);
}

static int chattr(const char *flags) {
    char cmd[640];
    snprintf(cmd, sizeof cmd, "chattr %s %s 2>/dev/null", flags, path);
    return system(cmd);
}

static void report(const char *label) {
    struct stat st;
    if (stat(path, &st) != 0) { perror("stat"); return; }
    printf("  [%s] mode=%04o size=%lld mtime=%lld ctime=%lld\n", label,
           st.st_mode & 07777, (long long)st.st_size, (long long)st.st_mtime,
           (long long)st.st_ctime);
}

// A file with the mode and the bytes asked for, its times pinned to 1000000000
// so a write that touches them is visible as a number that changed.
static int make(const char *mode_str, int bytes) {
    // A previous run may have left the flags on the file, and then `unlink` is
    // EPERM and the next `open` reopens the old inode. Clear them first.
    chattr("-i -a");
    if (unlink(path) != 0 && errno != ENOENT) { perror("unlink"); exit(1); }
    int fd = open(path, O_CREAT | O_RDWR | O_TRUNC, 0644);
    if (fd < 0) { perror("open"); exit(1); }
    if (bytes && write(fd, "seed", bytes) != bytes) { perror("write"); exit(1); }
    close(fd);
    if (chmod(path, (mode_t)strtol(mode_str, NULL, 8)) != 0) { perror("chmod"); exit(1); }
    struct timespec ts[2] = {{1000000000, 0}, {1000000000, 0}};
    if (utimensat(AT_FDCWD, path, ts, 0) != 0) { perror("utimensat"); exit(1); }
    return 0;
}

static int reopen(void) {
    int fd = open(path, O_RDWR);
    if (fd < 0) { perror("reopen"); exit(1); }
    return fd;
}

// A: the plain growing call, on a set-uid file.
static void scen_a(void) {
    make("4755", 4);
    report("before");
    int fd = reopen();
    errno = 0;
    long rv = raw_fallocate(fd, 0, 0, 8192);
    printf("  fallocate(mode=0, 0, 8192) ret=%ld errno=%d\n", rv, errno);
    close(fd);
    report("after ");
}

// B: KEEP_SIZE past the end. Blocks are allocated, the size does not move.
static void scen_b(void) {
    make("4755", 4);
    report("before");
    int fd = reopen();
    errno = 0;
    long rv = raw_fallocate(fd, FALLOC_FL_KEEP_SIZE, 0, 8192);
    printf("  fallocate(KEEP_SIZE, 0, 8192) ret=%ld errno=%d\n", rv, errno);
    close(fd);
    report("after ");
}

// C: a range that starts past the end - the size jumps to offset+len.
static void scen_c(void) {
    make("4755", 4);
    report("before");
    int fd = reopen();
    errno = 0;
    long rv = raw_fallocate(fd, 0, 4096, 4096);
    printf("  fallocate(mode=0, 4096, 4096) ret=%ld errno=%d\n", rv, errno);
    close(fd);
    report("after ");
}

// D: KEEP_SIZE past the end - nothing about the file's length changes.
static void scen_d(void) {
    make("4755", 4);
    report("before");
    int fd = reopen();
    errno = 0;
    long rv = raw_fallocate(fd, FALLOC_FL_KEEP_SIZE, 4096, 4096);
    printf("  fallocate(KEEP_SIZE, 4096, 4096) ret=%ld errno=%d\n", rv, errno);
    close(fd);
    report("after ");
}

// E: a range already inside the file - no growth at all.
static void scen_e(void) {
    make("4755", 16);
    report("before");
    int fd = reopen();
    errno = 0;
    long rv = raw_fallocate(fd, 0, 0, 8);
    printf("  fallocate(mode=0, 0, 8) on a 16-byte file ret=%ld errno=%d\n", rv, errno);
    close(fd);
    report("after ");
}

// F: the set-group-id half, on a file that has the group-execute bit.
static void scen_f(void) {
    make("2755", 4);
    report("before");
    int fd = reopen();
    errno = 0;
    long rv = raw_fallocate(fd, 0, 0, 8192);
    printf("  fallocate(mode=0, 0, 8192) ret=%ld errno=%d\n", rv, errno);
    close(fd);
    report("after ");
}

// G: an immutable file. This is `may_alter`'s question, and `chattr` needs a
// privilege the probe may not have - reported either way.
static void scen_g(void) {
    make("4755", 4);
    if (chattr("+i") != 0) {
        printf("  chattr unavailable or refused - skipped\n");
        return;
    }
    struct stat st;
    if (stat(path, &st) != 0 || !(st.st_mode & 0)) { /* the flag is invisible in mode */ }
    report("before");
    int fd = open(path, O_RDWR);
    if (fd < 0) {
        printf("  open(O_RDWR) on the immutable file: errno=%d (%d=EACCES/%d=EPERM)\n",
               errno, EACCES, EPERM);
    } else {
        errno = 0;
        long rv = raw_fallocate(fd, 0, 0, 8192);
        printf("  fallocate on the immutable file ret=%ld errno=%d (1=EPERM)\n", rv, errno);
        close(fd);
    }
    report("after ");
    if (chattr("-i") != 0) {}
}

// H: the same call as root, where CAP_FSETID is held - the bits are expected to
// stay, which is what says the stripping is a capability rule and not a mode
// rewrite.
static void scen_h(void) {
    if (geteuid() != 0) {
        printf("  not root - skipped\n");
        return;
    }
    make("4755", 4);
    report("before");
    int fd = reopen();
    errno = 0;
    long rv = raw_fallocate(fd, 0, 0, 8192);
    printf("  fallocate(mode=0, 0, 8192) ret=%ld errno=%d\n", rv, errno);
    close(fd);
    report("after ");
}

// I: the append-only flag: Linux refuses a write that is not at the end, and a
// fallocate past the end is a write at the end - measured, not assumed. The
// file must be opened O_APPEND: that flag also refuses `O_RDWR`.
static void scen_i(void) {
    make("4755", 4);
    if (chattr("+a") != 0) {
        printf("  chattr unavailable or refused - skipped\n");
        return;
    }
    int fd = open(path, O_WRONLY | O_APPEND);
    if (fd < 0) {
        printf("  open(O_WRONLY|O_APPEND) errno=%d (1=EPERM)\n", errno);
        chattr("-a");
        return;
    }
    errno = 0;
    long rv = raw_fallocate(fd, 0, 0, 8192);
    printf("  fallocate on the append-only file ret=%ld errno=%d (1=EPERM)\n", rv, errno);
    close(fd);
    report("after ");
    if (chattr("-a") != 0) {}
}

// J: the descriptor is opened first and the file turns immutable afterwards -
// the case `may_alter` exists for. A privileged scenario: `chattr` needs the
// flag, and the fd has to outlive it.
static void scen_j(void) {
    make("4755", 4);
    int fd = reopen(); // opened before the flag, so the open itself succeeds
    if (chattr("+i") != 0) {
        printf("  chattr unavailable or refused - skipped\n");
        close(fd);
        return;
    }
    errno = 0;
    long rv = raw_fallocate(fd, 0, 0, 8192);
    printf("  fallocate on a fd opened before `chattr +i` ret=%ld errno=%d "
           "(1=EPERM)\n", rv, errno);
    close(fd);
    report("after ");
    if (chattr("-i") != 0) {}
}

// K: append-only and a range that is *not* an append - inside the file. The
// question is whether the flag gates the call by "is this an append?" or not at
// all, and `may_alter` answers the first way.
static void scen_k(void) {
    make("0644", 16);
    if (chattr("+a") != 0) {
        printf("  chattr unavailable or refused - skipped\n");
        return;
    }
    int fd = open(path, O_WRONLY | O_APPEND);
    if (fd < 0) {
        printf("  open(O_WRONLY|O_APPEND) errno=%d (1=EPERM)\n", errno);
        chattr("-a");
        return;
    }
    errno = 0;
    long rv = raw_fallocate(fd, 0, 0, 8);
    printf("  fallocate(mode=0, 0, 8) inside a 16-byte append-only file "
           "ret=%ld errno=%d (1=EPERM)\n", rv, errno);
    close(fd);
    report("after ");
    chattr("-a");
}

int main(int argc, char **argv) {
    // A directory argument moves the target: the ext4 tree under `/home` and the
    // tmpfs at `/tmp` do not answer the same way, and the filesystem this
    // measures for is the ext4 one.
    if (argc > 2) snprintf(path_buf, sizeof path_buf, "%s/probe_fallocate_target", argv[2]);
    printf("uid=%d euid=%d target=%s\n\n", getuid(), geteuid(), path);
    struct { const char *name; void (*f)(void); } s[] = {
        {"A: grow, set-uid file, mode 0", scen_a},
        {"B: grow, set-uid file, KEEP_SIZE", scen_b},
        {"C: grow from past the end, mode 0", scen_c},
        {"D: grow from past the end, KEEP_SIZE", scen_d},
        {"E: a range inside the file", scen_e},
        {"F: grow, set-gid file", scen_f},
        {"G: fallocate on an immutable file", scen_g},
        {"H: the same call as root", scen_h},
        {"I: fallocate on an append-only file", scen_i},
        {"J: immutable after the open", scen_j},
        {"K: a range inside an append-only file", scen_k},
    };
    for (unsigned i = 0; i < sizeof s / sizeof s[0]; i++) {
        // An argument names one scenario by its letter, so the privileged ones
        // can be run under `sudo` without re-running the unprivileged set with
        // CAP_FSETID held.
        if (argc > 1 && argv[1][0] != '*' && s[i].name[0] != argv[1][0]) continue;
        printf("== %s\n", s[i].name);
        fflush(stdout);
        s[i].f();
        printf("\n");
    }
    unlink(path);
    return 0;
}
