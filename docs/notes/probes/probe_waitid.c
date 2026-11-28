/* waitid(2)'s id, its idtypes, and a call that asks for no event class.
 *
 * Four questions, each measured rather than recalled:
 *   (a) does `id` name the child waited for under P_PID?
 *   (b) which of Linux's four idtypes are served, and what does the one that
 *       is not (P_PIDFD with a descriptor that is not a pidfd) answer?
 *   (c) what does a call whose options ask for none of WEXITED/WSTOPPED/
 *       WCONTINUED answer - and is the record cleared or left alone?
 *   (d) what the records look like for the two classes this kernel has never
 *       been asked for through this door (a stop, a continue).
 *
 * The syscall is called raw: glibc declares a four-argument `waitid`, and the
 * `rusage` pointer is the kernel's fifth word.
 *
 * Run: cc -o /tmp/probe_waitid probe_waitid.c && /tmp/probe_waitid
 */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#define SEED 0x5a

static int k_waitid(int idtype, int id, siginfo_t *infop, int options) {
    return (int)syscall(SYS_waitid, idtype, id, infop, options, NULL);
}

static void seed(siginfo_t *si) { memset(si, SEED, sizeof *si); }

static void show(const char *what, int rc, int err, const siginfo_t *si) {
    printf("%-44s rc=%2d errno=%2d(%s) code=%d pid=%d status=%d uid=%d\n", what,
           rc, err, err ? strerror(err) : "-", si->si_code, si->si_pid,
           si->si_status, si->si_uid);
}

static void seed_report(const char *what, int rc, int err, const siginfo_t *si) {
    const unsigned char *b = (const unsigned char *)si;
    int seeded = 1;
    for (size_t i = 0; i < sizeof *si; i++) {
        if (b[i] != SEED) {
            seeded = 0;
            break;
        }
    }
    printf("%-44s rc=%2d errno=%2d(%s) record=%s\n", what, rc, err,
           err ? strerror(err) : "-", seeded ? "untouched-seed" : "written");
}

/* `ms`: how long the child lives afterwards - 0 means "exit at once", which is
 * what makes a zombie to look at while another child is still running. */
static pid_t spawn(int stop, int self_group, int ms) {
    pid_t p = fork();
    if (p != 0) {
        return p;
    }
    if (self_group) {
        setpgid(0, 0);
    }
    if (stop) {
        raise(SIGSTOP);
    }
    if (ms > 0) {
        usleep((useconds_t)ms * 1000);
    }
    _exit(0);
}

/* The record's first words, so "cleared" is a measurement rather than a guess
 * about which fields a libc's struct reads from where. */
static void words(const char *what, const siginfo_t *si) {
    const int *w = (const int *)si;
    printf("    %-30s [%d, %d, %d, %d | %d, %d, %d, %d]\n", what, w[0], w[1],
           w[2], w[3], w[4], w[5], w[6], w[7]);
}

static void reap(pid_t p) {
    int st;
    waitpid(p, &st, __WALL);
}

/* A child that changes one of its uids before it exits. Linux's record is
 * `task_uid(tsk)`, which is `cred->uid` - the *real* one - so a child that
 * moves only its effective id is the case that tells the two apart, and one
 * that moves only its real id is the other half. Both ids have to be inside
 * this container's own uid map (`/proc/self/uid_map` = `0 1000 1`), so 1000 is
 * the one a caller can move to. */
static pid_t spawn_with_ids(long real, long effective) {
    pid_t p = fork();
    if (p != 0) return p;
    if (real >= 0) syscall(SYS_setresuid, real, -1L, -1L);
    if (effective >= 0) syscall(SYS_setresuid, -1L, effective, -1L);
    _exit(0);
}

/* Wait for `p` to become a zombie, look at its record *without* reaping it,
 * then reap it - the collector that takes the record also takes the answer
 * away, which is what a second waitid would show. */
static void uid_of(const char *what, pid_t p) {
    usleep(200000);
    siginfo_t si;
    seed(&si);
    errno = 0;
    int rc = k_waitid(P_PID, p, &si, WEXITED | WNOHANG);
    show(what, rc, errno, &si);
    reap(p);
}

