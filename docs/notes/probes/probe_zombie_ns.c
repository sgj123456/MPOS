// probe_zombie_ns.c - does a zombie still name the namespaces it made?
//
// Linux releases a task's `nsproxy` in `exit_task_namespaces`, which runs at
// the end of `do_exit` - before the task is a zombie. A program that forks a
// child which unshares a namespace and exits, and never reaps it, therefore
// leaves no namespace behind for the machine to count. This probe measures the
// two readings that show it: `/proc/<pid>/ns/<kind>` while the child is alive
// (the control) and while it is a zombie, plus the zombie's
// `/proc/<pid>/mounts`.
//
// Build: cc -O2 -o probe_zombie_ns probe_zombie_ns.c
// Run:   ./probe_zombie_ns

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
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

static void read_ns(const char *pid, const char *kind) {
    char path[128];
    snprintf(path, sizeof path, "/proc/%s/ns/%s", pid, kind);
    char buf[128];
    ssize_t n = readlink(path, buf, sizeof buf - 1);
    if (n < 0) {
        printf("%s/%s: errno=%d\n", pid, kind, errno);
        return;
    }
    buf[n] = 0;
    printf("%s/%s: %s\n", pid, kind, buf);
}

static void read_mounts(const char *pid) {
    char path[128];
    snprintf(path, sizeof path, "/proc/%s/mounts", pid);
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        printf("%s/mounts: errno=%d\n", pid, errno);
        return;
    }
    char buf[256];
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    int line = 0;
    if (n > 0) {
        char *nl = strchr(buf, '\n');
        line = nl ? (int)(nl - buf + 1) : (int)n;
    }
    printf("%s/mounts: rc=%zd errno=%d first=%.*s\n", pid, n, n < 0 ? errno : 0, line,
           buf);
}

// One text file under /proc/<pid>/: rc, errno and whether it carries NSpid.
static void read_named(const char *pid, const char *name) {
    char path[128];
    snprintf(path, sizeof path, "/proc/%s/%s", pid, name);
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        printf("%s/%s: errno=%d\n", pid, name, errno);
        return;
    }
    char buf[1024];
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    int line = 0, has_nspid = 0;
    buf[n > 0 ? n : 0] = 0;
    if (n > 0) {
        char *nl = strchr(buf, '\n');
        line = nl ? (int)(nl - buf) : (int)n;
        has_nspid = strstr(buf, "NSpid:") != NULL;
    }
    printf("%s/%s: rc=%zd errno=%d nspid=%d first=%.*s\n", pid, name, n,
           n < 0 ? errno : 0, has_nspid, line, buf);
}

// The state field of /proc/<pid>/stat, after the parenthesised command.
static char state_of(pid_t pid) {
    char path[64];
    snprintf(path, sizeof path, "/proc/%d/stat", pid);
    FILE *f = fopen(path, "r");
    if (!f)
        return '?';
    char line[512];
    if (!fgets(line, sizeof line, f))
        line[0] = 0;
    fclose(f);
    char *close = strrchr(line, ')');
    if (!close || close[1] != ' ')
        return '?';
    return close[2];
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    uid_t uid = getuid();
    int hold[2];
    int ready[2];
    if (pipe(hold) != 0 || pipe(ready) != 0) {
        printf("pipe failed errno=%d\n", errno);
        return 1;
    }
    pid_t p = fork();
    if (p == 0) {
        close(hold[1]);
        close(ready[0]);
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
        if (unshare(CLONE_NEWIPC | CLONE_NEWNS) != 0) {
            printf("child: unshare(IPC|NS) failed errno=%d\n", errno);
            _exit(2);
        }
        // The parent may read the control only once the unshares are done.
        write(ready[1], "r", 1);
        close(ready[1]);
        // Stay alive until the parent has read the live control, then leave.
        char byte;
        if (read(hold[0], &byte, 1) <= 0)
            _exit(2);
        _exit(0);
    }

    close(hold[0]);
    close(ready[1]);
    char pid[32];
    snprintf(pid, sizeof pid, "%d", p);
    // Wait for the child to be in its own namespaces, then read the control.
    char go;
    if (read(ready[0], &go, 1) != 1)
        printf("ready pipe: the child never got there\n");
    close(ready[0]);
    read_ns(pid, "ipc");
    read_ns(pid, "mnt");

    // Let it exit, and wait until the kernel reports it as a zombie.
    write(hold[1], "x", 1);
    close(hold[1]);
    for (int i = 0; i < 200; i++) {
        if (state_of(p) == 'Z')
            break;
        usleep(5000);
    }
    printf("state=%c\n", state_of(p));
    read_ns(pid, "ipc");
    read_ns(pid, "mnt");
    read_ns(pid, "user");
    read_ns(pid, "uts");
    read_ns(pid, "pid");
    read_ns(pid, "pid_for_children");
    read_ns(pid, "time_for_children");
    read_ns(pid, "net");
    read_ns(pid, "cgroup");
    read_ns(pid, "time");
    read_mounts(pid);
    read_named(pid, "mountinfo");
    read_named(pid, "cgroup");
    read_named(pid, "uid_map");
    read_named(pid, "timens_offsets");
    read_named(pid, "status");

    int status = 0;
    waitpid(p, &status, 0);
    printf("child status=0x%x\n", status);
    return 0;
}
