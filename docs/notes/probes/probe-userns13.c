/* Can a child born by `clone(CLONE_NEWUSER)` write its own map, and does it
 * still do so when its parent has emptied its capability sets first?
 *
 * Usage: probe-userns13 [drop]
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int wr(const char *p, const char *t) {
    int fd = open(p, O_WRONLY);
    if (fd < 0) return -errno;
    ssize_t n = write(fd, t, strlen(t));
    int e = errno;
    close(fd);
    return n < 0 ? -e : 0;
}

static int setcaps(unsigned lo, unsigned hi) {
    struct {
        unsigned version;
        int pid;
    } h = {0x20080522, 0};
    unsigned d[6] = {lo, lo, 0, hi, hi, 0};
    return (int)syscall(SYS_capset, &h, d);
}

int main(int argc, char **argv) {
    int drop = argc > 1;
    int outer = getuid();
    printf("uid=%d drop=%d\n", outer, drop);
    int p[2];
    if (pipe(p) != 0) return 1;
    if (drop) {
        int c = setcaps(0, 0);
        printf("  drop capset=%d\n", c);
    }
    long child = syscall(SYS_clone, 0x10000000 | 17, 0L, 0L, 0L, 0L);
    if (child == 0) {
        close(p[0]);
        char line[64];
        snprintf(line, sizeof line, "7 %d 1\n", outer);
        int u = wr("/proc/self/uid_map", line);
        int sg = wr("/proc/self/setgroups", "deny\n");
        int g = wr("/proc/self/gid_map", line);
        char out[64];
        snprintf(out, sizeof out, "child-write uid=%d sg=%d gid=%d now=%d\n", u, sg, g, getuid());
        (void)!write(p[1], out, strlen(out));
        _exit(0);
    }
    close(p[1]);
    char buf[128];
    int n = read(p[0], buf, sizeof buf - 1);
    buf[n > 0 ? n : 0] = 0;
    printf("  %s", buf);
    int st = 0;
    waitpid(child, &st, 0);
    return 0;
}
