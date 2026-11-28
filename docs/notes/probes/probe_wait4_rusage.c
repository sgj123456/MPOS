// probe_wait4_rusage.c - what Linux writes into wait4(2)'s and waitid(2)'s
// `struct rusage *`. Measured on this host before mpos touches anything.
//
// The mpos question: `handle_wait` reads args[0..2] and `handle_waitid` reads
// args[0..3], so both doors ignore the caller's rusage pointer entirely - a
// success that does less than Linux, the §3.2 wrong-shape class.
//
// Each scenario runs in its own forked child so RUSAGE_CHILDREN noise and
// signal dispositions cannot leak between them (the lesson the SIGCHLD probe
// paid for). The struct is pre-filled with 0xAA so the *zeroing* is visible
// too.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>

static void burn_ms(double ms) {
    struct timespec t0, t1;
    volatile double x = 0.0;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    for (;;) {
        for (int i = 0; i < 20000; i++) x += i * 0.5;
        clock_gettime(CLOCK_MONOTONIC, &t1);
        double d = (double)(t1.tv_sec - t0.tv_sec) * 1000.0 +
                   (double)(t1.tv_nsec - t0.tv_nsec) / 1e6;
        if (d >= ms) break;
    }
}

static void dump_ru(const char *label, const struct rusage *ru) {
    printf("  %-14s utime=%ld.%06ld stime=%ld.%06ld maxrss=%ld minflt=%ld majflt=%ld "
           "nvcsw=%ld nivcsw=%ld nswap=%ld inblock=%ld ixrss=%ld\n",
           label, (long)ru->ru_utime.tv_sec, (long)ru->ru_utime.tv_usec,
           (long)ru->ru_stime.tv_sec, (long)ru->ru_stime.tv_usec,
           (long)ru->ru_maxrss, (long)ru->ru_minflt, (long)ru->ru_majflt,
           (long)ru->ru_nvcsw, (long)ru->ru_nivcsw, (long)ru->ru_nswap,
           (long)ru->ru_inblock, (long)ru->ru_ixrss);
}

static long raw_wait4(pid_t pid, int *status, int options, struct rusage *ru) {
    return syscall(SYS_wait4, (long)pid, status, (long)options, ru);
}

static long raw_waitid(int idtype, long id, siginfo_t *si, int options,
                       struct rusage *ru) {
    return syscall(SYS_waitid, (long)idtype, (long)id, si, (long)options, ru);
}

static void run(const char *name, void (*f)(void)) {
    printf("== %s ==\n", name);
    fflush(stdout);
    pid_t p = fork();
    if (p == 0) {
        f();
        fflush(stdout);
        _exit(0);
    }
    int st;
    waitpid(p, &st, 0);
    printf("\n");
}

// A: a child that works, reaped by wait4 with a rusage pointer.
static void scen_a(void) {
    pid_t p = fork();
    if (p == 0) {
        burn_ms(200);
        _exit(7);
    }
    int st = 0;
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_wait4(p, &st, 0, &ru);
    printf("  ret=%ld errno=%d exited=%d code=%d\n", rv, errno, WIFEXITED(st),
           WEXITSTATUS(st));
    dump_ru("wait4", &ru);
    struct rusage rc;
    getrusage(RUSAGE_CHILDREN, &rc);
    dump_ru("children", &rc);
}

// B: a child that only exits - the shape guard.
static void scen_b(void) {
    pid_t p = fork();
    if (p == 0) _exit(0);
    int st = 0;
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_wait4(p, &st, 0, &ru);
    printf("  ret=%ld errno=%d\n", rv, errno);
    dump_ru("wait4", &ru);
}

// C: a child that works then stops itself, reported by a WUNTRACED wait4 with a
// rusage - the burn makes "was it written" unmistakable (a prefilled 0xAA shows
// as a huge negative, a fill shows ~0.150).
static void scen_c(void) {
    pid_t p = fork();
    if (p == 0) {
        burn_ms(150);
        raise(SIGSTOP);
        _exit(9);
    }
    usleep(100000);
    int st = 0;
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_wait4(p, &st, WUNTRACED, &ru);
    printf("  ret=%ld errno=%d stopped=%d stopsig=%d\n", rv, errno, WIFSTOPPED(st),
           WSTOPSIG(st));
    dump_ru("wait4(WAIT)", &ru);
    kill(p, SIGKILL);
    raw_wait4(p, &st, 0, NULL);
}

