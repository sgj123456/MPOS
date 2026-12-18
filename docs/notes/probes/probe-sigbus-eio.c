/*
 * What does Linux raise when a *mapped* page's read fails with EIO?
 *
 * This is the measurement behind `docs/BUGS.md` BUG-001. The kernel's page
 * source (`src/vfs/filepages.rs`) has one row for "the object has no such
 * page" (`SIGBUS`/`BUS_ADRERR`) and one for "the read itself failed", and
 * today it sends the failed read down the second one - which ends as
 * `SIGSEGV`. Linux's own answer for the failed read is what is measured here,
 * because a guess is exactly what the row refuses to rest on.
 *
 * The instrument is a FUSE filesystem: FUSE is the one way an unprivileged
 * process can make a read of a *mapped* page fail on demand. The mount serves
 * one two-page file whose first page reads fine and whose second page answers
 * `EIO`, so a touch at an offset inside the second page takes the failure on
 * a page nobody has read yet.
 *
 * Four subjects, each its own record:
 *   A. `MAP_PRIVATE` + read  - the private mapping's read
 *   B. `MAP_PRIVATE` + write - a private write must fill the page from the
 *                              file first, so it takes the same read
 *   C. `MAP_SHARED` + read   - the shared read, the one whose EIO is the file's
 *   D. a page that reads fine - the contrast, so a record from A-C is not
 *                              mistaken for "a fault that always happens"
 *
 * Needs: libfuse3, a writable `/dev/fuse`, `fusermount3`. No root.
 *
 *   cc -O0 -Wall -o probe-sigbus-eio probe-sigbus-eio.c $(pkg-config --cflags --libs fuse3)
 *   ./probe-sigbus-eio build/sigbus-eio
 *
 * Prints one `=== SUBJECT` block per case and, inside the faulting child,
 * `=== FAULT sig=… si_code=… si_addr=…`. A subject that exits without a
 * `FAULT` line never faulted, and that is a different answer.
 */
#define FUSE_USE_VERSION 31

#include <errno.h>
#include <fcntl.h>
#include <fuse3/fuse.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 4096UL
/* Three pages: the first two read, the third answers EIO. The failing page
 * must be **inside** the object, or a short read would make the fault a
 * "past the end" one - a different answer (`BUS_ADRERR`) that the mount
 * produced on the first draft of this probe. */
#define FILE_LEN (3 * PAGE)
#define FAIL_FROM (2 * PAGE)

/* The mountpoint, so the measuring children can name the file. */
static char g_mount[4096];

static int fs_getattr(const char *path, struct stat *st, struct fuse_file_info *fi)
{
    (void)fi;
    memset(st, 0, sizeof(*st));
    if (strcmp(path, "/") == 0) {
        st->st_mode = S_IFDIR | 0755;
        st->st_nlink = 2;
        return 0;
    }
    if (strcmp(path, "/f") == 0) {
        st->st_mode = S_IFREG | 0644;
        st->st_nlink = 1;
        st->st_size = FILE_LEN;
        return 0;
    }
    return -ENOENT;
}

static int fs_open(const char *path, struct fuse_file_info *fi)
{
    (void)fi;
    return strcmp(path, "/f") == 0 ? 0 : -ENOENT;
}

/* Every read of the *second* page fails. Nothing reads it before the fault
 * this probe is about, so no page cache entry can answer instead. */
static int fs_read(const char *path, char *buf, size_t size, off_t off,
                   struct fuse_file_info *fi)
{
    (void)path;
    (void)fi;
    /* A request that **reaches** the failing page fails; only a request
     * answered short would turn the next page's fault into `BUS_ADRERR`,
     * because a short read reads as end-of-file. This is the difference
     * the probe exists to separate: page 2 is inside the object's length
     * and its read *fails*, which is not the same fact as "no such page". */
    if (off + (off_t)size > (off_t)FAIL_FROM) {
        fprintf(stderr, "    [fs] read off=%lld size=%zu -> EIO (reaches page 2)\n",
                (long long)off, size);
        return -EIO;
    }
    size_t n = size;
    memset(buf, 0, n);
    fprintf(stderr, "    [fs] read off=%lld size=%zu -> %zu zeros\n",
            (long long)off, size, n);
    return (int)n;
}

static int fs_readdir(const char *path, void *buf, fuse_fill_dir_t filler,
                      off_t off, struct fuse_file_info *fi,
                      enum fuse_readdir_flags flags)
{
    (void)off;
    (void)fi;
    (void)flags;
    if (strcmp(path, "/") != 0) {
        return -ENOENT;
    }
    filler(buf, ".", NULL, 0, 0);
    filler(buf, "..", NULL, 0, 0);
    filler(buf, "f", NULL, 0, 0);
    return 0;
}

static struct fuse_operations ops = {
    .getattr = fs_getattr,
    .open = fs_open,
    .read = fs_read,
    .readdir = fs_readdir,
};

/* The child's handler: it reports the record and exits, because a process
 * that repaired the page would hide the answer. `_exit` from a handler is
 * safe here - the record is already on stderr. */
