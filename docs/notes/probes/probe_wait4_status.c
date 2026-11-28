// `wait4`'s `*status` is a four-byte word: where its write happens, and what a
// pointer that cannot take all four bytes leaves behind.
//
// Item 51 moved the record and the rusage onto Linux's schedule and left one
// named corner: this kernel validates the whole four bytes with `buffer_ok`
// before storing, where Linux stores with `put_user` and takes the fault. The
// two only part company when the pointer straddles a page end, so that is what
// every scenario here aims at - plus the ordering questions that come with it
// (does the rusage still get filled, is the child still collected, is a *stop*
// still on the books after its report was refused).
//
// Every scenario runs in its own forked child so a reap here cannot affect the
// next. Raw syscall: a libc wrapper pre-validates and would answer its own
// `EFAULT`.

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

static void run(const char *name, void (*f)(void)) {
    printf("== %s\n", name);
    fflush(stdout);
    pid_t p = fork();
    if (p == 0) {
        f();
        _exit(0);
    }
    int st;
    waitpid(p, &st, 0);
    printf("\n");
}

static pid_t ready_child(int code) {
    pid_t p = fork();
    if (p == 0) _exit(code);
    usleep(50000); // dead and parked before the measured call
    return p;
}

// Two pages: the first writable, the second PROT_NONE. A pointer at the end of
// the first splits the four bytes between a page that can take them and one
// that cannot.
static unsigned char *split_pages(void) {
    unsigned char *p = mmap(NULL, 8192, PROT_READ | PROT_WRITE,
                            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) { perror("mmap"); exit(1); }
    memset(p, 0xAA, 8192); // seed both pages before the second loses write
    if (mprotect(p + 4096, 4096, PROT_NONE) != 0) { perror("mprotect"); exit(1); }
    return p;
}

static void *unmapped(void) {
    void *p = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) { perror("mmap"); exit(1); }
    return p;
}

// The bytes a refused write would have to leave alone, printed as the two the
// head page holds. `0xAA` everywhere = untouched.
static void head_bytes(unsigned char *base, const char *label) {
    printf("  [%s] bytes at page1[4094..4095] = %02x %02x (0xAA = untouched)\n",
           label, base[4094], base[4095]);
}

static void child_status(const char *label) {
    printf("  [%s] second wait4(WNOHANG) = ", label);
    int st = 0xAAAAAAAA;
    errno = 0;
    long rv = raw_wait4(-1, &st, WNOHANG, NULL);
    printf("ret=%ld errno=%d status=0x%x\n", rv, errno, st);
}

// A: control - the word sits whole inside the writable page.
static void scen_a(void) {
    unsigned char *b = split_pages();
    pid_t p = ready_child(7);
    int *st = (int *)(b + 4096 - 4);
    errno = 0;
    long rv = raw_wait4(p, st, 0, NULL);
    printf("  ret=%ld (pid=%d) errno=%d status=0x%x\n", rv, p, errno, *st);
    head_bytes(b, "head");
}

// B: two bytes in, two bytes out.
static void scen_b(void) {
    unsigned char *b = split_pages();
    pid_t p = ready_child(7);
    errno = 0;
    long rv = raw_wait4(p, (int *)(b + 4096 - 2), 0, NULL);
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    head_bytes(b, "head");
    child_status("collection");
}

// C: one byte in, three out.
static void scen_c(void) {
    unsigned char *b = split_pages();
    pid_t p = ready_child(7);
    errno = 0;
    long rv = raw_wait4(p, (int *)(b + 4096 - 1), 0, NULL);
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    head_bytes(b, "head");
    child_status("collection");
}

// D: three bytes in, one out - the narrowest straddle.
static void scen_d(void) {
    unsigned char *b = split_pages();
    pid_t p = ready_child(7);
    errno = 0;
    long rv = raw_wait4(p, (int *)(b + 4096 - 3), 0, NULL);
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    head_bytes(b, "head");
    child_status("collection");
}

// E: entirely in the unmapped page.
static void scen_e(void) {
    pid_t p = ready_child(7);
    errno = 0;
    long rv = raw_wait4(p, (int *)unmapped(), 0, NULL);
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    child_status("collection");
}

// F: a null status is "not interested", and the wait still happens.
static void scen_f(void) {
    pid_t p = ready_child(7);
    errno = 0;
    long rv = raw_wait4(p, NULL, 0, NULL);
    printf("  ret=%ld (pid=%d) errno=%d\n", rv, p, errno);
    child_status("collection");
}

// G: a refused status and a good rusage. Is the rusage still filled, i.e. does
// the status write sit before the copy?
static void scen_g(void) {
    unsigned char *b = split_pages();
    pid_t p = ready_child(7);
    struct rusage ru;
    memset(&ru, 0xAA, sizeof ru);
    errno = 0;
    long rv = raw_wait4(p, (int *)(b + 4096 - 2), 0, &ru);
    const unsigned char *rb = (const unsigned char *)&ru;
    int touched = 0;
    for (unsigned i = 0; i < sizeof ru; i++) if (rb[i] != 0xAA) touched = 1;
    printf("  ret=%ld errno=%d (14=EFAULT) rusage_touched=%d\n", rv, errno,
           touched);
    head_bytes(b, "head");
}

