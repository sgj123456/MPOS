/* Measure the shapes `semget`/`semop`/`semtimedop`/`semctl` answer on this host
 * (Linux 7.2.11) so the kernel's implementation is measured, not guessed.
 *
 * Build: cc -O0 -o probe_sysv_sem probe_sysv_sem.c
 * Run as uid 1000 and as root; the two runs disagree about permissions.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <sys/stat.h>
#include <stddef.h>
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/sem.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/* asm-generic/sembuf.h, for the 64-bit record. */
struct ipc64_perm_x {
    int key;
    unsigned uid, gid, cuid, cgid, mode;
    unsigned short seq, pad2;
    unsigned long u1, u2;
};
/* x86_64's own `asm/sembuf.h`, which pads each clock with an unused word:
 * otime@48, __unused1@56, ctime@64, __unused2@72, nsems@80, 104 bytes. The
 * asm-generic record aarch64 uses is 88 with nsems@64 - the two machines
 * disagree, and a kernel that writes the x86_64 size on aarch64 runs 16 bytes
 * past the caller's buffer. */
struct semid64_ds_x {
    struct ipc64_perm_x sem_perm;
    long sem_otime;
    unsigned long __unused1;
    long sem_ctime;
    unsigned long __unused2;
    unsigned long sem_nsems;
    unsigned long __unused3, __unused4;
};
struct seminfo_x {
    int semmap, semmni, semmns, semmnu, semmsl, semopm, semume, semusz, semvmx, semaem;
};
struct sembuf_x {
    unsigned short sem_num;
    short sem_op;
    short sem_flg;
};

#define semget_x(k, n, f) syscall(SYS_semget, (long)(k), (long)(n), (long)(f))
#define semop_x(id, ops, n) syscall(SYS_semop, (long)(id), (void *)(ops), (long)(n))
#define semtimedop_x(id, ops, n, ts) syscall(SYS_semtimedop, (long)(id), (void *)(ops), (long)(n), (void *)(ts))
#define semctl_x(id, num, cmd, arg) syscall(SYS_semctl, (long)(id), (long)(num), (long)(cmd), (arg))

