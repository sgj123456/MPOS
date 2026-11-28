#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <unistd.h>
#include <sys/ipc.h>
#include <sys/msg.h>
#include <sys/shm.h>
#include <sys/sem.h>
#include <sys/wait.h>

static int wf(const char *p, const char *t) {
    int fd = open(p, O_WRONLY); if (fd < 0) return -1;
    int r = write(fd, t, strlen(t)) == (ssize_t)strlen(t) ? 0 : -1; close(fd); return r;
}
static void report(const char *what, int rc, int want) {
    int e = errno;
    printf("%-48s rc=%2d errno=%2d (%-20s) %s\n", what, rc, e, strerror(e),
           rc == 0 ? (want == 0 ? "ok" : "WRONG") : (e == want ? "ok" : "WRONG"));
}

int main(void) {
    /* Level one: this unprivileged caller's own namespace, mapped to itself. */
    if (unshare(CLONE_NEWUSER) != 0) { perror("userns 1"); return 1; }
    wf("/proc/self/setgroups", "deny");
    if (wf("/proc/self/uid_map", "0 1000 1") || wf("/proc/self/gid_map", "0 1000 1"))
        printf("level-1 map failed: %d (%s)\n", errno, strerror(errno));
    setgid(0); setuid(0);
    printf("level 1: euid=%d\n", geteuid());

    printf("mapped: uid 0 only; unmapped: everything else, 65534 included\n");

    int q = msgget(IPC_PRIVATE, 0600 | IPC_CREAT);
    struct msqid_ds ds;
    msgctl(q, IPC_STAT, &ds);
    printf("queue %d owner uid=%d gid=%d\n", q, ds.msg_perm.uid, ds.msg_perm.gid);

    errno = 0; ds.msg_perm.uid = 0; ds.msg_perm.gid = 0;
    report("msgctl IPC_SET uid=0 gid=0 (both mapped)", msgctl(q, IPC_SET, &ds), 0);
    msgctl(q, IPC_STAT, &ds);
    errno = 0; ds.msg_perm.gid = 0; ds.msg_perm.uid = 1;
    report("msgctl IPC_SET uid=1 (unmapped here)", msgctl(q, IPC_SET, &ds), EINVAL);
    msgctl(q, IPC_STAT, &ds);
    errno = 0; ds.msg_perm.uid = 9; report("msgctl IPC_SET uid=9 (unmapped)", msgctl(q, IPC_SET, &ds), EINVAL);
    msgctl(q, IPC_STAT, &ds);
    errno = 0; ds.msg_perm.uid = 0; ds.msg_perm.gid = 9;
    report("msgctl IPC_SET gid=9 (unmapped)", msgctl(q, IPC_SET, &ds), EINVAL);
    msgctl(q, IPC_STAT, &ds);
    errno = 0; ds.msg_perm.uid = 65534; report("msgctl IPC_SET uid=65534 (unmapped)", msgctl(q, IPC_SET, &ds), EINVAL);
    /* back to the creator so the order claim below can be asked */
    msgctl(q, IPC_STAT, &ds); ds.msg_perm.uid = 0; ds.msg_perm.gid = 0; msgctl(q, IPC_SET, &ds);

    /* The order (owner check before the mapping one) cannot be asked here: this
       sandbox maps one id, so no second caller identity exists. It follows
       Linux's own sequence in `ipcctl_obtain_check` -> qbytes -> `ipc_update_perm`,
       and the guest pin asks it where a two-id map is reachable (root). */

    int s = shmget(IPC_PRIVATE, 4096, 0600 | IPC_CREAT);
    struct shmid_ds sd; shmctl(s, IPC_STAT, &sd);
    errno = 0; sd.shm_perm.uid = 9; report("shmctl IPC_SET uid=9 (unmapped)", shmctl(s, IPC_SET, &sd), EINVAL);
    shmctl(s, IPC_STAT, &sd);
    errno = 0; sd.shm_perm.uid = 0; sd.shm_perm.gid = 0;
    report("shmctl IPC_SET uid=0 gid=0 (mapped)", shmctl(s, IPC_SET, &sd), 0);

    int m = semget(IPC_PRIVATE, 1, 0600 | IPC_CREAT);
    struct semid_ds md; semctl(m, 0, IPC_STAT, &md);
    errno = 0; md.sem_perm.uid = 9; report("semctl IPC_SET uid=9 (unmapped)", semctl(m, 0, IPC_SET, &md), EINVAL);
    semctl(m, 0, IPC_STAT, &md);
    errno = 0; md.sem_perm.uid = 0; md.sem_perm.gid = 0;
    report("semctl IPC_SET uid=0 gid=0 (mapped)", semctl(m, 0, IPC_SET, &md), 0);

    msgctl(q, IPC_RMID, NULL);
    shmctl(s, IPC_RMID, NULL); semctl(m, 0, IPC_RMID, 0);
    return 0;
}
