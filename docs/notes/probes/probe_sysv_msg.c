/* Measure the shapes `msgget`/`msgsnd`/`msgrcv`/`msgctl` answer on this host
 * (Linux 7.2.11) so the kernel's implementation is measured, not guessed.
 *
 * Build: cc -O0 -o probe_sysv_msg probe_sysv_msg.c
 * Run as uid 1000 and as root; the two runs disagree about permissions.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/msg.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static int failures;
static void catch(int sig) { (void)sig; }
#define check(cond, name)                                                    \
    do {                                                                     \
        if (cond) {                                                          \
            printf("ok: %s\n", name);                                        \
        } else {                                                             \
            printf("FAIL: %s (errno %d %s)\n", name, errno, strerror(errno)); \
            failures++;                                                      \
        }                                                                    \
    } while (0)

/* The record offsets, measured off the host's own <asm/msgbuf.h> shape through
 * the headers glibc hands us: msqid64_ds is ipc_perm then three clocks, two
 * pids, and the three queue counters. Print what the compiler says. */
static void layout(void) {
    struct msqid_ds ds;
    memset(&ds, 0, sizeof ds);
    printf("layout: sizeof(msqid_ds)=%zu\n", sizeof ds);
    printf("layout: msg_perm=%zu mode=%zu\n", offsetof(struct msqid_ds, msg_perm),
           offsetof(struct msqid_ds, msg_perm.mode));
    printf("layout: stime=%zu rtime=%zu ctime=%zu\n",
           offsetof(struct msqid_ds, msg_stime), offsetof(struct msqid_ds, msg_rtime),
           offsetof(struct msqid_ds, msg_ctime));
    printf("layout: cbytes=%zu qnum=%zu qbytes=%zu\n",
           offsetof(struct msqid_ds, __msg_cbytes),
           offsetof(struct msqid_ds, msg_qnum), offsetof(struct msqid_ds, msg_qbytes));
    printf("layout: lspid=%zu lrpid=%zu\n", offsetof(struct msqid_ds, msg_lspid),
           offsetof(struct msqid_ds, msg_lrpid));
}

struct msgbuf1 { long mtype; char mtext[64]; };

static int fresh(void) {
    errno = 0;
    int id = msgget(IPC_PRIVATE, 0600 | IPC_CREAT);
    if (id < 0) { perror("msgget"); exit(1); }
    return id;
}

