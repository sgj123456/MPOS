// probe_ipcns_limit.c - how many IPC namespaces may one user hold, and what
// does Linux answer past the limit?
//
// Linux charges every namespace kind against the caller's ucounts, and
// /proc/sys/user/max_ipc_namespaces is the per-uid ceiling. On this host the
// initial user namespace's value for uid 1000 was 125239, read outside the
// probe; read from *inside* a fresh user namespace the file showed
// 2147483647, while the charges still landed on the initial namespace's uid -
// the loop held exactly 125239. The descriptor to /proc/self/ns/ipc keeps a
// namespace alive, so the probe pins each one it makes and keeps going until
// the kernel refuses. It runs inside a user namespace of its own because
// CLONE_NEWIPC wants CAP_SYS_ADMIN, and a fresh user namespace is how an
// unprivileged caller gets it.
//
// Build: cc -O2 -o probe_ipcns_limit probe_ipcns_limit.c
// Run:   ./probe_ipcns_limit

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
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

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    uid_t uid = getuid();
    pid_t p = fork();
    if (p == 0) {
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
        struct rlimit rl;
        getrlimit(RLIMIT_NOFILE, &rl);
        rl.rlim_cur = rl.rlim_max;
        setrlimit(RLIMIT_NOFILE, &rl);

        char limit[64] = "?";
        int lfd = open("/proc/sys/user/max_ipc_namespaces", O_RDONLY);
        if (lfd >= 0) {
            ssize_t n = read(lfd, limit, sizeof limit - 1);
            if (n > 0)
                limit[n] = 0;
            close(lfd);
        }
        printf("max_ipc_namespaces=%s", limit);

        // The clone door with room left, so the shape is known to work before
        // the ceiling is what a later refusal is compared against.
        int fresh = syscall(SYS_clone, CLONE_NEWIPC | SIGCHLD, 0, 0, 0, 0);
        if (fresh == 0)
            _exit(0);
        printf("clone(CLONE_NEWIPC) with room: rc=%d errno=%d\n", fresh,
               fresh < 0 ? errno : 0);
        if (fresh > 0) {
            int status = 0;
            waitpid(fresh, &status, 0);
        }

        int held = 0;
        int first = -1;
        int last = 0;
        for (;;) {
            if (unshare(CLONE_NEWIPC) != 0) {
                last = errno;
                break;
            }
            int fd = open("/proc/self/ns/ipc", O_RDONLY);
            if (fd < 0) {
                last = errno;
                break;
            }
            if (first < 0)
                first = fd;
            held++;
        }
        printf("held %d ipc namespaces; unshare(CLONE_NEWIPC) then errno=%d\n", held,
               last);
        // The clone door at the ceiling, if the kind's limit is live-counted
        // the same way it should answer the same refusal.
        int c = syscall(SYS_clone, CLONE_NEWIPC | SIGCHLD, 0, 0, 0, 0);
        if (c == 0)
            _exit(0);
        printf("clone(CLONE_NEWIPC) at the ceiling: rc=%d errno=%d\n", c,
               c < 0 ? errno : 0);
        if (c > 0) {
            int status = 0;
            waitpid(c, &status, 0);
        }
        // The ceiling is a live count: closing the first holder of one
        // namespace returns its place. `first` is a descriptor this probe
        // opened, not a count.
        int closed = close(first);
        int after_close = unshare(CLONE_NEWIPC);
        printf("after closing one namespace (fd %d, rc %d): unshare rc=%d errno=%d\n",
               first, closed, after_close, after_close == 0 ? 0 : errno);
        _exit(0);
    }
    int status = 0;
    waitpid(p, &status, 0);
    printf("child status=0x%x\n", status);
    return 0;
}
