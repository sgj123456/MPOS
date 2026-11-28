/* Measure the shapes `shmget`/`shmat`/`shmctl`/`shmdt` answer on this host
 * (Linux 7.2.11) so the kernel's implementation is measured, not guessed.
 *
 * Build: cc -O0 -Wall -o probe_sysv_shm probe_sysv_shm.c
 * Run as uid 1000 and as root; the two runs disagree about SHM_LOCK and IPC_SET
 * and that disagreement is the point.  Dynamic ids / addresses are printed raw.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

/* The 64-bit userspace ABI of these three records, spelled out here because
 * glibc's <sys/shm.h> only carries the (32-bit-ish) `struct shmid_ds`.  The
 * layout is the kernel's `asm-generic/shmbuf.h`. */
struct ipc64_perm_x {
    int key;
    unsigned uid, gid, cuid, cgid, mode;
    unsigned short seq, pad2;
    unsigned long unused1, unused2;
};
struct shmid64_ds {
    struct ipc64_perm_x shm_perm;
    size_t shm_segsz;
    long shm_atime, shm_dtime, shm_ctime;
    int shm_cpid, shm_lpid;
    unsigned long shm_nattch, __unused4, __unused5;
};
struct shminfo64 {
    unsigned long shmmax, shmmin, shmmni, shmseg, shmall;
    unsigned long __unused1, __unused2, __unused3, __unused4;
};
struct shm_info {
    int used_ids;
    unsigned long shm_tot, shm_rss, shm_swp, swap_attempts, swap_successes;
};

static void r0(const char *what, long r) {
    printf("%-46s = %ld\n", what, r);
}
static void re(const char *what, long r) {
    if (r == -1) {
        printf("%-46s = -1 (%s)\n", what, strerrorname_np(errno));
    } else {
        printf("%-46s = %ld\n", what, r);
    }
}
static void show_stat(const char *tag, struct shmid64_ds *d) {
    printf("%s: key=%d uid=%u gid=%u cuid=%u cgid=%u mode=%04o seq=%u segsz=%zu "
           "atime=%ld dtime=%ld ctime=%ld cpid=%d lpid=%d nattch=%lu\n",
           tag, d->shm_perm.key, d->shm_perm.uid, d->shm_perm.gid,
           d->shm_perm.cuid, d->shm_perm.cgid, d->shm_perm.mode,
           d->shm_perm.seq, d->shm_segsz, (long)d->shm_atime,
           (long)d->shm_dtime, (long)d->shm_ctime, d->shm_cpid,
           d->shm_lpid, d->shm_nattch);
}

#define shmctl(id, cmd, buf) syscall(SYS_shmctl, (long)(id), (long)(cmd), (void *)(buf))