// H: a good status and a bad rusage. Is the status written before the refusal?
static void scen_h(void) {
    pid_t p = ready_child(7);
    int st = 0xAAAAAAAA;
    errno = 0;
    long rv = raw_wait4(p, &st, 0, (struct rusage *)unmapped());
    printf("  ret=%ld errno=%d (14=EFAULT) status=0x%x (0xAAAAAAAA = untouched)\n",
           rv, errno, st);
}

// I: both bad - which refusal, and what does the other leave?
static void scen_i(void) {
    unsigned char *b = split_pages();
    pid_t p = ready_child(7);
    errno = 0;
    long rv = raw_wait4(p, (int *)(b + 4096 - 2), 0, (struct rusage *)unmapped());
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    head_bytes(b, "head");
}

// J: nothing ready, WNOHANG. The zero answer must not touch a bad status.
static void scen_j(void) {
    unsigned char *b = split_pages();
    pid_t p = fork();
    if (p == 0) { pause(); _exit(0); } // alive, so ECHILD does not win
    int *st = (int *)(b + 4096 - 2);
    errno = 0;
    long rv = raw_wait4(p, st, WNOHANG, NULL);
    printf("  ret=%ld errno=%d (0 = nothing yet)\n", rv, errno);
    head_bytes(b, "head");
    kill(p, SIGKILL);
    raw_wait4(p, NULL, 0, NULL);
}

// K: no children at all, bad status. The selector's refusal must win.
static void scen_k(void) {
    while (raw_wait4(-1, NULL, WNOHANG, NULL) > 0) {}
    unsigned char *b = split_pages();
    errno = 0;
    long rv = raw_wait4(-1, (int *)(b + 4096 - 2), 0, NULL);
    printf("  ret=%ld errno=%d (10=ECHILD)\n", rv, errno);
    head_bytes(b, "head");
}

// L: a *stop*, refused. Is the stop still on the books afterwards?
static void scen_l(void) {
    unsigned char *b = split_pages();
    pid_t p = fork();
    if (p == 0) { kill(getpid(), SIGSTOP); _exit(0); }
    usleep(50000);
    int st = 0;
    errno = 0;
    long rv = raw_wait4(p, (int *)(b + 4096 - 2), WUNTRACED, NULL);
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    head_bytes(b, "head");
    errno = 0;
    rv = raw_wait4(p, &st, WUNTRACED | WNOHANG, NULL);
    printf("  [stop consumed?] second wait4 ret=%ld errno=%d status=0x%x "
           "(0x7f=stopped; 0 = the stop was lost)\n", rv, errno, st);
    kill(p, SIGKILL);
    raw_wait4(p, NULL, 0, NULL);
}

// M: a death by signal, refused - the child is still collected.
static void scen_m(void) {
    unsigned char *b = split_pages();
    pid_t p = fork();
    if (p == 0) { pause(); _exit(0); }
    usleep(20000);
    kill(p, SIGTERM);
    usleep(50000);
    errno = 0;
    long rv = raw_wait4(p, (int *)(b + 4096 - 2), 0, NULL);
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    child_status("collection");
}

// N: a mapped page that is readable but not writable - the refusal is the same
// as for an unmapped one, and nothing is written.
static void scen_n(void) {
    unsigned char *b = mmap(NULL, 8192, PROT_READ | PROT_WRITE,
                            MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (b == MAP_FAILED) { perror("mmap"); exit(1); }
    memset(b, 0xAA, 8192);
    if (mprotect(b + 4096, 4096, PROT_READ) != 0) { perror("mprotect"); exit(1); }
    pid_t p = ready_child(7);
    errno = 0;
    long rv = raw_wait4(p, (int *)(b + 4096 - 2), 0, NULL);
    printf("  ret=%ld errno=%d (14=EFAULT)\n", rv, errno);
    head_bytes(b, "head");
}

int main(void) {
    printf("sizeof(int)=%zu sizeof(struct rusage)=%zu\n\n", sizeof(int),
           sizeof(struct rusage));
    run("A: status whole inside the page (control)", scen_a);
    run("B: 2 bytes in, 2 in PROT_NONE", scen_b);
    run("C: 1 byte in, 3 in PROT_NONE", scen_c);
    run("D: 3 bytes in, 1 in PROT_NONE", scen_d);
    run("E: status entirely in PROT_NONE", scen_e);
    run("F: null status (control)", scen_f);
    run("G: refused status, good rusage", scen_g);
    run("H: good status, refused rusage", scen_h);
    run("I: both refused", scen_i);
    run("J: WNOHANG nothing, refused status", scen_j);
    run("K: ECHILD, refused status", scen_k);
    run("L: refused stop, then a good wait", scen_l);
    run("M: refused death by signal", scen_m);
    run("N: status in a read-only page", scen_n);
    return 0;
}