static void t(const char *what, long r) {
    printf("%-46s = %ld (%s)\n", what, r, r == -1 ? strerrorname_np(errno) : "ok");
    errno = 0;
}
static void tptr(const char *what, void *r) {
    printf("%-46s = %p (%s)\n", what, r, r == (void *)-1 ? strerrorname_np(errno) : "ok");
    errno = 0;
}
static void show(const char *tag, int id) {
    struct semid64_ds_x d;
    memset(&d, 0, sizeof d);
    errno = 0;
    long r = semctl_x(id, 0, IPC_STAT, (long)&d);
    if (r == -1) {
        printf("%s: IPC_STAT failed (%s)\n", tag, strerrorname_np(errno));
        return;
    }
    printf("%s: key=%x uid=%u gid=%u cuid=%u cgid=%u mode=%04o seq=%u nsems=%lu "
           "otime=%ld ctime=%ld\n",
           tag, d.sem_perm.key, d.sem_perm.uid, d.sem_perm.gid, d.sem_perm.cuid,
           d.sem_perm.cgid, d.sem_perm.mode, d.sem_perm.seq, d.sem_nsems,
           d.sem_otime, d.sem_ctime);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("=== uid=%d gid=%d ===%s\n", getuid(), getgid(), argc > 1 ? argv[1] : "");
    printf("sizeof(semid64_ds)=%zu seminfo=%zu sembuf=%zu\n",
           sizeof(struct semid64_ds_x), sizeof(struct seminfo_x), sizeof(struct sembuf_x));
    printf("offsets: perm=%zu otime=%zu ctime=%zu nsems=%zu\n",
           offsetof(struct semid64_ds_x, sem_perm),
           offsetof(struct semid64_ds_x, sem_otime),
           offsetof(struct semid64_ds_x, sem_ctime),
           offsetof(struct semid64_ds_x, sem_nsems));

    /* 1. Creation, defaults, sizes. */
    int id = semget_x(IPC_PRIVATE, 1, 0600);
    t("semget(PRIVATE, 1, 0600)", id);
    show("  fresh", id);
    t("semget(PRIVATE, 0, 0600)", semget_x(IPC_PRIVATE, 0, 0600));
    t("semget(PRIVATE, 1, 0) (no perms)", semget_x(IPC_PRIVATE, 1, 0));
    t("semget(PRIVATE, 2, 0600)", semget_x(IPC_PRIVATE, 2, 0600));
    t("semget(PRIVATE, 32001, 0600)", semget_x(IPC_PRIVATE, 32001, 0600));

    /* 2. Keys. */
    key_t k = 0x6d6d01;
    int ka = semget_x(k, 2, IPC_CREAT | 0600);
    t("semget(key, 2, CREAT|0600)", ka);
    t("semget(key, 2, 0600) again", semget_x(k, 2, 0600));
    t("semget(key, 1, 0600) (fewer nsems)", semget_x(k, 1, 0600));
    t("semget(key, 3, 0600) (more nsems)", semget_x(k, 3, 0600));
    t("semget(key, 2, CREAT|EXCL)", semget_x(k, 2, IPC_CREAT | IPC_EXCL | 0600));
    t("semget(nokey, 2, 0600)", semget_x(0x6d6d02, 2, 0600));
    t("semget(0x6d6d02, 0, 0)", semget_x(0x6d6d02, 0, 0));

    /* 3. umask. */
    mode_t old = umask(0777);
    int um = semget_x(IPC_PRIVATE, 1, 0666);
    umask(old);
    show("  0666 under umask 0777", um);

    /* 4. semop basics on a 3-slot set. */
    int s = semget_x(IPC_PRIVATE, 3, 0600);
    struct sembuf_x one[1];
    one[0] = (struct sembuf_x){.sem_num = 0, .sem_op = 1, .sem_flg = 0};
    t("semop(+1 on 0)", semop_x(s, one, 1));
    t("GETVAL(0) after +1", semctl_x(s, 0, GETVAL, 0));
    one[0] = (struct sembuf_x){.sem_num = 0, .sem_op = -1, .sem_flg = 0};
    t("semop(-1 on 0)", semop_x(s, one, 1));
    t("GETVAL(0) after -1", semctl_x(s, 0, GETVAL, 0));
    one[0] = (struct sembuf_x){.sem_num = 0, .sem_op = -1, .sem_flg = IPC_NOWAIT};
    t("semop(-1 at 0, IPC_NOWAIT)", semop_x(s, one, 1));
    one[0] = (struct sembuf_x){.sem_num = 0, .sem_op = 0, .sem_flg = IPC_NOWAIT};
    t("semop(0 at 0, IPC_NOWAIT)", semop_x(s, one, 1));
    one[0] = (struct sembuf_x){.sem_num = 0, .sem_op = 3, .sem_flg = 0};
    t("semop(+3)", semop_x(s, one, 1));
    one[0] = (struct sembuf_x){.sem_num = 0, .sem_op = 0, .sem_flg = IPC_NOWAIT};
    t("semop(0 at 3, IPC_NOWAIT)", semop_x(s, one, 1));
    t("semop(nops=0)", semop_x(s, one, 0));
    one[0] = (struct sembuf_x){.sem_num = 3, .sem_op = 0, .sem_flg = 0};
    t("semop(sem_num == nsems)", semop_x(s, one, 1));
    one[0] = (struct sembuf_x){.sem_num = 65535, .sem_op = 0, .sem_flg = 0};
    t("semop(sem_num == 65535)", semop_x(s, one, 1));
    {
        struct sembuf_x many[501];
        for (int i = 0; i < 501; i++)
            many[i] = (struct sembuf_x){.sem_num = 0, .sem_op = 0, .sem_flg = 0};
        t("semop(nops=501)", semop_x(s, many, 501));
        t("SETVAL(0, 0)", semctl_x(s, 0, SETVAL, 0));
        t("semop(nops=500, all zero-ops)", semop_x(s, many, 500));
    }
    /* ERANGE: the value may not pass SEMVMX. */
    t("SETVAL(0, 32767)", semctl_x(s, 0, SETVAL, 32767));
    one[0] = (struct sembuf_x){.sem_num = 0, .sem_op = 1, .sem_flg = IPC_NOWAIT};
    t("semop(+1 at 32767)", semop_x(s, one, 1));
    t("SETVAL(0, 32768)", semctl_x(s, 0, SETVAL, 32768));
    t("SETVAL(0, -1)", semctl_x(s, 0, SETVAL, -1));
    t("GETVAL(1)", semctl_x(s, 1, GETVAL, 0));
    t("GETVAL(3) (== nsems)", semctl_x(s, 3, GETVAL, 0));
    t("GETPID(0)", semctl_x(s, 0, GETPID, 0));
    t("GETNCNT(0)", semctl_x(s, 0, GETNCNT, 0));
    t("GETZCNT(0)", semctl_x(s, 0, GETZCNT, 0));
    unsigned short all[4] = {1, 2, 3, 4};
    t("SETALL({1,2,3})", semctl_x(s, 0, SETALL, (long)all));
    {
        unsigned short got[4] = {9, 9, 9, 9};
        t("GETALL", semctl_x(s, 0, GETALL, (long)got));
        printf("  GETALL saw %u %u %u %u\n", got[0], got[1], got[2], got[3]);
    }
    show("  after semops", s);
    /* Atomicity: a two-op array whose second op cannot proceed changes nothing. */
    {
        struct sembuf_x two[2] = {
            {.sem_num = 1, .sem_op = 1, .sem_flg = 0},
            {.sem_num = 2, .sem_op = -1, .sem_flg = IPC_NOWAIT},
        };
        t("semop([+1 s1, -1 s2 (0)], NOWAIT)", semop_x(s, two, 2));
        t("GETVAL(1) unchanged", semctl_x(s, 1, GETVAL, 0));
    }

    /* 5. semtimedop: the timeout is relative (measured by the clock). */
    {
        int ts = semget_x(IPC_PRIVATE, 1, 0600);
        struct timespec before, after;
        struct sembuf_x op = {.sem_num = 0, .sem_op = -1, .sem_flg = 0};
        struct timespec rel = {.tv_sec = 0, .tv_nsec = 120 * 1000 * 1000};
        clock_gettime(CLOCK_MONOTONIC, &before);
        long r = semtimedop_x(ts, &op, 1, &rel);
        clock_gettime(CLOCK_MONOTONIC, &after);
        double ms = (after.tv_sec - before.tv_sec) * 1000.0 +
                    (after.tv_nsec - before.tv_nsec) / 1e6;
        printf("semtimedop(-1, 120ms)                   = %ld (%s) after %.1f ms\n", r,
               r == -1 ? strerrorname_np(errno) : "ok", ms);
        errno = 0;
        struct timespec zero = {0, 0};
        r = semtimedop_x(ts, &op, 1, &zero);
        printf("semtimedop(-1, 0s)                      = %ld (%s)\n", r,
               r == -1 ? strerrorname_np(errno) : "ok");
        errno = 0;
        /* A blocking semop woken by another process. */
        struct sembuf_x up = {.sem_num = 0, .sem_op = 1, .sem_flg = 0};
        pid_t c = fork();
        if (c == 0) {
            usleep(50 * 1000);
            long rc = semop_x(ts, &up, 1);
            printf("  child's wake-up semop = %ld\n", rc);
            fflush(stdout);
            _exit(0);
        }
        clock_gettime(CLOCK_MONOTONIC, &before);
        r = semop_x(ts, &op, 1);
        clock_gettime(CLOCK_MONOTONIC, &after);
        ms = (after.tv_sec - before.tv_sec) * 1000.0 + (after.tv_nsec - before.tv_nsec) / 1e6;
        int st;
        waitpid(c, &st, 0);
        printf("blocking semop woken                     = %ld (%s) after %.1f ms, val=%ld\n",
               r, r == -1 ? strerrorname_np(errno) : "ok", ms,
               semctl_x(ts, 0, GETVAL, 0));
        errno = 0;
    }

    /* 6. SEM_UNDO: the exit adjusts, and a fork does not inherit the list. */
    {
        int us = semget_x(0x6d6d03, 1, IPC_CREAT | 0600);
        struct sembuf_x up = {.sem_num = 0, .sem_op = 1, .sem_flg = SEM_UNDO};
        t("semget for undo", us);
        t("semop(+1, SEM_UNDO)", semop_x(us, &up, 1));
        t("GETVAL after undo-op", semctl_x(us, 0, GETVAL, 0));
        int st;
        pid_t c = fork();
        if (c == 0) {
            /* The child exits without touching the set: the parent's undo must
             * not be applied by the child's death. */
            _exit(0);
        }
        waitpid(c, &st, 0);
        t("GETVAL after a forked child exited", semctl_x(us, 0, GETVAL, 0));
        /* A child that makes its own undo operation and exits applies it. */
        c = fork();
        if (c == 0) {
            struct sembuf_x cu = {.sem_num = 0, .sem_op = 1, .sem_flg = SEM_UNDO};
            semop_x(us, &cu, 1);
            _exit(0);
        }
        waitpid(c, &st, 0);
        t("GETVAL after a child's own undo op", semctl_x(us, 0, GETVAL, 0));
        /* And this process's own exit later would apply its +1; simulate the
         * undo by hand here (the real check is the child above). */
        struct sembuf_x down = {.sem_num = 0, .sem_op = -1, .sem_flg = SEM_UNDO};
        t("semop(-1, SEM_UNDO)", semop_x(us, &down, 1));
        t("GETVAL after a -1 undo op", semctl_x(us, 0, GETVAL, 0));
    }

    /* 7. IPC_RMID and EIDRM. */
    {
        int rs = semget_x(0x6d6d04, 1, IPC_CREAT | 0600);
        t("semget for rmid", rs);
        t("IPC_RMID", semctl_x(rs, 0, IPC_RMID, 0));
        struct sembuf_x op = {.sem_num = 0, .sem_op = 0, .sem_flg = 0};
        t("semop on a removed set", semop_x(rs, &op, 1));
        t("IPC_STAT on a removed set", semctl_x(rs, 0, IPC_STAT, 0));
        t("GETVAL on a removed set", semctl_x(rs, 0, GETVAL, 0));
    }

    /* 8. The table-wide reports. */
    {
        struct seminfo_x si;
        memset(&si, 0, sizeof si);
        long max = semctl_x(0, 0, IPC_INFO, (long)&si);
        printf("IPC_INFO = %ld semmni=%d semmsl=%d semmns=%d semopm=%d semvmx=%d semaem=%d\n",
               max, si.semmni, si.semmsl, si.semmns, si.semopm, si.semvmx, si.semaem);
        memset(&si, 0, sizeof si);
        long max2 = semctl_x(0, 0, SEM_INFO, (long)&si);
        printf("SEM_INFO = %ld semmni=%d semmns=%d semusz=%d semaem=%d semmnu=%d\n", max2,
               si.semmni, si.semmns, si.semusz, si.semaem, si.semmnu);
        /* SEM_STAT by slot. */
        struct semid64_ds_x d;
        memset(&d, 0, sizeof d);
        long r = semctl_x(0, 0, SEM_STAT, (long)&d);
        printf("SEM_STAT(0) = %ld (%s) nsems=%lu\n", r,
               r == -1 ? strerrorname_np(errno) : "ok", d.sem_nsems);
    }

    /* 9. Permissions, as another user (root only). */
    if (getuid() == 0) {
        int ps = semget_x(0x6d6d05, 1, IPC_CREAT | 0600);
        printf("root made ps=%d\n", ps);
        pid_t c = fork();
        if (c == 0) {
            setgid(65534);
            setuid(65534);
            struct sembuf_x op = {.sem_num = 0, .sem_op = 0, .sem_flg = IPC_NOWAIT};
            errno = 0;
            t("nobody semop on 0600", semop_x(ps, &op, 1));
            errno = 0;
            t("nobody GETVAL", semctl_x(ps, 0, GETVAL, 0));
            errno = 0;
            t("nobody GETALL", semctl_x(ps, 0, GETALL, (long)all));
            errno = 0;
            t("nobody SETVAL", semctl_x(ps, 0, SETVAL, 5));
            errno = 0;
            t("nobody IPC_STAT", semctl_x(ps, 0, IPC_STAT, (long)&(struct semid64_ds_x){0}));
            errno = 0;
            t("nobody IPC_SET", semctl_x(ps, 0, IPC_SET, 0));
            errno = 0;
            t("nobody IPC_RMID", semctl_x(ps, 0, IPC_RMID, 0));
            errno = 0;
            t("nobody semget(key,1,0600)", semget_x(0x6d6d05, 1, 0600));
            fflush(stdout);
            _exit(0);
        }
        int st;
        waitpid(c, &st, 0);
        semctl_x(ps, 0, IPC_RMID, 0);
    }

    /* Clean up with an undo-only sweep: the sets we made are private or keyed. */
    for (int x = 0; x < 3; x++) {
        int ids[6] = {id, ka, um, s, 0, 0};
        semctl_x(ids[x], 0, IPC_RMID, 0);
    }
    t("semget(PRIVATE, 1, 0600) last", semget_x(IPC_PRIVATE, 1, 0600));
    return 0;
}