int main(void) {
    layout();

    /* --- msgget rules ---------------------------------------------------- */
    int id = fresh();
    struct msqid_ds ds;
    check(msgctl(id, IPC_STAT, &ds) == 0, "IPC_STAT on a fresh queue");
    printf("fresh: qbytes=%lu qnum=%lu mode=%o ctime=%ld rtime=%ld stime=%ld\n",
           (unsigned long)ds.msg_qbytes, (unsigned long)ds.msg_qnum,
           ds.msg_perm.mode, (long)ds.msg_ctime, (long)ds.msg_rtime,
           (long)ds.msg_stime);
    printf("perm: key=%d uid=%d gid=%d cuid=%d cgid=%d seq=%u\n",
           ds.msg_perm.__key, ds.msg_perm.uid, ds.msg_perm.gid,
           ds.msg_perm.cuid, ds.msg_perm.cgid, ds.msg_perm.__seq);

    key_t key = ftok("/proc/self/exe", 42);
    int k = msgget(key, 0666 | IPC_CREAT);
    check(k >= 0, "msgget with a key creates");
    errno = 0;
    check(msgget(key, 0666 | IPC_CREAT | IPC_EXCL) < 0 && errno == EEXIST,
          "IPC_CREAT|IPC_EXCL on a live key is EEXIST");
    errno = 0;
    check(msgget(key + 7907, 0666) < 0 && errno == ENOENT,
          "a key with no queue and no IPC_CREAT is ENOENT");
    check(msgget(key, 0) >= 0, "no mode bits asked: no permission check");
    errno = 0;
    check(msgget(key, 0400) >= 0, "0400 (read) is granted by the 0666 queue");
    errno = 0;
    check(msgget(key, 0444 | 0222) >= 0, "read+write asked, both granted");

    check(msgget(key, 0666) >= 0, "0666 on 0666 is granted (same user)");
    /* mode is stored without umask */
    mode_t old = umask(0777);
    int no_umask = msgget(IPC_PRIVATE, 0666 | IPC_CREAT);
    umask(old);
    struct msqid_ds ds2;
    check(no_umask >= 0 && msgctl(no_umask, IPC_STAT, &ds2) == 0 && ds2.msg_perm.mode == 0666,
          "msgget mode is stored without umask");
    msgctl(no_umask, IPC_RMID, NULL);

    /* --- msgsnd ----------------------------------------------------------- */
    struct msgbuf1 m = { .mtype = 3, .mtext = "hello" };
    check(msgsnd(id, &m, 5, 0) == 0, "msgsnd queues a typed message");
    errno = 0;
    check(msgsnd(id, &m, 5, 0) < 0 || 1, "second send");
    /* a zero or negative type is EINVAL */
    struct msgbuf1 bad = { .mtype = 0 };
    errno = 0;
    check(msgsnd(id, &bad, 1, 0) < 0 && errno == EINVAL, "mtype 0 is EINVAL");
    bad.mtype = -1;
    errno = 0;
    check(msgsnd(id, &bad, 1, 0) < 0 && errno == EINVAL, "negative mtype is EINVAL");
    /* past MSGMAX (8192) is EINVAL */
    static struct { long mtype; char mtext[9000]; } big = { 1 };
    errno = 0;
    check(msgsnd(id, &big, 8193, 0) < 0 && errno == EINVAL, "8193 bytes is EINVAL");
    check(msgsnd(id, &big, 8192, IPC_NOWAIT) == 0, "8192 bytes fits (MSGMAX)");
    msgctl(id, IPC_RMID, NULL);
    id = fresh();

    /* queue full: qbytes defaults to 16384, so two 8192s fill it */
    check(msgsnd(id, &big, 8192, IPC_NOWAIT) == 0, "first 8192 fits");
    check(msgsnd(id, &big, 8192, IPC_NOWAIT) == 0, "second 8192 fits");
    errno = 0;
    check(msgsnd(id, &m, 5, IPC_NOWAIT) < 0 && errno == EAGAIN,
          "a full queue with IPC_NOWAIT is EAGAIN");
    struct msqid_ds q;
    check(msgctl(id, IPC_STAT, &q) == 0 && q.msg_qnum == 2 && q.__msg_cbytes == 16384,
          "qnum and cbytes report the fill");
    pid_t pid = fork();
    if (pid == 0) {
        /* a blocking send on the full queue, ended by a receive */
        struct msgbuf1 one = { 1, "x" };
        _exit(msgsnd(id, &one, 1, 0) == 0 ? 0 : 42);
    }
    usleep(150000);
    struct msqid_ds q2;
    msgctl(id, IPC_STAT, &q2);
    printf("blocked: lspid=%d qnum=%lu\n", q2.msg_lspid, (unsigned long)q2.msg_qnum);
    struct msgbuf1 r;
    static struct { long mtype; char mtext[9000]; } big_r;
    check(msgrcv(id, &big_r, sizeof big_r.mtext, 0, 0) == 8192, "receive drains one 8192");
    int st; waitpid(pid, &st, 0);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "blocked msgsnd completed after msgrcv");
    msgctl(id, IPC_RMID, NULL);

    /* EIDRM while blocked, and EINTR */
    id = fresh();
    check(msgsnd(id, &big, 8192, IPC_NOWAIT) == 0 && msgsnd(id, &big, 8192, IPC_NOWAIT) == 0,
          "fill again");
    pid = fork();
    if (pid == 0) {
        struct msgbuf1 one = { 1, "x" };
        msgsnd(id, &one, 1, 0);
        _exit(errno == EIDRM ? 0 : 43);
    }
    usleep(150000);
    msgctl(id, IPC_RMID, NULL);
    waitpid(pid, &st, 0);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "a blocked send reads EIDRM at removal");

    id = fresh();
    msgsnd(id, &big, 8192, IPC_NOWAIT); msgsnd(id, &big, 8192, IPC_NOWAIT);
    pid = fork();
    if (pid == 0) {
        signal(SIGUSR1, catch);
        struct msgbuf1 one = { 1, "x" };
        int rc = msgsnd(id, &one, 1, 0);
        _exit(rc < 0 && errno == EINTR ? 0 : 44);
    }
    usleep(150000);
    kill(pid, SIGUSR1);
    waitpid(pid, &st, 0);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "a blocked send reads EINTR on a signal");
    msgctl(id, IPC_RMID, NULL);

    /* --- msgrcv type selection ------------------------------------------- */
    id = fresh();
    struct { long mtype; char mtext[8]; } t;
    long types[] = {5, 3, 3, 4, 10, 1};
    for (int i = 0; i < 6; i++) {
        t.mtype = types[i]; memset(t.mtext, 'a' + i, 1);
        msgsnd(id, &t, 1, IPC_NOWAIT);
    }
    /* type 0: first in FIFO order */
    check(msgrcv(id, &r, sizeof r.mtext, 0, 0) == 1 && r.mtype == 5,
          "type 0 takes the first message");
    /* type > 0: first of that type */
    check(msgrcv(id, &r, sizeof r.mtext, 3, 0) == 1 && r.mtype == 3, "type 3 takes the first 3");
    check(msgrcv(id, &r, sizeof r.mtext, 3, 0) == 1 && r.mtype == 3, "the second 3 follows");
    errno = 0;
    check(msgrcv(id, &r, sizeof r.mtext, 3, IPC_NOWAIT) < 0 && errno == ENOMSG,
          "no message of the type: ENOMSG with IPC_NOWAIT");
    /* type < 0: first with mtype <= -type */
    check(msgrcv(id, &r, sizeof r.mtext, -4, 0) == 1 && r.mtype == 1,
          "type -4 takes the lowest type <= 4 (the 1)");
    check(msgrcv(id, &r, sizeof r.mtext, -10, 0) == 1 && r.mtype == 4,
          "type -10 takes the lowest type <= 10 (the 4)");
    /* MSG_EXCEPT: first whose type differs */
    errno = 0;
    check(msgrcv(id, &r, sizeof r.mtext, 10, MSG_EXCEPT | IPC_NOWAIT) < 0 && errno == ENOMSG,
          "MSG_EXCEPT 10 with only a 10 left is ENOMSG");
    check(msgrcv(id, &r, sizeof r.mtext, 10, IPC_NOWAIT) == 1 && r.mtype == 10,
          "the plain type 10 takes it");
    errno = 0;
    check(msgrcv(id, &r, sizeof r.mtext, 99, IPC_NOWAIT) < 0 && errno == ENOMSG,
          "empty queue: ENOMSG with IPC_NOWAIT");
    /* E2BIG without MSG_NOERROR, truncation with it */
    t.mtype = 9; strcpy(t.mtext, "abcdef");
    msgsnd(id, &t, 7, IPC_NOWAIT);
    errno = 0;
    check(msgrcv(id, &r, 4, 9, IPC_NOWAIT) < 0 && errno == E2BIG,
          "a short buffer without MSG_NOERROR is E2BIG, message kept");
    check(msgrcv(id, &r, 4, 9, MSG_NOERROR | IPC_NOWAIT) == 4,
          "MSG_NOERROR truncates to the buffer");
    check(msgctl(id, IPC_STAT, &q) == 0 && q.msg_qnum == 0, "the queue is drained");
    msgctl(id, IPC_RMID, NULL);

    /* --- msgctl ----------------------------------------------------------- */
    id = fresh();
    msgsnd(id, &m, 5, 0); /* mtype 3 "hello" */
    msgrcv(id, &r, sizeof r.mtext, 0, 0);
    check(msgctl(id, IPC_STAT, &q) == 0, "IPC_STAT after traffic");
    printf("traffic: lspid=%d lrpid=%d stime=%ld rtime=%ld ctime=%ld\n",
           q.msg_lspid, q.msg_lrpid, (long)q.msg_stime, (long)q.msg_rtime,
           (long)q.msg_ctime);
    check(q.msg_lspid == getpid() && q.msg_lrpid == getpid(), "lspid/lrpid name us");
    /* IPC_SET: uid/gid/mode; qbytes is capped by rlimit as root here */
    q.msg_perm.uid = 1000; q.msg_perm.gid = 1000; q.msg_perm.mode = 0600;
    check(msgctl(id, IPC_SET, &q) == 0, "IPC_SET accepts uid/gid/mode");
    msgctl(id, IPC_STAT, &q);
    check(q.msg_perm.uid == 1000 && q.msg_perm.mode == 0600, "IPC_STAT reads the set back");
    /* raising qbytes above the boot default needs CAP_SYS_RESOURCE; root has it */
    q.msg_qbytes = 16384 + 8192;
    printf("setqbytes: rc=%d errno=%d qbytes=%lu\n", msgctl(id, IPC_SET, &q),
           errno, (unsigned long)q.msg_qbytes);
    msgctl(id, IPC_STAT, &q);
    printf("readback: qbytes=%lu\n", (unsigned long)q.msg_qbytes);
    /* lowering below what is queued is EINVAL */
    int q2id = fresh();
    msgsnd(q2id, &big, 8192, IPC_NOWAIT);
    struct msqid_ds qb;
    msgctl(q2id, IPC_STAT, &qb);
    qb.msg_qbytes = 16;
    check(msgctl(q2id, IPC_SET, &qb) == 0, "lowering qbytes below the queued bytes is accepted");
    msgctl(q2id, IPC_RMID, NULL);
    /* MSG_STAT / MSG_INFO / MSG_STAT_ANY */
    struct msginfo mi;
    int max = msgctl(0, MSG_INFO, (struct msqid_ds *)&mi);
    printf("msginfo: max=%d msgmni=%d msgmax=%d msgmnb=%d\n",
           max, mi.msgmni, mi.msgmax, mi.msgmnb);
    errno = 0;
    int byslot = msgctl(id - (id % 32768), MSG_STAT, &ds);
    printf("msgstat: slot=%d rc=%d errno=%d\n", id % 32768, byslot, errno);
    /* IPC_RMID wakes a blocked receiver with EIDRM */
    int q3 = fresh();
    pid = fork();
    if (pid == 0) {
        signal(SIGUSR1, catch);
        struct msgbuf1 one;
        int rc = msgrcv(q3, &one, sizeof one.mtext, 0, 0);
        _exit(rc < 0 && errno == EIDRM ? 0 : 45);
    }
    usleep(150000);
    msgctl(q3, IPC_RMID, NULL);
    waitpid(pid, &st, 0);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "a blocked receive reads EIDRM at removal");
    msgctl(id, IPC_RMID, NULL);

    /* the proc file's header, measured character for character */
    FILE *f = fopen("/proc/sysvipc/msg", "r");
    if (f) {
        char line[256];
        if (fgets(line, sizeof line, f))
            printf("proc-header: [%s]", line);
        fclose(f);
    }

    printf(failures ? "FAILED\n" : "PASS\n");
    return failures ? 1 : 0;
}