// D: the grandchild burns, the child does not - so the two candidate contents
// (own only vs own+children) give visibly different numbers.
static void scen_d(void) {
    pid_t p = fork();
    if (p == 0) {
        pid_t g = fork();
        if (g == 0) {
            burn_ms(200);
            _exit(0);
        }
        int gst;
        raw_wait4(g, &gst, 0, NULL);
        _exit(5);
    }
    int st = 0;
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_wait4(p, &st, 0, &ru);
    printf("  ret=%ld errno=%d code=%d\n", rv, errno, WEXITSTATUS(st));
    dump_ru("wait4", &ru);
}

// E: waitid(WEXITED) with a rusage pointer.
static void scen_e(void) {
    pid_t p = fork();
    if (p == 0) {
        burn_ms(200);
        _exit(3);
    }
    siginfo_t si;
    memset(&si, 0, sizeof si);
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_waitid(P_PID, p, &si, WEXITED, &ru);
    printf("  ret=%ld errno=%d si_pid=%d si_code=%d si_status=%d\n", rv, errno,
           si.si_pid, si.si_code, si.si_status);
    dump_ru("waitid", &ru);
}

// F: waitid(WEXITED|WNOWAIT) - the record is reported but the child is not
// collected. Does the rusage still get written?
static void scen_f(void) {
    pid_t p = fork();
    if (p == 0) {
        burn_ms(200);
        _exit(4);
    }
    siginfo_t si;
    memset(&si, 0, sizeof si);
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_waitid(P_PID, p, &si, WEXITED | WNOWAIT, &ru);
    printf("  ret=%ld errno=%d si_code=%d\n", rv, errno, si.si_code);
    dump_ru("waitid(NOWAIT)", &ru);
    int st;
    raw_wait4(p, &st, 0, NULL);
}

// G: a null rusage is the shape rustix's waitpid uses.
static void scen_g(void) {
    pid_t p = fork();
    if (p == 0) _exit(1);
    int st = 0;
    long rv = raw_wait4(p, &st, 0, NULL);
    printf("  ret=%ld errno=%d code=%d\n", rv, errno, WEXITSTATUS(st));
}

// H: waitid with the classes that are *not* a death (WSTOPPED) and a rusage.
static void scen_h(void) {
    pid_t p = fork();
    if (p == 0) {
        burn_ms(150);
        raise(SIGSTOP);
        _exit(9);
    }
    usleep(300000);
    siginfo_t si;
    memset(&si, 0, sizeof si);
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_waitid(P_PID, p, &si, WSTOPPED, &ru);
    printf("  ret=%ld errno=%d si_code=%d\n", rv, errno, si.si_code);
    dump_ru("waitid(STOP)", &ru);
    kill(p, SIGKILL);
    int st;
    raw_wait4(p, &st, 0, NULL);
}

// I: a resumed child, reported by a WCONTINUED wait4 with a rusage.
static void scen_i(void) {
    pid_t p = fork();
    if (p == 0) {
        burn_ms(150);
        raise(SIGSTOP);
        usleep(100000);
        _exit(2);
    }
    usleep(300000);
    int st = 0;
    raw_wait4(p, &st, WUNTRACED, NULL); // take the stop
    kill(p, SIGCONT);
    usleep(100000);
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_wait4(p, &st, WCONTINUED, &ru);
    printf("  ret=%ld errno=%d continued=%d\n", rv, errno, WIFCONTINUED(st));
    dump_ru("wait4(CONT)", &ru);
    raw_wait4(p, &st, 0, NULL);
}

// A "touched?" helper: did any byte move off the 0xAA prefill?
static int touched(const struct rusage *ru) {
    const unsigned char *b = (const unsigned char *)ru;
    for (size_t i = 0; i < sizeof(*ru); i++)
        if (b[i] != 0xAA) return 1;
    return 0;
}

