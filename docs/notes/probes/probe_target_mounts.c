// probe_target_mounts.c - does /proc/<pid>/mounts describe the *target*?
//
// Linux's mounts_open_common takes the task's mnt namespace and root at open,
// so /proc/<pid>/mounts is the target's namespace even when the reader is in
// another one; a zombie - whose nsproxy exit_task_namespaces already dropped -
// answers EINVAL, and a reaped pid ENOENT. This probe measures all four
// readings, plus the path spelling for a target that has chrooted: a mount
// is printed relative to the target's root, not the namespace's.
//
// Build: cc -O2 -o probe_target_mounts probe_target_mounts.c
// Run:   ./probe_target_mounts

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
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

// Opens /proc/<pid>/<name>, reads it, and reports rc, errno, whether the
// needle is in the body, and the line that carries it.
static void read_file(const char *what, const char *pid, const char *name,
                      const char *needle) {
    char path[160];
    snprintf(path, sizeof path, "/proc/%s/%s", pid, name);
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        printf("%s: open errno=%d\n", what, errno);
        return;
    }
    char buf[65536];
    ssize_t n = read(fd, buf, sizeof buf - 1);
    int err = errno;
    close(fd);
    if (n < 0) {
        printf("%s: read errno=%d\n", what, err);
        return;
    }
    buf[n] = 0;
    const char *found = needle ? strstr(buf, needle) : NULL;
    printf("%s: rc=%zd bytes=%zd needle=%s", what, n, n,
           needle ? (found ? "yes" : "no") : "n/a");
    if (found) {
        const char *start = found;
        while (start > buf && start[-1] != '\n')
            start--;
        const char *end = strchr(found, '\n');
        printf(" line=\"%.*s\"", end ? (int)(end - start) : 80, start);
    }
    printf("\n");
}

// Waits for the child to reach Z without reaping it.
static int wait_for_zombie(pid_t pid) {
    for (int i = 0; i < 500; i++) {
        char path[64], line[512];
        snprintf(path, sizeof path, "/proc/%d/stat", pid);
        FILE *f = fopen(path, "r");
        if (!f)
            return 0;
        if (!fgets(line, sizeof line, f))
            line[0] = 0;
        fclose(f);
        char *close = strrchr(line, ')');
        if (close && close[1] == ' ' && close[2] == 'Z')
            return 1;
        usleep(2000);
    }
    return 0;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    uid_t uid = getuid();
    char dir[64];
    snprintf(dir, sizeof dir, "/tmp/mp_target_mounts_%d", (int)getpid());
    if (mkdir(dir, 0755) != 0 && errno != EEXIST) {
        printf("mkdir failed errno=%d\n", errno);
        return 1;
    }
    char needle[64];
    snprintf(needle, sizeof needle, "tmpfs %s ", dir);

    int ready[2], go[2];
    if (pipe(ready) != 0 || pipe(go) != 0) {
        printf("pipe failed errno=%d\n", errno);
        return 1;
    }
    pid_t p = fork();
    if (p == 0) {
        close(ready[0]);
        close(go[1]);
        if (unshare(CLONE_NEWUSER) != 0) {
            printf("child: unshare(USER) errno=%d\n", errno);
            _exit(2);
        }
        char map[64];
        snprintf(map, sizeof map, "0 %d 1\n", uid);
        write_file("/proc/self/setgroups", "deny");
        if (write_file("/proc/self/uid_map", map) != 0 ||
            write_file("/proc/self/gid_map", map) != 0) {
            printf("child: map errno=%d\n", errno);
            _exit(2);
        }
        if (unshare(CLONE_NEWNS) != 0) {
            printf("child: unshare(NS) errno=%d\n", errno);
            _exit(2);
        }
        if (mount("tmpfs", dir, "tmpfs", 0, "size=1m") != 0) {
            printf("child: mount errno=%d\n", errno);
            _exit(2);
        }
        write(ready[1], "a", 1);
        char byte;
        if (read(go[0], &byte, 1) != 1)
            _exit(2);
        // Phase B: the target's root becomes /tmp, so the mount's path in its
        // own namespace is <dir>, but its path relative to its root is shorter.
        if (chroot("/tmp") != 0) {
            printf("child: chroot errno=%d\n", errno);
            _exit(2);
        }
        write(ready[1], "b", 1);
        // Phase C: exit when told, and stay a zombie until the parent reaps.
        if (read(go[0], &byte, 1) != 1)
            _exit(0);
        _exit(0);
    }
    close(ready[1]);
    close(go[0]);
    char byte;
    if (read(ready[0], &byte, 1) != 1) {
        printf("child never became ready\n");
        return 1;
    }

    char pid[32];
    snprintf(pid, sizeof pid, "%d", (int)p);
    printf("child %s, mountpoint %s\n", pid, dir);

    // The reader's own file, as the control: the child's mount must not be
    // there, or the reading proves nothing.
    read_file("self/mounts", "self", "mounts", needle);
    read_file("child/mounts (live)", pid, "mounts", needle);
    read_file("child/mountinfo (live)", pid, "mountinfo", dir);

    write(go[1], "b", 1);
    if (read(ready[0], &byte, 1) != 1) {
        printf("child never chrooted\n");
        return 1;
    }
    // After the chroot the mount's path is the one relative to the target's
    // root (/tmp), so the full path must NOT be there and the short one must.
    char short_needle[64];
    snprintf(short_needle, sizeof short_needle, "/%s",
             strrchr(dir, '/') + 1);
    read_file("child/mounts (chrooted)", pid, "mounts", short_needle);
    read_file("child/mountinfo (chrooted)", pid, "mountinfo", short_needle);

    // Phase C: zombie, no reap.
    write(go[1], "x", 1);
    close(go[1]);
    if (!wait_for_zombie(p)) {
        printf("child never became a zombie\n");
        kill(p, SIGKILL);
        waitpid(p, NULL, 0);
        return 1;
    }
    read_file("child/mounts (zombie)", pid, "mounts", dir);
    read_file("child/mountinfo (zombie)", pid, "mountinfo", dir);

    // Phase D: reaped.
    waitpid(p, NULL, 0);
    read_file("child/mounts (reaped)", pid, "mounts", dir);
    read_file("child/mountinfo (reaped)", pid, "mountinfo", dir);
    close(ready[0]);
    rmdir(dir);
    return 0;
}
