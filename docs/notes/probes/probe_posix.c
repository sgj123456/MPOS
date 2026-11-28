/* Probe host Linux answers for t-posix's claims. */
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <fcntl.h>
#include <signal.h>
#include <sched.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <linux/capability.h>
#include <linux/seccomp.h>
#include <sys/personality.h>

static void show(const char *tag, long r) {
    printf("%-58s -> %ld (errno=%d %s)\n", tag, r, r < 0 ? errno : 0,
           r < 0 ? strerror(errno) : "");
}

int main(void) {
    /* identity */
    uid_t r_, e_, s_;
    show("getresuid", syscall(SYS_getresuid, &r_, &e_, &s_));
    printf("  uid: %d %d %d\n", r_, e_, s_);

    /* capabilities: v3 capget */
    struct __user_cap_header_struct hdr = {.version = 0x20080522, .pid = 0};
    struct __user_cap_data_struct data[2] = {{0, 0, 0xdeadbeef}, {0, 0, 0xdeadbeef}};
    show("capget v3", syscall(SYS_capget, &hdr, data));
    printf("  cap eff=%08x/%08x prm=%08x/%08x inh=%08x/%08x\n",
           data[0].effective, data[1].effective,
           data[0].permitted, data[1].permitted,
           data[0].inheritable, data[1].inheritable);
    printf("  CAP_LAST_CAP(libc)=%d\n", CAP_LAST_CAP);
    hdr.version = 0xdeadbeef;
    show("capget bad version", syscall(SYS_capget, &hdr, data));

    /* priority: raw door */
    show("getpriority raw (want 20)", syscall(SYS_getpriority, 0, 0));
    show("setpriority raw 5", syscall(SYS_setpriority, 0, 0, 5));
    show("setpriority raw 99 (clamp)", syscall(SYS_setpriority, 0, 0, 99));
    show("getpriority raw after clamp (want 1)", syscall(SYS_getpriority, 0, 0));
    show("setpriority bad which", syscall(SYS_setpriority, 3, 0, 0));

    /* sched */
    show("sched_getscheduler", syscall(SYS_sched_getscheduler, 0));
    int prio = -1;
    show("sched_getparam", syscall(SYS_sched_getparam, 0, &prio));
    printf("  param=%d\n", prio);
    show("get_priority_max OTHER", syscall(SYS_sched_get_priority_max, 0));
    show("get_priority_max FIFO", syscall(SYS_sched_get_priority_max, 1));
    show("get_priority_min FIFO", syscall(SYS_sched_get_priority_min, 1));
    show("get_priority_max 99", syscall(SYS_sched_get_priority_max, 99));
    show("setscheduler OTHER prio0", syscall(SYS_sched_setscheduler, 0, 0, (int[]){0}));
    show("setscheduler OTHER prio5", syscall(SYS_sched_setscheduler, 0, 0, (int[]){5}));
    show("setparam prio0", syscall(SYS_sched_setparam, 0, (int[]){0}));
    show("setparam prio7", syscall(SYS_sched_setparam, 0, (int[]){7}));

    /* getcpu */
    unsigned cpu = 99, node = 99;
    show("getcpu", syscall(SYS_getcpu, &cpu, &node, 0));
    printf("  cpu=%u node=%u\n", cpu, node);

    /* personality */
    show("personality(0xffffffff) query", syscall(SYS_personality, 0xffffffff));
    show("personality(0) set default", syscall(SYS_personality, 0));
    show("personality(0x1000)", syscall(SYS_personality, 0x1000));

    /* vhangup */
    show("vhangup", syscall(SYS_vhangup));

    /* seccomp */
    show("seccomp op99", syscall(SYS_seccomp, 99, 0, 0));
    show("seccomp STRICT flags1", syscall(SYS_seccomp, SECCOMP_MODE_STRICT, 1, 0));
    show("seccomp FILTER null", syscall(SYS_seccomp, SECCOMP_MODE_FILTER, 0, 0));
    unsigned avail = 99;
    show("seccomp GET_ACTION_AVAIL 99", syscall(SYS_seccomp, 2, 0, &avail));
    printf("  avail word after refusal: %u\n", avail);
    /* strict child death */
    pid_t kid = fork();
    if (kid == 0) {
        long s = syscall(SYS_seccomp, SECCOMP_MODE_STRICT, 0, 0);
        long p = syscall(SYS_getpid);
        _exit(s == 0 ? (p < 0 ? 2 : 1) : 3);
    }
    int st = 0;
    waitpid(kid, &st, 0);
    printf("strict child: reaped=%d exit_by_signal=%d sig=%d\n",
           WIFEXITED(st) ? -1 : kid,
           WIFSIGNALED(st), WIFSIGNALED(st) ? WTERMSIG(st) : -1);

    /* unshare table (as root) */
    show("unshare(0)", syscall(SYS_unshare, 0));
    show("unshare CLONE_NEWNS", syscall(SYS_unshare, 0x00020000));
    show("unshare CLONE_NEWTIME", syscall(SYS_unshare, 0x00000080));
    show("unshare CLONE_NEWUTS", syscall(SYS_unshare, 0x04000000));
    show("unshare CLONE_THREAD", syscall(SYS_unshare, 0x00010000));
    show("unshare FILES|FS", syscall(SYS_unshare, 0x00000600));
    show("unshare CLONE_SETTLS", syscall(SYS_unshare, 0x00080000));
    show("unshare CLONE_PIDFD", syscall(SYS_unshare, 0x00001000));
    show("unshare 0x1", syscall(SYS_unshare, 0x1));
    show("unshare 0x21000", syscall(SYS_unshare, 0x00021000));

    /* setns */
    int pfd[2];
    show("pipe2", pipe2(pfd, 0));
    show("setns on a pipe", syscall(SYS_setns, pfd[0], 0));
    show("setns on 99", syscall(SYS_setns, 99, 0));

    /* tgkill probes */
    pid_t me = getpid(), tid = syscall(SYS_gettid);
    show("tgkill probe self", syscall(SYS_tgkill, me, tid, 0));
    show("tgkill probe dead tid 99", syscall(SYS_tgkill, me, 99, 0));
    show("tgkill wrong group", syscall(SYS_tgkill, 9999, tid, 0));

    /* mincore / mlock family */
    void *page = mmap(0, 4096, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    printf("mmap=%p\n", page);
    unsigned char vec[1] = {9};
    show("mincore fresh", mincore(page, 4096, vec));
    printf("  resident=%d (want 0)\n", vec[0]);
    show("mincore unaligned", mincore((char *)page + 1, 4096, vec));
    *(volatile char *)page = 1;
    vec[0] = 9;
    show("mincore touched", mincore(page, 4096, vec));
    printf("  resident=%d (want 1)\n", vec[0]);
    show("mlock", mlock(page, 4096));
    show("munlock", munlock(page, 4096));
    show("mlockall(1)", mlockall(MCL_CURRENT));
    show("mlockall(0x8)", mlockall(0x8));
    show("munlockall", munlockall());
    show("msync ASYNC", msync(page, 4096, MS_ASYNC));
    show("msync SYNC|ASYNC", msync(page, 4096, MS_SYNC | MS_ASYNC));
    return 0;
}
