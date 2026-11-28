// Where a wait's own writes go when one of them cannot happen.
//
// The two wait doors write three things into the caller: `wait4`'s `*status`,
// and both doors' `struct rusage` and `waitid`'s `siginfo_t`. The question this
// probe answers is *when* each is written relative to the others and relative
// to the collection of the child - which is visible only to a caller that hands
// the kernel a pointer it cannot write to.
//
// Every scenario runs in its own forked child so a reap here cannot affect the
// next one. Raw syscalls: a libc wrapper would reorder or pre-validate.

#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static long raw_wait4(pid_t pid, int *status, int options, struct rusage *ru) {
    return syscall(SYS_wait4, pid, status, options, ru);
}

static long raw_waitid(int idtype, long id, siginfo_t *si, int options,
                       struct rusage *ru) {
    return syscall(SYS_waitid, idtype, id, si, options, ru);
}

static void run(const char *name, void (*f)(void)) {
    printf("== %s\n", name);
    pid_t p = fork();
    if (p == 0) {
        f();
        _exit(0);
    }
    int st;
    waitpid(p, &st, 0);
    printf("\n");
}

// A ready child: forked, exited, not yet collected.
static pid_t ready_child(int code) {
    pid_t p = fork();
    if (p == 0) _exit(code);
    // Let it die and be parked as a zombie before the measured call.
    usleep(50000);
    return p;
}

// Is the event still there? A good waitid with WNOHANG answers si_pid == 0 when
// nothing is left, and the child's number when it is - so this tells "collected
// and dropped" from "still reported".
static void still_there(pid_t p, const char *label) {
    siginfo_t si;
    memset(&si, 0, sizeof si);
    errno = 0;
    long rv = raw_waitid(P_PID, p, &si, WEXITED | WNOHANG, NULL);
    printf("  [%s] second waitid ret=%ld errno=%d si_pid=%d (0 = already gone)\n",
           label, rv, errno, si.si_pid);
}

static void dump_si(const siginfo_t *si, const char *label) {
    const unsigned char *b = (const unsigned char *)si;
    int all_aa = 1, all_zero = 1;
    for (unsigned i = 0; i < sizeof(*si); i++) {
        if (b[i] != 0xAA) all_aa = 0;
        if (b[i] != 0x00) all_zero = 0;
    }
    printf("  [%s] signo=%d code=%d pid=%d status=%d  (all 0xAA=%d all 0=%d)\n",
           label, si->si_signo, si->si_code, si->si_pid, si->si_status, all_aa,
           all_zero);
}

static int ru_touched(const struct rusage *ru) {
    const unsigned char *b = (const unsigned char *)ru;
    for (unsigned i = 0; i < sizeof(*ru); i++)
        if (b[i] != 0xAA) return 1;
    return 0;
}

// An unmapped page to aim a pointer at: nothing can be written there and
// nothing faults into a signal (raw syscall returns EFAULT).
static void *unmapped(void) {
    void *p = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) { perror("mmap"); exit(1); }
    return p;
}

// P: bad rusage, good seeded record. What survives in the record, and was the
// child collected anyway?
static void scen_p(void) {
    pid_t p = ready_child(6);
    siginfo_t si;
    memset(&si, 0xAA, sizeof si);
    errno = 0;
    long rv = raw_waitid(P_PID, p, &si, WEXITED, (struct rusage *)1);
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    dump_si(&si, "record");
    still_there(p, "collection");
}

// Q: bad record, good rusage. Is the rusage filled, and is the child collected,
// before the refusal?
static void scen_q(void) {
    pid_t p = ready_child(6);
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    errno = 0;
    long rv = raw_waitid(P_PID, p, unmapped(), WEXITED, &ru);
    printf("  ret=%ld errno=%d (14=EFAULT) rusage_touched=%d\n", rv, errno,
           ru_touched(&ru));
    still_there(p, "collection");
}

// R: both bad. Which of the two refusals wins, and was anything collected?
static void scen_r(void) {
    pid_t p = ready_child(6);
    errno = 0;
    long rv = raw_waitid(P_PID, p, unmapped(), WEXITED, (struct rusage *)1);
    printf("  ret=%ld errno=%d\n", rv, errno);
    still_there(p, "collection");
}

// S: the options refusal (EINVAL) with a seeded record - is the record zeroed?
static void scen_s(void) {
    pid_t p = ready_child(6);
    siginfo_t si;
    memset(&si, 0xAA, sizeof si);
    errno = 0;
    long rv = raw_waitid(P_PID, p, &si, 0x4000, NULL); // no WEXITED/WSTOPPED/WCONTINUED
    printf("  ret=%ld errno=%d (22=EINVAL)\n", rv, errno);
    dump_si(&si, "record");
    still_there(p, "collection");
}

// T: the same refusal with a bad record - EINVAL first, or EFAULT because the
// write is attempted anyway?
static void scen_t(void) {
    pid_t p = ready_child(6);
    errno = 0;
    long rv = raw_waitid(P_PID, p, unmapped(), 0x4000, NULL);
    printf("  ret=%ld errno=%d\n", rv, errno);
    still_there(p, "collection");
}

