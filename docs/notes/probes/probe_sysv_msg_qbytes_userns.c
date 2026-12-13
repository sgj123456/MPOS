// probe_sysv_msg_qbytes_userns.c - whose capability may raise a SysV message
// queue's msg_qbytes?
//
// Linux's msgctl(IPC_SET) asks `capable(CAP_SYS_RESOURCE)`, which is a check
// against the **initial** user namespace - not `ns_capable(ipc_ns->user_ns,
// ...)`. The two differ for a task that has just made a user namespace of its
// own: it holds the full set there, yet must still be refused. This probe
// reads both directions on a current host:
//
//   1. plain unprivileged: raise above msgmnb -> EPERM;
//   2. inside a new user namespace (full caps there), with the queue in the
//      initial IPC namespace;
//   3. inside a new user namespace *and* a new IPC namespace.
//
// Build: cc -O2 -o probe_sysv_msg_qbytes_userns probe_sysv_msg_qbytes_userns.c
// Run:   ./probe_sysv_msg_qbytes_userns

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/msg.h>
#include <sys/types.h>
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

static void raise_once(const char *label, int id) {
    struct msqid_ds ds;
    memset(&ds, 0, sizeof ds);
    if (msgctl(id, IPC_STAT, &ds) != 0) {
        printf("%s: IPC_STAT failed errno=%d\n", label, errno);
        return;
    }
    ds.msg_qbytes = 32768;
    int rc = msgctl(id, IPC_SET, &ds);
    int e = errno;
    unsigned long back = 0;
    if (msgctl(id, IPC_STAT, &ds) == 0)
        back = (unsigned long)ds.msg_qbytes;
    printf("%s: raise 32768 rc=%d errno=%d readback=%lu\n", label, rc, e, back);
}

static void caps_line(void) {
    FILE *f = fopen("/proc/self/status", "r");
    char line[256];
    while (f && fgets(line, sizeof line, f)) {
        if (strncmp(line, "CapEff:", 7) == 0) {
            line[strcspn(line, "\n")] = 0;
            printf("  %s\n", line);
            break;
        }
    }
    if (f)
        fclose(f);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    uid_t uid = getuid();
    printf("uid=%d\n", uid);

    int id = msgget(IPC_PRIVATE, 0600 | IPC_CREAT);
    raise_once("plain initial-ipc", id);
    msgctl(id, IPC_RMID, NULL);

    pid_t p = fork();
    if (p == 0) {
        if (unshare(CLONE_NEWUSER) != 0) {
            printf("userns child: unshare(CLONE_NEWUSER) failed errno=%d\n", errno);
            _exit(2);
        }
        char map[64];
        snprintf(map, sizeof map, "0 %d 1\n", uid);
        write_file("/proc/self/setgroups", "deny");
        if (write_file("/proc/self/uid_map", map) != 0 ||
            write_file("/proc/self/gid_map", map) != 0) {
            printf("userns child: map write failed errno=%d\n", errno);
            _exit(2);
        }
        caps_line();

        int q = msgget(IPC_PRIVATE, 0600 | IPC_CREAT);
        raise_once("userns, initial-ipc", q);
        msgctl(q, IPC_RMID, NULL);

        if (unshare(CLONE_NEWIPC) != 0) {
            printf("userns child: unshare(CLONE_NEWIPC) failed errno=%d\n", errno);
            _exit(2);
        }
        int q2 = msgget(IPC_PRIVATE, 0600 | IPC_CREAT);
        raise_once("userns, own-ipc", q2);
        msgctl(q2, IPC_RMID, NULL);
        _exit(0);
    }
    int status = 0;
    waitpid(p, &status, 0);
    printf("child status=0x%x\n", status);
    return 0;
}