int main(int argc, char **argv) {
    printf("=== uid=%d gid=%d ===", getuid(), getgid());
    if (argc > 1) printf(" %s", argv[1]);
    printf("\n");
    printf("sizeof(struct shmid64_ds)=%zu shminfo64=%zu\n",
           sizeof(struct shmid64_ds), sizeof(struct shminfo64));
    printf("offsets: perm=%zu segsz=%zu atime=%zu dtime=%zu ctime=%zu cpid=%zu "
           "lpid=%zu nattch=%zu\n",
           offsetof(struct shmid64_ds, shm_perm),
           offsetof(struct shmid64_ds, shm_segsz),
           offsetof(struct shmid64_ds, shm_atime),
           offsetof(struct shmid64_ds, shm_dtime),
           offsetof(struct shmid64_ds, shm_ctime),
           offsetof(struct shmid64_ds, shm_cpid),
           offsetof(struct shmid64_ds, shm_lpid),
           offsetof(struct shmid64_ds, shm_nattch));

    /* 1. A private segment: size rounding, defaults, ids. */
    int id = shmget(IPC_PRIVATE, 100, 0600);
    re("shmget(PRIVATE, 100, 0600)", id);
    struct shmid64_ds d;
    memset(&d, 0, sizeof d);
    re("  shmctl(id, IPC_STAT)", shmctl(id, IPC_STAT, &d));
    show_stat("  created", &d);
    int id2 = shmget(IPC_PRIVATE, 100, 0600);
    re("shmget(PRIVATE, 100, 0600) again", id2);
    int id3 = shmget(IPC_PRIVATE, 4097, 0600);
    re("shmget(PRIVATE, 4097, 0600)", id3);
    memset(&d, 0, sizeof d);
    shmctl(id3, IPC_STAT, &d);
    show_stat("  4097 ->", &d);

    /* 2. Refusals. */
    re("shmget(PRIVATE, 0, 0600)", shmget(IPC_PRIVATE, 0, 0600));
    re("shmget(PRIVATE, 1<<40, 0600)", shmget(IPC_PRIVATE, (size_t)1 << 40, 0600));
    re("shmget(PRIVATE, 100, 0)  (no perms)", shmget(IPC_PRIVATE, 100, 0));
    re("shmget(0x1234, 100, 0600)  (no create)", shmget(0x1234, 100, 0600));
    re("shmget(0x1234, 0, 0)  (no create)", shmget(0x1234, 0, 0));

    /* 3. Keyed segments: create, re-use, EXCL, ENOENT, size ignored. */
    key_t k = 0x5a5a01;
    int ka = shmget(k, 100, IPC_CREAT | 0600);
    re("shmget(key, 100, CREAT|0600)", ka);
    int kb = shmget(k, 4096, 0600);   /* existing, no CREAT */
    re("shmget(key, 4096, 0600) again", kb);
    int kc = shmget(k, 100, IPC_CREAT | IPC_EXCL | 0600);
    re("shmget(key, CREAT|EXCL)", kc);
    memset(&d, 0, sizeof d);
    shmctl(ka, IPC_STAT, &d);
    show_stat("  key seg", &d);
    re("shmctl(bogus id 12345, IPC_STAT)", shmctl(12345, IPC_STAT, &d));

    /* 4. umask on the mode. */
    mode_t old = umask(0777);
    int um = shmget(IPC_PRIVATE, 100, 0666);
    umask(old);
    memset(&d, 0, sizeof d);
    shmctl(um, IPC_STAT, &d);
    show_stat("  mode 0666 under umask 0777", &d);

    /* 5. Attach: placement and the hint. */
    void *a1 = shmat(id, NULL, 0);
    printf("shmat(id, NULL, 0) = %s\n", a1 == (void *)-1 ? strerrorname_np(errno) : "ok");
    printf("  address=%p aligned=%d\n", a1, ((uintptr_t)a1 & 0xfff) == 0);
    void *a2 = shmat(id, NULL, 0);
    printf("  second shmat=%p (delta=%ld) expected down?\n", a2,
           (long)((char *)a1 - (char *)a2));
    memset(&d, 0, sizeof d);
    shmctl(id, IPC_STAT, &d);
    show_stat("  after 2 attaches", &d);
    ((char *)a1)[0] = 'A';
    ((char *)a1)[4095] = 'Z';
    printf("  write ok, read back %c/%c\n", ((char *)a1)[0], ((char *)a1)[4095]);
    printf("  zero page 1? %d\n", ((char *)a1)[4096 - 1] == 'Z');
    /* second attach sees the same bytes: same frames */
    printf("  a2 sees %c/%c\n", ((char *)a2)[0], ((char *)a2)[4095]);

    /* 6. A hint. */
    void *hint = (void *)0x700000000000UL;
    void *fresh = (void *)0x710000000000UL;
    void *a3 = shmat(id, hint, 0);
    printf("shmat(id, hint=%p, 0) = %p (took hint=%d)\n", hint, a3, a3 == hint);
    void *a4 = shmat(id, (void *)((char *)hint + 0x123), 0);
    printf("shmat(id, hint+0x123, 0) = %p (EINVAL=%d)\n", a4,
           a4 == (void *)-1 && errno == EINVAL);
    void *a5 = shmat(id, (void *)((char *)fresh + 0x123), SHM_RND);
    printf("shmat(id, fresh+0x123, SHM_RND) = %p aligned=%d\n", a5,
           ((uintptr_t)a5 & 0xfff) == 0);
    int busy = shmget(IPC_PRIVATE, 4096, 0600);
    void *bm = shmat(busy, (void *)0x720000000000UL, 0);
    void *bm2 = shmat(busy, (void *)0x720000000000UL, 0);
    printf("shmat(busy hint) = %p (EINVAL=%d, EEXIST?)\n", bm2,
           bm2 == (void *)-1 && errno == EINVAL);
    printf("  first=%p\n", bm);
    /* busy hint: a1's own address */
    void *a6 = shmat(id, a1, 0);
    printf("shmat(id, busy a1, 0) = %p relocated=%d EINVAL=%d\n", a6,
           a6 != a1, a6 == (void *)-1 && errno == EINVAL);

    /* 7. Detach. */
    re("shmdt(a1)", shmdt(a1));
    re("shmdt(a1) again", shmdt(a1));
    re("shmdt((void*)0x700000000003)", shmdt((void *)0x700000000003));
    memset(&d, 0, sizeof d);
    shmctl(id, IPC_STAT, &d);
    show_stat("  after detaches", &d);

    /* 8. IPC_RMID while attached. */
    int rm = shmget(IPC_PRIVATE, 4096, 0600);
    void *r1 = shmat(rm, NULL, 0);
    memset(r1, 'R', 4096);
    re("shmctl(rm, IPC_RMID)", shmctl(rm, IPC_RMID, NULL));
    re("  IPC_STAT after RMID", shmctl(rm, IPC_STAT, &d));
    void *r2 = shmat(rm, NULL, 0);
    printf("  shmat after RMID = %p errno=%s\n", r2,
           r2 == (void *)-1 ? strerrorname_np(errno) : "ok");
    printf("  old mapping still readable: %c\n", ((char *)r1)[0]);
    re("  shmdt(r1)", shmdt(r1));
    re("  shmdt(r1) twice", shmdt(r1));
    /* key: was a keyed segment; create a fresh one after RMID */
    re("  shmctl(rm again, IPC_STAT)", shmctl(rm, IPC_STAT, &d));

    /* 9. IPC_SET. */
    int st = shmget(IPC_PRIVATE, 4096, 0600);
    memset(&d, 0, sizeof d);
    shmctl(st, IPC_STAT, &d);
    d.shm_perm.mode = 0666;
    re("shmctl(st, IPC_SET, mode 0666)", shmctl(st, IPC_SET, &d));
    memset(&d, 0, sizeof d);
    shmctl(st, IPC_STAT, &d);
    show_stat("  after IPC_SET", &d);
    struct shmid64_ds before;
    memset(&before, 0, sizeof before);
    shmctl(st, IPC_STAT, &before);
    d = before;
    d.shm_perm.uid = 12345;
    re("shmctl(st, IPC_SET, uid 12345)", shmctl(st, IPC_SET, &d));
    memset(&d, 0, sizeof d);
    shmctl(st, IPC_STAT, &d);
    show_stat("  after uid IPC_SET", &d);
    d = before;
    d.shm_perm.mode = 0600;
    re("shmctl(st, IPC_SET, mode back 0600)", shmctl(st, IPC_SET, &d));

    /* 10. SHM_LOCK / UNLOCK: the errno and the SHM_LOCKED bit. */
    d.shm_perm.uid = getuid();
    shmctl(st, IPC_SET, &d);
    re("shmctl(st, SHM_LOCK)", shmctl(st, SHM_LOCK, NULL));
    memset(&d, 0, sizeof d);
    shmctl(st, IPC_STAT, &d);
    show_stat("  mode after SHM_LOCK", &d);
    re("shmctl(st, SHM_UNLOCK)", shmctl(st, SHM_UNLOCK, NULL));
    memset(&d, 0, sizeof d);
    shmctl(st, IPC_STAT, &d);
    show_stat("  mode after UNLOCK", &d);
    re("shmctl(bogus, SHM_LOCK)", shmctl(99999, SHM_LOCK, NULL));

    /* 11. IPC_INFO / SHM_INFO / SHM_STAT. */
    struct shminfo64 si;
    memset(&si, 0, sizeof si);
    re("shmctl(0, IPC_INFO, shminfo64)", shmctl(0, IPC_INFO, (struct shmid_ds *)&si));
    printf("  shminfo: shmmax=%lu shmmin=%lu shmmni=%lu shmseg=%lu shmall=%lu\n",
           si.shmmax, si.shmmin, si.shmmni, si.shmseg, si.shmall);
    struct shm_info xi;
    memset(&xi, 0, sizeof xi);
    re("shmctl(0, SHM_INFO, shm_info)", shmctl(0, SHM_INFO, (struct shmid_ds *)&xi));
    printf("  shm_info: used_ids=%d shm_tot=%lu shm_rss=%lu shm_swp=%lu "
           "swap_attempts=%lu swap_successes=%lu\n",
           xi.used_ids, xi.shm_tot, xi.shm_rss, xi.shm_swp,
           xi.swap_attempts, xi.swap_successes);
    memset(&d, 0, sizeof d);
    re("shmctl(0, SHM_STAT, &d)", shmctl(0, SHM_STAT, &d));
    printf("  SHM_STAT(0) segsz=%zu key=%x\n", d.shm_segsz, d.shm_perm.key);
    re("shmctl(5, SHM_STAT, &d)", shmctl(5, SHM_STAT, &d));
    re("shmctl(0, SHM_STAT_ANY, &d)", shmctl(0, SHM_STAT_ANY, &d));
    re("shmctl(0, 99, &d)", shmctl(0, 99, &d));

    /* 12. Read-only attach refuses a write (child, so SIGSEGV is ours). */
    int ro = shmget(IPC_PRIVATE, 4096, 0600);
    pid_t p = fork();
    if (p == 0) {
        void *m = shmat(ro, NULL, SHM_RDONLY);
        if (m == (void *)-1) _exit(100 + errno);
        ((char *)m)[0] = 'x';
        fflush(stdout);
        _exit(0);
    }
    int wst;
    waitpid(p, &wst, 0);
    printf("SHM_RDONLY write: %s\n", WIFSIGNALED(wst) ? "SIGSEGV" : "survived");

    /* 13. fork inherits the attach and nattch counts it. */
    int fk = shmget(IPC_PRIVATE, 4096, 0600);
    void *fm = shmat(fk, NULL, 0);
    memset(&d, 0, sizeof d);
    shmctl(fk, IPC_STAT, &d);
    printf("fork: before nattch=%lu\n", d.shm_nattch);
    p = fork();
    if (p == 0) {
        struct shmid64_ds cd;
        memset(&cd, 0, sizeof cd);
        shmctl(fk, IPC_STAT, &cd);
        printf("  child: nattch=%lu cpid=%d lpid=%d\n", cd.shm_nattch,
               cd.shm_cpid, cd.shm_lpid);
        fflush(stdout);
        _exit(0);
    }
    waitpid(p, &wst, 0);
    memset(&d, 0, sizeof d);
    shmctl(fk, IPC_STAT, &d);
    printf("fork: after child exit nattch=%lu\n", d.shm_nattch);

    /* 14. Exhausting SHMMNI is expensive; just report what /proc says. */
    re("shmget(PRIVATE, 1, 0600)", shmget(IPC_PRIVATE, 1, 0600));

    /* 15. SHM_HUGETLB / SHM_NORESERVE. */
    re("shmget(PRIVATE, 2MiB, HUGETLB)", shmget(IPC_PRIVATE, 1 << 21, IPC_CREAT | 0600 | SHM_HUGETLB));
    re("shmget(PRIVATE, 100, NORESERVE)", shmget(IPC_PRIVATE, 100, 0600 | SHM_NORESERVE));

    /* 16. Permissions on an attach as another user: only meaningful as root. */
    if (getuid() == 0) {
        int pe = shmget(0x5a5a02, 4096, IPC_CREAT | 0600);
        re("root shmget(0600)", pe);
        pid_t c = fork();
        if (c == 0) {
            setgid(65534);
            setuid(65534);
            printf("  nobody shmat(0600) = %s\n", shmat(pe, NULL, 0) == (void *)-1 ? strerrorname_np(errno) : "ok");
            printf("  nobody shmat(0600, SHM_RDONLY) = %s\n", shmat(pe, NULL, SHM_RDONLY) == (void *)-1 ? strerrorname_np(errno) : "ok");
            _exit(0);
        }
        waitpid(c, &wst, 0);
    }
    return 0;
}