// U: an unknown option bit, same question.
static void scen_u(void) {
    pid_t p = ready_child(6);
    errno = 0;
    long rv = raw_waitid(P_PID, p, unmapped(), WEXITED | 0x10000, NULL);
    printf("  ret=%ld errno=%d\n", rv, errno);
}

// V: ECHILD (a pid that is nobody's child) with a bad record - the refusal
// that has no child to collect.
static void scen_v(void) {
    errno = 0;
    long rv = raw_waitid(P_PID, 4000000, unmapped(), WEXITED, NULL);
    printf("  ret=%ld errno=%d (10=ECHILD, 14=EFAULT)\n", rv, errno);
}

// W: a null record. Linux's own signature allows it; what comes back?
static void scen_w(void) {
    pid_t p = ready_child(6);
    errno = 0;
    long rv = raw_waitid(P_PID, p, NULL, WEXITED, NULL);
    printf("  ret=%ld errno=%d (0 = accepted and collected)\n", rv, errno);
    still_there(p, "collection");
}

// X: a record that straddles the end of a mapped page into an unmapped one -
// half writable. Does anything get written, or is the whole thing refused?
static void scen_x(void) {
    pid_t p = ready_child(6);
    long pg = sysconf(_SC_PAGESIZE);
    char *base = mmap(NULL, 2 * (size_t)pg, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (base == MAP_FAILED) { perror("mmap"); exit(1); }
    if (mprotect(base + pg, (size_t)pg, PROT_NONE) != 0) { perror("mprotect"); exit(1); }
    memset(base, 0xAA, (size_t)pg);
    siginfo_t *si = (siginfo_t *)(base + pg - 64); // 64 in, 64 out
    errno = 0;
    long rv = raw_waitid(P_PID, p, si, WEXITED, NULL);
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    printf("  si_signo=%d si_code=%d si_pid=%d\n", si->si_signo, si->si_code,
           si->si_pid);
    unsigned char *b = (unsigned char *)si;
    int all_aa = 1;
    for (unsigned i = 0; i < 64; i++)
        if (b[i] != 0xAA) all_aa = 0;
    printf("  first half untouched=%d\n", all_aa);
    still_there(p, "collection");
}

// Y: a null rusage with a good record (the ordinary path, as a control).
static void scen_y(void) {
    pid_t p = ready_child(6);
    siginfo_t si;
    memset(&si, 0xAA, sizeof si);
    errno = 0;
    long rv = raw_waitid(P_PID, p, &si, WEXITED, NULL);
    printf("  ret=%ld errno=%d\n", rv, errno);
    dump_si(&si, "record");
}

// Z: wait4's half - a bad *status with a good rusage. Is the rusage written and
// the child collected before the refusal?
static void scen_z(void) {
    pid_t p = ready_child(6);
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    errno = 0;
    long rv = raw_wait4(p, (int *)1, 0, &ru);
    printf("  ret=%ld errno=%d rusage_touched=%d\n", rv, errno, ru_touched(&ru));
    // Collected?
    int st = 0;
    errno = 0;
    long again = raw_wait4(p, &st, WNOHANG, NULL);
    printf("  second wait4 ret=%ld errno=%d (10=ECHILD means reaped)\n", again,
           errno);
}

// AA: wait4 with both bad, and wait4 with a bad rusage and a good status (the
// control the previous measurement used).
static void scen_aa(void) {
    pid_t p = ready_child(6);
    int st = 0x11223344;
    errno = 0;
    long rv = raw_wait4(p, &st, 0, (struct rusage *)1);
    printf("  ret=%ld errno=%d status=0x%08x\n", rv, errno, (unsigned)st);
}

// AB: EINVAL with a bad rusage and a good record. The rusage is copied only
// when an event was reported, so this must not turn into EFAULT.
static void scen_ab(void) {
    pid_t p = ready_child(6);
    siginfo_t si;
    memset(&si, 0xAA, sizeof si);
    errno = 0;
    long rv = raw_waitid(P_PID, p, &si, 0x4000, (struct rusage *)1);
    printf("  ret=%ld errno=%d (22=EINVAL) signo=%d pid=%d\n", rv, errno,
           si.si_signo, si.si_pid);
    still_there(p, "collection");
}

// AC: WNOHANG with nothing to report, and a bad rusage - "no event" is not an
// event, so no rusage copy.
static void scen_ac(void) {
    pid_t p = fork();
    if (p == 0) { pause(); _exit(0); }
    usleep(20000);
    siginfo_t si;
    memset(&si, 0xAA, sizeof si);
    errno = 0;
    long rv = raw_waitid(P_PID, p, &si, WEXITED | WNOHANG, (struct rusage *)1);
    printf("  ret=%ld errno=%d signo=%d pid=%d\n", rv, errno, si.si_signo,
           si.si_pid);
    kill(p, SIGKILL);
    waitpid(p, NULL, 0);
}

// AD: the bad idtype (P_PIDFD, which this host's kernel may serve) with a bad
// record - which error names the fault?
static void scen_ad(void) {
    errno = 0;
    long rv = raw_waitid(7, 0, unmapped(), WEXITED, NULL);
    printf("  ret=%ld errno=%d\n", rv, errno);
}

// AE: ECHILD with a *writable* seeded record. Is the record written on a
// refusal that never reached a child?
static void scen_ae(void) {
    siginfo_t si;
    memset(&si, 0xAA, sizeof si);
    errno = 0;
    long rv = raw_waitid(P_PID, 4000000, &si, WEXITED, NULL);
    printf("  ret=%ld errno=%d\n", rv, errno);
    dump_si(&si, "record");
}

// AF: WNOHANG with nothing to report, and a bad record.
static void scen_af(void) {
    pid_t p = fork();
    if (p == 0) { pause(); _exit(0); }
    usleep(20000);
    errno = 0;
    long rv = raw_waitid(P_PID, p, unmapped(), WEXITED | WNOHANG, NULL);
    printf("  ret=%ld errno=%d (14 means the record is written even with no event)\n",
           rv, errno);
    kill(p, SIGKILL);
    waitpid(p, NULL, 0);
}

// AG: a record whose *third* field straddles the page end, so the fields before
// it land and the one that faults does not. Does Linux write the earlier ones
// (per-field stores) or refuse the whole thing (one range check)?
static void scen_ag(void) {
    pid_t p = ready_child(6);
    long pg = sysconf(_SC_PAGESIZE);
    char *base = mmap(NULL, 2 * (size_t)pg, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (base == MAP_FAILED) { perror("mmap"); exit(1); }
    if (mprotect(base + pg, (size_t)pg, PROT_NONE) != 0) { perror("mprotect"); exit(1); }
    memset(base, 0xAA, (size_t)pg);
    // si_signo at +0, si_errno at +4, si_code at +8 - this base puts si_code at
    // page_end-3, so two of its four bytes are in the unmapped page.
    siginfo_t *si = (siginfo_t *)(base + pg - 11);
    errno = 0;
    long rv = raw_waitid(P_PID, p, si, WEXITED, NULL);
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    unsigned char *b = (unsigned char *)si;
    printf("  signo=0x%08x errno=0x%08x (0xAAAAAAAA = not written)\n",
           *(unsigned *)&b[0], *(unsigned *)&b[4]);
    still_there(p, "collection");
}

// AH: a `struct rusage` that straddles the page end - the rusage half of the
// same question. Linux copies it with one `copy_to_user`, which copies what it
// can and then answers EFAULT, so the mapped head is written and the tail is
// not.
static void scen_ah(void) {
    pid_t p = ready_child(6);
    long pg = sysconf(_SC_PAGESIZE);
    char *base = mmap(NULL, 2 * (size_t)pg, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (base == MAP_FAILED) { perror("mmap"); exit(1); }
    if (mprotect(base + pg, (size_t)pg, PROT_NONE) != 0) { perror("mprotect"); exit(1); }
    memset(base, 0xAA, (size_t)pg);
    struct rusage *ru = (struct rusage *)(base + pg - 64); // 64 in, 80 out
    errno = 0;
    long rv = raw_waitid(P_PID, p, NULL, WEXITED, ru);
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    unsigned char *b = (unsigned char *)ru;
    int head_aa = 1;
    for (unsigned i = 0; i < 64; i++)
        if (b[i] != 0xAA) head_aa = 0;
    printf("  first 64 bytes untouched=%d (0 = the head was written)\n", head_aa);
    still_there(p, "collection");
}

int main(void) {
    printf("sizeof(siginfo_t)=%zu sizeof(struct rusage)=%zu\n\n",
           sizeof(siginfo_t), sizeof(struct rusage));
    run("P: waitid, bad rusage, seeded record", scen_p);
    run("Q: waitid, bad record, good rusage", scen_q);
    run("R: waitid, both bad", scen_r);
    run("S: waitid EINVAL (no class), seeded record", scen_s);
    run("T: waitid EINVAL (no class), bad record", scen_t);
    run("U: waitid EINVAL (unknown bit), bad record", scen_u);
    run("V: waitid ECHILD, bad record", scen_v);
    run("W: waitid null record", scen_w);
    run("X: waitid record straddling into PROT_NONE", scen_x);
    run("Y: waitid null rusage (control)", scen_y);
    run("Z: wait4, bad status, good rusage", scen_z);
    run("AA: wait4, bad rusage, good status", scen_aa);
    run("AB: waitid EINVAL, bad rusage, good record", scen_ab);
    run("AC: waitid WNOHANG nothing, bad rusage", scen_ac);
    run("AD: waitid bad idtype, bad record", scen_ad);
    run("AE: waitid ECHILD, seeded record", scen_ae);
    run("AF: waitid WNOHANG nothing, bad record", scen_af);
    run("AG: waitid record with si_code straddling the page end", scen_ag);
    run("AH: waitid rusage straddling the page end", scen_ah);
    return 0;
}