static void on_signal(int sig, siginfo_t *info, void *ctx)
{
    (void)ctx;
    fprintf(stderr, "=== FAULT sig=%d (%s) si_code=%d si_addr=%p\n",
            sig, strsignal(sig), info->si_code, info->si_addr);
    _exit(0);
}

/* One subject: map the file `shared` or privately with `prot`, then `touch`
 * (read or write) the byte at `off`. */
static void subject(const char *name, int prot, int shared, const char *touch,
                    off_t off)
{
    pid_t pid = fork();
    if (pid == 0) {
        char path[4096];
        snprintf(path, sizeof(path), "%s/f", g_mount);
        int fd = open(path, O_RDONLY);
        if (fd < 0) {
            fprintf(stderr, "=== SUBJECT %s: open: %s\n", name, strerror(errno));
            _exit(70);
        }
        void *p = mmap(NULL, FILE_LEN, prot,
                       (shared ? MAP_SHARED : MAP_PRIVATE), fd, 0);
        if (p == MAP_FAILED) {
            fprintf(stderr, "=== SUBJECT %s: mmap: %s\n", name, strerror(errno));
            _exit(71);
        }
        volatile char *q = (volatile char *)p + off;
        fprintf(stderr, "=== SUBJECT %s: touch %s at %p\n", name, touch, (void *)q);
        if (strcmp(touch, "read") == 0) {
            char c = *q;
            fprintf(stderr, "=== SUBJECT %s: NO FAULT (read gave %d)\n", name, c);
            _exit(72);
        }
        *q = 1;
        fprintf(stderr, "=== SUBJECT %s: NO FAULT (write succeeded)\n", name);
        _exit(73);
    }
    int status = 0;
    waitpid(pid, &status, 0);
    if (WIFSIGNALED(status)) {
        fprintf(stderr, "=== SUBJECT %s: killed by %d (%s)\n",
                name, WTERMSIG(status), strsignal(WTERMSIG(status)));
    } else if (WIFEXITED(status)) {
        fprintf(stderr, "=== SUBJECT %s: exit %d (see its own line above)\n",
                name, WEXITSTATUS(status));
    }
}

int main(int argc, char **argv)
{
    if (argc != 2) {
        fprintf(stderr, "usage: %s <workdir>\n", argv[0]);
        return 64;
    }
    /* FUSE wants an absolute mountpoint, so a relative argument is made
     * absolute here rather than left to `fusermount3` to refuse silently. */
    if (argv[1][0] == '/') {
        snprintf(g_mount, sizeof(g_mount), "%s", argv[1]);
    } else {
        char cwd[2048];
        if (getcwd(cwd, sizeof(cwd)) == NULL) {
            fprintf(stderr, "getcwd: %s\n", strerror(errno));
            return 66;
        }
        snprintf(g_mount, sizeof(g_mount), "%s/%s", cwd, argv[1]);
    }
    if (mkdir(g_mount, 0755) != 0 && errno != EEXIST) {
        fprintf(stderr, "mkdir %s: %s\n", g_mount, strerror(errno));
        return 65;
    }

    /* The filesystem runs in its own child, because `fuse_main` blocks. */
    pid_t fs = fork();
    if (fs == 0) {
        char *fargv[] = {"probe-sigbus-eio", g_mount, "-f", "-o",
                         "fsname=sigbus-eio", NULL};
        return fuse_main(5, fargv, &ops, NULL);
    }

    /* Wait for the mount: `stat` of the file answers the FUSE tree's size
     * only after the daemon has taken the mountpoint. If the daemon has
     * *exited* there is nothing to wait for, and its status is the diagnosis. */
    int mounted = 0;
    for (int i = 0; i < 500; i++) {
        char path[4096];
        snprintf(path, sizeof(path), "%s/f", g_mount);
        struct stat st;
        if (stat(path, &st) == 0 && st.st_size == (off_t)FILE_LEN) {
            mounted = 1;
            break;
        }
        int st2 = 0;
        if (waitpid(fs, &st2, WNOHANG) == fs) {
            fprintf(stderr, "the filesystem child exited early: %s\n",
                    WIFSIGNALED(st2) ? strsignal(WTERMSIG(st2)) : "status see below");
            fprintf(stderr, "  (exit %d) - it printed fuse's own reason above\n",
                    WIFEXITED(st2) ? WEXITSTATUS(st2) : -1);
            return 68;
        }
        usleep(10000);
    }
    if (!mounted) {
        fprintf(stderr, "the mount never answered after 5 s\n");
        kill(fs, SIGTERM);
        return 69;
    }

    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_sigaction = on_signal;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGBUS, &sa, NULL);
    sigaction(SIGSEGV, &sa, NULL);

    subject("A-private-read", PROT_READ, 0, "read", FAIL_FROM);
    subject("B-private-write", PROT_READ | PROT_WRITE, 0, "write", FAIL_FROM);
    subject("C-shared-read", PROT_READ, 1, "read", FAIL_FROM);
    subject("D-private-read-ok", PROT_READ, 0, "read", 0);

    kill(fs, SIGTERM);
    waitpid(fs, NULL, 0);
    return 0;
}