int main(void) {
    siginfo_t si;
    int rc;

    printf("--- (u) which uid is si_uid?\n");
    printf("the probe runs as ruid=%d euid=%d\n", getuid(), geteuid());
    uid_of("a child that changed nothing", spawn(0, 0, 0));
    uid_of("a child that set its *real* uid to 1000",
           spawn_with_ids(1000, -1));
    uid_of("a child that set its *effective* uid to 1000",
           spawn_with_ids(-1, 1000));

    printf("\n--- (a) does P_PID's id name the child?\n");
    pid_t slow = spawn(0, 0, 1000); /* still running when we look */
    pid_t fast = spawn(0, 0, 0);    /* a zombie by then */
    usleep(200000);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, slow, &si, WEXITED | WNOHANG);
    show("P_PID, <still-running child>", rc, errno, &si);
    words("facing a waiting child", &si);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, fast, &si, WEXITED | WNOHANG);
    show("P_PID, <zombie>", rc, errno, &si);
    words("facing a dead child", &si);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, slow, &si, WEXITED); /* blocking, names the child */
    show("P_PID, <child>, blocking", rc, errno, &si);
    reap(fast);

    printf("--- (b) the idtypes\n");
    pid_t b = spawn(0, 0, 0);
    usleep(200000);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PGID, 0, &si, WEXITED | WNOHANG);
    show("P_PGID, 0 (the caller's group)", rc, errno, &si);
    reap(b);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PGID, 12345, &si, WEXITED | WNOHANG);
    show("P_PGID, <no such group>", rc, errno, &si);
    seed(&si);
    errno = 0;
    rc = k_waitid(4, 0, &si, WEXITED | WNOHANG);
    show("<idtype 4>", rc, errno, &si);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PIDFD, 9999, &si, WEXITED | WNOHANG);
    show("P_PIDFD, <fd 9999>", rc, errno, &si);
    pid_t c = spawn(0, 0, 0);
    int fd = syscall(SYS_pidfd_open, c, 0);
    usleep(200000);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PIDFD, fd, &si, WEXITED | WNOHANG);
    show("P_PIDFD, <real pidfd>", rc, errno, &si);
    reap(c);
    close(fd);

    printf("--- (c) a call that asks for no event class\n");
    const struct {
        const char *what;
        int options;
    } none[] = {
        {"options=0", 0},
        {"options=WNOHANG", WNOHANG},
        {"options=WNOWAIT", WNOWAIT},
        {"options=WNOHANG|WNOWAIT", WNOHANG | WNOWAIT},
        {"options=0x80000000 (unknown bit)", (int)0x80000000},
    };
    for (unsigned i = 0; i < sizeof none / sizeof none[0]; i++) {
        seed(&si);
        errno = 0;
        rc = k_waitid(P_ALL, 0, &si, none[i].options);
        seed_report(none[i].what, rc, errno, &si);
        if (i == 0) {
            words("options=0 leaves this", &si);
        }
    }

    printf("--- (c2) which of the two refusals clears the record\n");
    seed(&si);
    errno = 0;
    rc = k_waitid(4, 0, &si, WEXITED); /* idtype 4, with a class asked for */
    seed_report("idtype 4 with WEXITED", rc, errno, &si);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_ALL, 0, &si, WEXITED | (int)0x10000000); /* unknown bit */
    seed_report("WEXITED|0x10000000", rc, errno, &si);

    printf("--- (e) the rest of the options word, with WEXITED asked for\n");
    struct {
        const char *what;
        int options;
    } bits[] = {
        {"WEXITED|__WCLONE (0x80000000)", WEXITED | (int)0x80000000},
        {"WEXITED|__WALL (0x40000000)", WEXITED | (int)0x40000000},
        {"WEXITED|__WNOTHREAD (0x20000000)", WEXITED | (int)0x20000000},
        {"WEXITED|0x10000000 (undefined)", WEXITED | (int)0x10000000},
        {"WEXITED|WSTOPPED|WCONTINUED", WEXITED | WSTOPPED | WCONTINUED},
    };
    for (unsigned i = 0; i < sizeof bits / sizeof bits[0]; i++) {
        pid_t z = spawn(0, 0, 0);
        usleep(200000);
        seed(&si);
        errno = 0;
        rc = k_waitid(P_PID, z, &si, bits[i].options);
        show(bits[i].what, rc, errno, &si);
        reap(z);
    }

    printf("--- (f) WNOWAIT leaves the child collectable\n");
    pid_t w = spawn(0, 0, 0);
    usleep(200000);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, w, &si, WEXITED | WNOWAIT);
    show("WEXITED|WNOWAIT, first look", rc, errno, &si);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, w, &si, WEXITED | WNOWAIT);
    show("the same look again", rc, errno, &si);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, w, &si, WEXITED);
    show("and then without WNOWAIT", rc, errno, &si);
    reap(w);

    printf("--- (g) a negative P_PGID id\n");
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PGID, -1, &si, WEXITED | WNOHANG);
    show("P_PGID, -1", rc, errno, &si);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PGID, -getpgrp(), &si, WEXITED | WNOHANG);
    show("P_PGID, -getpgrp()", rc, errno, &si);

    printf("--- (h) a traced child's stop, seen by its tracer\n");
    int st;
    pid_t t = fork();
    if (t == 0) {
        ptrace(PTRACE_TRACEME, 0, 0, 0);
        raise(SIGSTOP); /* the initial stop: collected through wait4 below */
        raise(SIGSTOP); /* a second, *unreported* stop, for the waitid call */
        _exit(0);
    }
    waitpid(t, &st, __WALL);
    ptrace(PTRACE_CONT, t, 0, 0);
    usleep(200000); /* let the child reach its second stop */
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, t, &si, WSTOPPED | WNOHANG);
    show("WSTOPPED on a traced child", rc, errno, &si);
    words("a tracer's stop record", &si);
    ptrace(PTRACE_CONT, t, 0, 0);
    waitpid(t, &st, __WALL);

    printf("--- (d) the stop and continue records\n");
    /* Stops itself, then stays alive for a while after the SIGCONT, so the
     * continue is reported while the child is still there to be waited on. */
    pid_t s = spawn(1, 0, 800);
    usleep(200000);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, s, &si, WSTOPPED | WNOHANG);
    show("WSTOPPED, on a stopped child", rc, errno, &si);
    words("a stop's record", &si);
    kill(s, SIGCONT);
    usleep(100000);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, s, &si, WCONTINUED | WNOHANG);
    show("WCONTINUED, after a SIGCONT", rc, errno, &si);
    words("a continue's record", &si);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, s, &si, WEXITED | WNOHANG);
    show("WEXITED, on a live child", rc, errno, &si);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, s, &si, WSTOPPED | WNOHANG);
    show("WSTOPPED again, nothing new", rc, errno, &si);
    usleep(900000);
    seed(&si);
    errno = 0;
    rc = k_waitid(P_PID, s, &si, WEXITED | WNOHANG);
    show("WEXITED, once it has run out", rc, errno, &si);
    reap(s);
    return 0;
}
