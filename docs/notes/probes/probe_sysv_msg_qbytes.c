/* IPC_SET's qbytes rules, measured precisely: raise without cap, lower below
 * the queued bytes, zero, and what a following IPC_STAT reads back. */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/msg.h>
#include <unistd.h>

struct big { long mtype; char mtext[9000]; };

int main(void) {
    struct big b; memset(&b, 0, sizeof b); b.mtype = 1;
    struct msqid_ds ds;
    int id = msgget(IPC_PRIVATE, 0600 | IPC_CREAT);
    printf("uid=%d\n", getuid());

    /* raise above msgmnb (16384) */
    msgctl(id, IPC_STAT, &ds);
    ds.msg_qbytes = 32768;
    int rc = msgctl(id, IPC_SET, &ds);
    int e = errno;
    msgctl(id, IPC_STAT, &ds);
    printf("raise 32768: rc=%d errno=%d readback=%lu\n", rc, e, (unsigned long)ds.msg_qbytes);

    /* lower below the queued bytes */
    msgsnd(id, &b, 8192, IPC_NOWAIT);
    msgctl(id, IPC_STAT, &ds);
    ds.msg_qbytes = 16;
    rc = msgctl(id, IPC_SET, &ds); e = errno;
    msgctl(id, IPC_STAT, &ds);
    printf("lower to 16 with 8192 queued: rc=%d errno=%d readback=%lu qnum=%lu\n",
           rc, e, (unsigned long)ds.msg_qbytes, (unsigned long)ds.msg_qnum);

    /* qbytes zero */
    msgctl(id, IPC_STAT, &ds);
    ds.msg_qbytes = 0;
    rc = msgctl(id, IPC_SET, &ds); e = errno;
    msgctl(id, IPC_STAT, &ds);
    printf("zero: rc=%d errno=%d readback=%lu\n", rc, e, (unsigned long)ds.msg_qbytes);

    /* MSG_COPY needs IPC_NOWAIT and CONFIG_CHECKPOINT_RESTORE */
    struct big r;
    rc = msgrcv(id, &r, sizeof r.mtext, 1, MSG_COPY | IPC_NOWAIT);
    e = errno;
    printf("MSG_COPY: rc=%d errno=%d (%s)\n", rc, e, strerror(e));

    msgctl(id, IPC_RMID, NULL);
    return 0;
}
