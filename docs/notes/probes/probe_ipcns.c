#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <unistd.h>
#include <mqueue.h>
#include <sys/ipc.h>
#include <sys/msg.h>
#include <sys/shm.h>
#include <sys/sem.h>
#include <sys/wait.h>
#include <sys/syscall.h>

struct m { long t; char b[16]; };

static int write_file(const char *path, const char *text) {
    int fd = open(path, O_WRONLY);
    if (fd < 0) return -1;
    int r = write(fd, text, strlen(text)) == (ssize_t)strlen(text) ? 0 : -1;
    close(fd);
    return r;
}
static void ns_text(const char *tag) {
    char buf[128] = {0};
    ssize_t n = readlink("/proc/self/ns/ipc", buf, sizeof buf - 1);
    printf("%-26s %s\n", tag, n > 0 ? buf : "(none)");
}
static long msgctl_rc(int id, int cmd, struct msqid_ds *ds) {
    errno = 0;
    long r = msgctl(id, cmd, ds);
    return r;
}
static void show(const char *what, long rc) {
    int e = errno;
    printf("%-40s rc=%ld errno=%d (%s)\n", what, rc, e, strerror(e));
}
int main(void) {
    if (unshare(CLONE_NEWUSER) != 0) { printf("userns: %d\n", errno); return 1; }
    write_file("/proc/self/setgroups", "deny");
    write_file("/proc/self/uid_map", "0 1000 1");
    write_file("/proc/self/gid_map", "0 1000 1");
    printf("inside userns: euid=%d\n", geteuid());
    ns_text("initial ipc ns");

    struct msqid_ds ds;
    int keyed = msgget(0x4d504f53, 0600 | IPC_CREAT);
    int priv = msgget(IPC_PRIVATE, 0600 | IPC_CREAT);
    int shm = shmget(0x4d504f53, 4096, 0600 | IPC_CREAT);
    int sem = semget(0x4d504f53, 1, 0600 | IPC_CREAT);
    printf("outer: keyed=%d priv=%d shm=%d sem=%d\n", keyed, priv, shm, sem);
    long rc = msgctl_rc(keyed, IPC_STAT, &ds); show("outer keyed IPC_STAT", rc);

    errno = 0;
    mqd_t mq = mq_open("/probens", O_CREAT | O_RDWR, 0600, NULL);
    printf("outer mq_open -> %d errno=%d\n", (int)mq, errno);

    int back = open("/proc/self/ns/ipc", O_RDONLY);
    errno = 0;
    int u = unshare(CLONE_NEWIPC);
    printf("unshare(CLONE_NEWIPC) -> %d errno=%d\n", u, errno);
    ns_text("after unshare");

    rc = msgctl_rc(keyed, IPC_STAT, &ds);  show("old keyed IPC_STAT inside", rc);
    rc = msgctl_rc(priv, IPC_STAT, &ds);   show("old priv IPC_STAT inside", rc);
    errno = 0;
    int gone = msgget(0x4d504f53, 0600);   printf("%-40s rc=%d errno=%d (%s)\n", "same key, no IPC_CREAT, inside", gone, errno, strerror(errno));
    int again = msgget(0x4d504f53, 0600 | IPC_CREAT);
    int fresh = msgget(IPC_PRIVATE, 0600 | IPC_CREAT);
    printf("inside: same key -> %d (outer %d), IPC_PRIVATE -> %d (outer %d)\n", again, keyed, fresh, priv);
    errno = 0;
    int shm2 = shmget(0x4d504f53, 4096, 0600);
    printf("%-40s rc=%d errno=%d (%s)\n", "same shm key, no IPC_CREAT, inside", shm2, errno, strerror(errno));
    errno = 0;
    int sem2 = semget(0x4d504f53, 1, 0600);
    printf("%-40s rc=%d errno=%d (%s)\n", "same sem key, no IPC_CREAT, inside", sem2, errno, strerror(errno));

    errno = 0;
    mqd_t mq2 = mq_open("/probens", O_RDWR);
    printf("inner mq_open(no O_CREAT) -> %d errno=%d (%s)\n", (int)mq2, errno, strerror(errno));
    errno = 0;
    mqd_t mq3 = mq_open("/probens", O_CREAT | O_RDWR, 0600, NULL);
    printf("inner mq_open(O_CREAT) -> %d errno=%d\n", (int)mq3, errno);

    {
        FILE *f = popen("cat /proc/sysvipc/msg | wc -l; cat /proc/sysvipc/shm | wc -l; cat /proc/sysvipc/sem | wc -l", "r");
        char l[3][64] = {{0}};
        if (f) { for (int i = 0; i < 3 && fgets(l[i], 64, f); i++) ; pclose(f); }
        printf("/proc/sysvipc lines inside (msg/shm/sem): %s %s %s", l[0], l[1], l[2]);
    }

    pid_t c = fork();
    if (c == 0) {
        struct msqid_ds d2;
        int r = msgctl(again, IPC_STAT, &d2) == 0;
        _exit(r ? 0 : 1);
    }
    int st = 0; waitpid(c, &st, 0);
    printf("fork child sees the same namespace -> %s\n", WIFEXITED(st) && WEXITSTATUS(st) == 0 ? "yes" : "no");

    /* clone(CLONE_NEWIPC) through the raw syscall: the child gets a new one */
    {
        static char stack[1 << 16];
        pid_t k = syscall(SYS_clone, CLONE_NEWIPC | SIGCHLD, stack + sizeof stack, 0, 0, 0);
        if (k == 0) {
            /* inside the child: a fresh namespace, so the outer key is gone */
            struct msqid_ds d2;
            int visible = msgctl(keyed, IPC_STAT, &d2) == 0;
            int mine = msgget(0x4d504f53, 0600);
            _exit(visible ? 2 : (mine == -1 ? 0 : 3));
        }
        int ks = 0; waitpid(k, &ks, 0);
        int code = WIFEXITED(ks) ? WEXITSTATUS(ks) : -1;
        printf("clone(CLONE_NEWIPC) child: fresh ns -> %s (code %d)\n",
               code == 0 ? "yes" : code == 2 ? "no, saw the parent's" : code == 3 ? "no, key existed" : "?", code);
        struct msqid_ds d3;
        printf("parent still sees its own key -> %s\n", msgctl(again, IPC_STAT, &d3) == 0 ? "yes" : "no");
    }

    errno = 0;
    int s = setns(back, 0);
    printf("setns(back, 0) -> %d errno=%d (%s)\n", s, errno, strerror(errno));
    ns_text("after setns attempt");
    errno = 0;
    int s2 = setns(back, CLONE_NEWIPC);
    printf("setns(back, CLONE_NEWIPC) -> %d errno=%d (%s)\n", s2, errno, strerror(errno));
    return 0;
}