// J: wait4 WNOHANG on a child that has not exited - the "no event" answer. Is
// the rusage written?
static void scen_j(void) {
    pid_t p = fork();
    if (p == 0) {
        usleep(400000);
        _exit(0);
    }
    int st = 0;
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_wait4(p, &st, WNOHANG, &ru);
    printf("  ret=%ld errno=%d touched=%d\n", rv, errno, touched(&ru));
    dump_ru("wait4(NOHANG)", &ru);
    raw_wait4(p, &st, 0, NULL);
}

// K: waitid WNOHANG on a child that has not exited.
static void scen_k(void) {
    pid_t p = fork();
    if (p == 0) {
        usleep(400000);
        _exit(0);
    }
    siginfo_t si;
    memset(&si, 0, sizeof si);
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_waitid(P_PID, p, &si, WEXITED | WNOHANG, &ru);
    printf("  ret=%ld errno=%d si_pid=%d si_signo=%d touched=%d\n", rv, errno,
           si.si_pid, si.si_signo, touched(&ru));
    dump_ru("waitid(NOHANG)", &ru);
    int st;
    raw_wait4(p, &st, 0, NULL);
}

// L: wait4 on a pid that is nobody's child (ECHILD).
static void scen_l(void) {
    int st = 0;
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_wait4(4000000, &st, 0, &ru);
    printf("  ret=%ld errno=%d touched=%d\n", rv, errno, touched(&ru));
}

// M: waitid on a pid that is nobody's child (ECHILD).
static void scen_m(void) {
    siginfo_t si;
    memset(&si, 0, sizeof si);
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    long rv = raw_waitid(P_PID, 4000000, &si, WEXITED, &ru);
    printf("  ret=%ld errno=%d touched=%d\n", rv, errno, touched(&ru));
}

// N: a bad rusage pointer on a reported death. The copy is a copy_to_user since
// v4.13, so this is safe to ask (a pre-4.13 kernel would have oopsed).
static void scen_n(void) {
    pid_t p = fork();
    if (p == 0) _exit(6);
    int st = 0x11223344;
    long rv = raw_wait4(p, &st, 0, (struct rusage *)1);
    printf("  wait4 ret=%ld errno=%d status=0x%08x (was *status written?)\n", rv,
           errno, (unsigned)st);
    // Was the child reaped anyway (the copy happens after do_wait)?
    long again = raw_wait4(p, &st, WNOHANG, NULL);
    printf("  second wait4 ret=%ld errno=%d (10=ECHILD means reaped)\n", again,
           errno);
}

// O: the same for waitid, with the record prefilled so "untouched" is visible.
static void scen_o(void) {
    pid_t p = fork();
    if (p == 0) _exit(6);
    siginfo_t si;
    memset(&si, 0xAA, sizeof si);
    long rv = raw_waitid(P_PID, p, &si, WEXITED, (struct rusage *)1);
    printf("  waitid ret=%ld errno=%d si_pid=%d si_code=%d (0xAA.. = untouched, "
           "-1431655766 = 0xAAAAAAAA)\n",
           rv, errno, si.si_pid, si.si_code);
}

int main(void) {
    printf("sizeof(struct rusage) = %zu\n\n", sizeof(struct rusage));
    run("A: wait4 rusage, child burned 200ms", scen_a);
    run("B: wait4 rusage, child only exited", scen_b);
    run("C: wait4(WUNTRACED) rusage, child stopped", scen_c);
    run("D: wait4 rusage, grandchild burned 200ms", scen_d);
    run("E: waitid(WEXITED) rusage, child burned 200ms", scen_e);
    run("F: waitid(WEXITED|WNOWAIT) rusage", scen_f);
    run("G: wait4 with a null rusage", scen_g);
    run("H: waitid(WSTOPPED) rusage", scen_h);
    run("I: wait4(WCONTINUED) rusage", scen_i);
    run("J: wait4 WNOHANG, no event", scen_j);
    run("K: waitid WNOHANG, no event", scen_k);
    run("L: wait4 ECHILD", scen_l);
    run("M: waitid ECHILD", scen_m);
    run("N: wait4 with a bad rusage pointer", scen_n);
    run("O: waitid with a bad rusage pointer", scen_o);
    return 0;
}
