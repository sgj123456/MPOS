// probe_mntns_limit.c - how many mount namespaces may one user hold, and what
// does Linux answer past the limit?
//
// Linux charges every namespace kind against the caller's ucounts, and
// /proc/sys/user/max_mnt_namespaces is the per-uid ceiling (125239 on the host
// this was measured on, read outside the probe). A descriptor to
// /proc/self/ns/mnt keeps a namespace alive. A mount namespace copy carries
// every mount the caller's table holds, and an unprivileged caller cannot trim
// that table: the copied mounts stay owned by the initial user namespace and
// `umount2` answers EINVAL for them (measured: 0 of 28 detached, and bubblewrap
// drops CAP_SYS_ADMIN even in its own user namespace). So this probe carries
// the session's mounts, and the ceiling multiplies them - the memory is counted
// in the reading below (`mounts` x `held`). It pins each namespace it makes and
// keeps going until the kernel refuses, checks the clone door at the ceiling,
// and closes one descriptor to prove the count is live.
//
// Build: cc -O2 -o probe_mntns_limit probe_mntns_limit.c
// Run:   ./probe_mntns_limit

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int write_file(const char *path, const char *text) {
    int fd = open(path, O_WRONLY);
    if (fd < 0)
        return -1;
    ssize_t n = write(fd, text, strlen(text));
    close(fd);
    return n == (ssize_t)strlen(text) ? 0 : -1;
}

// The mount points /proc/self/mountinfo lists, in the caller's namespace.
static int read_mountpoints(char points[][512], int max) {
    FILE *f = fopen("/proc/self/mountinfo", "r");
    if (!f)
        return 0;
    char line[4096];
    int n = 0;
    while (n < max && fgets(line, sizeof line, f)) {
        // The mount point is the fifth space-separated field; octal escapes
        // (\040 for space) are the only ones a path can carry.
        int field = 0;
        char *p = line;
        while (*p && field < 4) {
            while (*p && *p != ' ')
                p++;
            while (*p == ' ')
                p++;
            field++;
        }
        char *end = p;
        while (*end && *end != ' ')
            end++;
        size_t len = (size_t)(end - p);
        if (len == 0 || len >= 512)
            continue;
        char *out = points[n];
        for (size_t i = 0; i < len; i++) {
            if (p[i] == '\\' && i + 3 < len && p[i + 1] >= '0' && p[i + 1] <= '7') {
                out[i] = (char)((p[i + 1] - '0') * 64 + (p[i + 2] - '0') * 8 + (p[i + 3] - '0'));
                i += 3;
            } else {
                out[i] = p[i];
            }
        }
        out[len] = 0;
        n++;
    }
    fclose(f);
    return n;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    uid_t uid = getuid();
    pid_t p = fork();
    if (p == 0) {
        // As root the initial user namespace already has CAP_SYS_ADMIN, so the
        // mount namespace is made directly and its inherited mounts can be
        // detached (they belong to the same owner). An unprivileged caller
        // must take a user namespace first - and then *cannot* detach the
        // inherited mounts, which is why the probe is run as root.
        if (getuid() != 0) {
            if (unshare(CLONE_NEWUSER) != 0) {
                printf("child: unshare(CLONE_NEWUSER) failed errno=%d\n", errno);
                _exit(2);
            }
            char map[64];
            snprintf(map, sizeof map, "0 %d 1\n", uid);
            write_file("/proc/self/setgroups", "deny");
            if (write_file("/proc/self/uid_map", map) != 0 ||
                write_file("/proc/self/gid_map", map) != 0) {
                printf("child: map write failed errno=%d\n", errno);
                _exit(2);
            }
        }
        if (unshare(CLONE_NEWNS) != 0) {
            printf("child: unshare(CLONE_NEWNS) failed errno=%d\n", errno);
            _exit(2);
        }
        struct rlimit rl;
        getrlimit(RLIMIT_NOFILE, &rl);
        rl.rlim_cur = rl.rlim_max;
        setrlimit(RLIMIT_NOFILE, &rl);

        char limit[64] = "?";
        int lfd = open("/proc/sys/user/max_mnt_namespaces", O_RDONLY);
        if (lfd >= 0) {
            ssize_t n = read(lfd, limit, sizeof limit - 1);
            if (n > 0)
                limit[n] = 0;
            close(lfd);
        }
        printf("max_mnt_namespaces=%s", limit);

        // A namespace of our own. The trim below is only possible when the
        // namespace's owner is the caller's own user namespace; unprivileged,
        // it fails and the copies carry the session's mounts.
        static char points[512][512];
        int count = read_mountpoints(points, 512);
        // Deepest first, so a mount is not detached through its child.
        for (int i = 0; i < count; i++)
            for (int j = i + 1; j < count; j++)
                if (strlen(points[j]) > strlen(points[i])) {
                    char tmp[512];
                    strcpy(tmp, points[i]);
                    strcpy(points[i], points[j]);
                    strcpy(points[j], tmp);
                }
        int detached = 0;
        for (int i = 0; i < count; i++) {
            if (strcmp(points[i], "/") == 0 || strcmp(points[i], "/proc") == 0)
                continue;
            if (umount2(points[i], MNT_DETACH) == 0)
                detached++;
        }
        // Refuse to run the long loop if the trim did not take and the table
        // is huge: every live namespace carries its mounts, and 125239 of them
        // at a few hundred bytes per `struct mount` is the host's memory.
        int left = read_mountpoints(points, 512);
        printf("mounts: %d, detached %d, left %d\n", count, detached, left);
        if (left > 64) {
            printf("child: refusing the long loop with %d mounts left\n", left);
            _exit(3);
        }

        int fresh = syscall(SYS_clone, CLONE_NEWNS | SIGCHLD, 0, 0, 0, 0);
        if (fresh == 0)
            _exit(0);
        printf("clone(CLONE_NEWNS) with room: rc=%d errno=%d\n", fresh,
               fresh < 0 ? errno : 0);
        if (fresh > 0) {
            int status = 0;
            waitpid(fresh, &status, 0);
        }

        int held = 0;
        int first = -1;
        int last = 0;
        for (;;) {
            if (unshare(CLONE_NEWNS) != 0) {
                last = errno;
                break;
            }
            int fd = open("/proc/self/ns/mnt", O_RDONLY);
            if (fd < 0) {
                last = errno;
                break;
            }
            if (first < 0)
                first = fd;
            held++;
        }
        printf("held %d mnt namespaces; unshare(CLONE_NEWNS) then errno=%d\n", held,
               last);
        int c = syscall(SYS_clone, CLONE_NEWNS | SIGCHLD, 0, 0, 0, 0);
        if (c == 0)
            _exit(0);
        printf("clone(CLONE_NEWNS) at the ceiling: rc=%d errno=%d\n", c,
               c < 0 ? errno : 0);
        if (c > 0) {
            int status = 0;
            waitpid(c, &status, 0);
        }
        int closed = close(first);
        int after_close = unshare(CLONE_NEWNS);
        printf("after closing one namespace (fd %d, rc %d): unshare rc=%d errno=%d\n",
               first, closed, after_close, after_close == 0 ? 0 : errno);
        _exit(0);
    }
    int status = 0;
    waitpid(p, &status, 0);
    printf("child status=0x%x\n", status);
    return 0;
}
