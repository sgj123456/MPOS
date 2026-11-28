#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <unistd.h>
#include <sys/ipc.h>
#include <sys/msg.h>
#include <sys/wait.h>
#include <sys/syscall.h>
#include <linux/sched.h>

#define KEY 0x4d504e53
#define MSQ_CBYTES 72

static int wf(const char *p, const char *t) {
    int fd = open(p, O_WRONLY); if (fd < 0) return -1;
    int r = write(fd, t, strlen(t)) == (ssize_t)strlen(t) ? 0 : -1; close(fd); return r;
}
struct m { long t; char b[8]; };

/* The child runs on a stack of its own inside a *copied* address space (no
   CLONE_VM, like fork), so only raw syscalls are used: no stdio, no malloc. */
struct verdict { char key_absent; char fresh_zero; char empty; };

static void child_body(int out) {
    struct verdict v = {0, 0, 0};
    long r1 = syscall(SYS_msgget, KEY, 0600);
    v.key_absent = (r1 == -1);
    long r2 = syscall(SYS_msgget, KEY, 0600 | IPC_CREAT);
    v.fresh_zero = (r2 == 0);
    unsigned char bytes[128];
    (void)bytes;
    if (r2 >= 0) {
        struct msqid_ds ds;
        memset(&ds, 0, sizeof ds);
        if (syscall(SYS_msgctl, r2, IPC_STAT, &ds) == 0) {
            unsigned long cb;
            memcpy(&cb, ((char *)&ds) + MSQ_CBYTES, sizeof cb);
            v.empty = (cb == 0);
        }
    }
    syscall(SYS_write, out, &v, sizeof v);
    syscall(SYS_exit_group, 0);
    for (;;) {}
}

int main(void) {
    if (unshare(CLONE_NEWUSER) != 0) { printf("userns: %d\n", errno); return 1; }
    wf("/proc/self/setgroups", "deny"); wf("/proc/self/uid_map", "0 1000 1"); wf("/proc/self/gid_map", "0 1000 1");
    setgid(0); setuid(0);
    if (unshare(CLONE_NEWIPC) != 0) { printf("ipcns: %d\n", errno); return 1; }

    int q0 = msgget(KEY, 0600 | IPC_CREAT);
    struct m one = {1, "x"};
    msgsnd(q0, &one, 1, 0);
    struct msqid_ds ds; msgctl(q0, IPC_STAT, &ds);
    printf("parent queue id=%d cbytes=%lu\n", q0, (unsigned long)ds.msg_cbytes);

    int p[2]; pipe(p);
    pid_t c = syscall(SYS_clone, CLONE_NEWIPC | SIGCHLD, 0, 0, 0, 0);
    if (c == 0) { close(p[0]); child_body(p[1]); }
    close(p[1]);
    struct verdict v; ssize_t n = read(p[0], &v, sizeof v);
    int st = 0; waitpid(c, &st, 0);
    printf("clone(CLONE_NEWIPC): n=%zd absent=%d fresh_zero=%d empty=%d exited=%d\n",
           n, v.key_absent, v.fresh_zero, v.empty, WIFEXITED(st));

    msgctl(q0, IPC_STAT, &ds);
    printf("parent after: id=%d cbytes=%lu qnum=%lu (its own queue unmoved)\n", q0,
           (unsigned long)ds.msg_cbytes, (unsigned long)ds.msg_qnum);
    long again = msgget(KEY, 0600);
    printf("parent key still resolves to %ld (was %d)\n", again, q0);

    /* clone3: the flag in a field of its own */
    struct clone_args ca; memset(&ca, 0, sizeof ca);
    ca.flags = CLONE_NEWIPC; ca.exit_signal = SIGCHLD;
    ca.stack = 0; ca.stack_size = 0;
    int p2[2]; pipe(p2);
    long c2 = syscall(SYS_clone3, &ca, sizeof ca);
    if (c2 == 0) { close(p2[0]); child_body(p2[1]); }
    close(p2[1]);
    struct verdict v2; ssize_t n2 = read(p2[0], &v2, sizeof v2);
    int st2 = 0; waitpid((pid_t)c2, &st2, 0);
    printf("clone3(CLONE_NEWIPC): n=%zd absent=%d fresh_zero=%d empty=%d exited=%d\n",
           n2, v2.key_absent, v2.fresh_zero, v2.empty, WIFEXITED(st2));

    /* a thread with a namespace of its own: Linux serves it, this kernel says EOPNOTSUPP */
    msgctl(q0, IPC_RMID, NULL);
    return 0;
}
