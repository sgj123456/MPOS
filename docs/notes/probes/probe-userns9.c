/* The child-side creation of `clone(CLONE_NEWUSER)`.
 *
 * `unshare(CLONE_NEWUSER)` moves the caller into an empty namespace it then
 * fills itself; `clone(CLONE_NEWUSER)` instead *creates* the child already
 * inside one. The questions this probe answers, all on a real kernel:
 *
 *   * is the child's namespace fresh (a different link from the parent's), and
 *     does its `getuid` read the overflow id because the table starts empty?
 *   * does the child hold the full capability set the instant it exists?
 *   * who may write the child's map - the parent (in the namespace's parent), or
 *     the child itself (in the namespace) - and with which line?
 *
 * Run `./probe-userns9` for the parent-writes case and
 * `./probe-userns9 child` for the child-writes case, as root and unprivileged.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static int wr(const char *path, const char *text) {
    int fd = open(path, O_WRONLY);
    if (fd < 0) return -errno;
    ssize_t n = write(fd, text, strlen(text));
    int e = errno;
    close(fd);
    return n < 0 ? -e : 0;
}

static void link_of(const char *path, char *buf, int n) {
    int r = readlink(path, buf, n - 1);
    if (r < 0) {
        snprintf(buf, n, "errno %d", errno);
        return;
    }
    buf[r] = 0;
}

/* The low and high words of `CapEff`, from the v3 two-record shape. */
static void cap_eff(unsigned *lo, unsigned *hi) {
    struct {
        unsigned version;
        int pid;
    } hdr = {0x20080522, 0};
    unsigned data[6] = {0};
    syscall(SYS_capget, &hdr, data);
    *lo = data[0];
    *hi = data[3];
}

int main(int argc, char **argv) {
    int child_writes = argc > 1 && strcmp(argv[1], "child") == 0;
    int outer = getuid();
    char mylink[64];
    link_of("/proc/self/ns/user", mylink, sizeof mylink);
    printf("uid=%d child_writes=%d parent_ns=%s\n", outer, child_writes, mylink);

    int ready[2], go[2];
    if (pipe(ready) != 0 || pipe(go) != 0) {
        perror("pipe");
        return 1;
    }
    long child = syscall(SYS_clone, 0x10000000 /* CLONE_NEWUSER */ | 17 /* SIGCHLD */, 0L, 0L,
                         0L, 0L);
    if (child == 0) {
        close(ready[0]);
        close(go[1]);
        char link[64], line[256];
        unsigned lo, hi;
        link_of("/proc/self/ns/user", link, sizeof link);
        cap_eff(&lo, &hi);
        snprintf(line, sizeof line, "before uid=%d gid=%d ns=%s capeff=%x:%x\n", getuid(), getgid(),
                 link, hi, lo);
        (void)!write(ready[1], line, strlen(line));
        char c;
        (void)!read(go[0], &c, 1);
        if (child_writes) {
            char m[64];
            snprintf(m, sizeof m, "7 %d 1\n", outer);
            int u = wr("/proc/self/uid_map", m);
            int sg = wr("/proc/self/setgroups", "deny\n");
            int g = wr("/proc/self/gid_map", m);
            snprintf(line, sizeof line, "child-write uid_map=%d setgroups=%d gid_map=%d now=%d\n", u,
                     sg, g, getuid());
        } else {
            snprintf(line, sizeof line, "after uid=%d gid=%d\n", getuid(), getgid());
        }
        (void)!write(ready[1], line, strlen(line));
        exit(0);
    }

    close(ready[1]);
    close(go[0]);
    char buf[512];
    int n = read(ready[0], buf, sizeof buf - 1);
    buf[n > 0 ? n : 0] = 0;
    printf("  parent reads: %s", buf);
    if (!child_writes) {
        char path[64], m[64];
        snprintf(m, sizeof m, "7 %d 1\n", outer);
        snprintf(path, sizeof path, "/proc/%ld/uid_map", child);
        int u = wr(path, m);
        snprintf(path, sizeof path, "/proc/%ld/setgroups", child);
        int sg = wr(path, "deny\n");
        snprintf(path, sizeof path, "/proc/%ld/gid_map", child);
        int g = wr(path, m);
        printf("  parent write uid_map=%d setgroups=%d gid_map=%d\n", u, sg, g);
    }
    (void)!write(go[1], "g", 1);
    n = read(ready[0], buf, sizeof buf - 1);
    buf[n > 0 ? n : 0] = 0;
    printf("  parent reads: %s", buf);
    int st = 0;
    waitpid(child, &st, 0);
    return 0;
}
