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

static int wf(const char *p, const char *t) {
    int fd = open(p, O_WRONLY); if (fd < 0) return -1;
    int r = write(fd, t, strlen(t)) == (ssize_t)strlen(t) ? 0 : -1; close(fd); return r;
}
static void show(const char *what, long rc, long arg) {
    int e = errno;
    printf("%-40s arg=%-7ld rc=%-7ld errno=%d (%s)\n", what, arg, rc, e, strerror(e));
}
int main(void) {
    if (unshare(CLONE_NEWUSER) != 0) return 1;
    wf("/proc/self/setgroups", "deny"); wf("/proc/self/uid_map", "0 1000 1"); wf("/proc/self/gid_map", "0 1000 1");
    setgid(0); setuid(0);

    /* msg: make, remove, make again -> generation 1 */
    int q = msgget(IPC_PRIVATE, 0600 | IPC_CREAT);
    msgctl(q, IPC_RMID, NULL);
    q = msgget(IPC_PRIVATE, 0600 | IPC_CREAT);
    struct msqid_ds ds; msgctl(q, IPC_STAT, &ds);
    printf("msg id=%d slot=%d seq=%u\n", q, q % 32768, ds.msg_perm.__seq);
    errno = 0; long a = msgctl(q, 2, &ds);            show("MSG_STAT(id)", a, q);
    errno = 0; long b = msgctl(q % 32768, 2, &ds);    show("MSG_STAT(slot)", b, q % 32768);
    errno = 0; long c = msgctl(q, 13, &ds);           show("MSG_STAT_ANY(id)", c, q);
    errno = 0; long d = msgctl(q % 32768, 13, &ds);   show("MSG_STAT_ANY(slot)", d, q % 32768);

    int s = shmget(IPC_PRIVATE, 4096, 0600 | IPC_CREAT);
    shmctl(s, IPC_RMID, NULL);
    s = shmget(IPC_PRIVATE, 4096, 0600 | IPC_CREAT);
    struct shmid_ds sd; shmctl(s, IPC_STAT, &sd);
    printf("shm id=%d slot=%d seq=%u\n", s, s % 32768, sd.shm_perm.__seq);
    errno = 0; long e1 = shmctl(s, 11, &sd);          show("SHM_STAT(id)", e1, s);
    errno = 0; long e2 = shmctl(s % 32768, 11, &sd);  show("SHM_STAT(slot)", e2, s % 32768);
    errno = 0; long e3 = shmctl(s, 13, &sd);          show("SHM_STAT_ANY(id)", e3, s);
    errno = 0; long e4 = shmctl(s % 32768, 13, &sd);  show("SHM_STAT_ANY(slot)", e4, s % 32768);

    int m = semget(IPC_PRIVATE, 1, 0600 | IPC_CREAT);
    semctl(m, 0, IPC_RMID, 0);
    m = semget(IPC_PRIVATE, 1, 0600 | IPC_CREAT);
    struct semid_ds md; semctl(m, 0, IPC_STAT, &md);
    printf("sem id=%d slot=%d seq=%u\n", m, m % 32768, md.sem_perm.__seq);
    errno = 0; long f1 = semctl(m, 0, 18, &md);          show("SEM_STAT(id)", f1, m);
    errno = 0; long f2 = semctl(m % 32768, 0, 18, &md);  show("SEM_STAT(slot)", f2, m % 32768);
    errno = 0; long f3 = semctl(m, 0, 19, &md);          show("SEM_STAT_ANY(id)", f3, m);
    errno = 0; long f4 = semctl(m % 32768, 0, 19, &md);  show("SEM_STAT_ANY(slot)", f4, m % 32768);

    msgctl(q, IPC_RMID, NULL); shmctl(s, IPC_RMID, NULL); semctl(m, 0, IPC_RMID, 0);
    return 0;
}
