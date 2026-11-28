// probe_unshare_flags.c - what does Linux's unshare(2) answer for the six
// thread-group flags, for a caller that *has* a sibling and for one that does
// not, and does the "split" actually split?
//
// The question the kernel's `unshare_verdict` has to answer, measured on the
// real machine rather than recalled: §6.3's "Step 1, landed" list says these six
// answer 0 for every caller here, and names the caller-with-siblings case as a
// divergence. Linux's own answers decide the direction.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static void *spin(void *arg) {
    (void)arg;
    for (;;) pause();
    return NULL;
}

struct flag {
    const char *name;
    int bit;
};

static struct flag FLAGS[] = {
    {"CLONE_VM", CLONE_VM},
    {"CLONE_FS", CLONE_FS},
    {"CLONE_FILES", CLONE_FILES},
    {"CLONE_SIGHAND", CLONE_SIGHAND},
    {"CLONE_THREAD", CLONE_THREAD},
    {"CLONE_SYSVSEM", CLONE_SYSVSEM},
};

// Measure one flag in a child process. `sibling` = make a live thread first.
static void measure(struct flag f, int with_sibling) {
    pid_t p = fork();
    if (p == 0) {
        pthread_t t;
        if (with_sibling) {
            if (pthread_create(&t, NULL, spin, NULL) != 0) {
                printf("%-14s sibling-thread creation failed\n", f.name);
                _exit(2);
            }
            usleep(50000);
        }
        errno = 0;
        long ret = syscall(SYS_unshare, (unsigned long)f.bit);
        int e = errno;
        printf("%-14s %-14s ret=%2ld errno=%-3d (%s)\n", f.name,
               with_sibling ? "with sibling" : "alone", ret, e,
               ret == 0 ? "served" : strerror(e));
        fflush(stdout);
        _exit(0);
    }
    int st = 0;
    waitpid(p, &st, 0);
}

// Does unshare(CLONE_FS) actually split the fs_struct? The sibling thread
// (optionally) unshares and then chdirs to /tmp; the main thread's own cwd is
// the observable - it follows the thread's chdir only if fs_struct is shared.
static void *chdir_thread(void *arg) {
    int unshare_first = (int)(long)arg;
    if (unshare_first) syscall(SYS_unshare, (unsigned long)CLONE_FS);
    chdir("/tmp");
    for (;;) pause();
    return NULL;
}

static void fs_scenario(const char *label, int unshare_first) {
    pid_t p = fork();
    if (p == 0) {
        chdir("/");
        pthread_t t;
        pthread_create(&t, NULL, chdir_thread, (void *)(long)unshare_first);
        usleep(100000); // let the chdir land
        char mine[256];
        if (getcwd(mine, sizeof mine) == NULL) strcpy(mine, "?");
        printf("%-30s main's own cwd after the thread chdir'd: %s\n", label, mine);
        fflush(stdout);
        _exit(0);
    }
    waitpid(p, NULL, 0);
}

// Does unshare(CLONE_FILES) split the descriptor table? The *caller* unshares
// and then closes a descriptor; the sibling's own /proc/<tid>/fd is the
// observable - it loses the descriptor only if the table is shared.
static void *park_thread(void *arg) {
    pid_t *tid = arg;
    *tid = syscall(SYS_gettid);
    for (;;) pause();
    return NULL;
}

static int tid_has_fd(pid_t tid, int fd) {
    char path[64];
    snprintf(path, sizeof path, "/proc/%d/fd/%d", tid, fd);
    return access(path, F_OK) == 0;
}

static void files_scenario(const char *label, int unshare_first) {
    pid_t p = fork();
    if (p == 0) {
        int pfd[2];
        pipe(pfd);
        pid_t tid = 0;
        pthread_t t;
        pthread_create(&t, NULL, park_thread, &tid);
        while (tid == 0) usleep(1000);
        if (unshare_first) syscall(SYS_unshare, (unsigned long)CLONE_FILES);
        close(pfd[0]);
        usleep(50000);
        printf("%-30s sibling still has fd %d after the caller closed it: %s\n",
               label, pfd[0], tid_has_fd(tid, pfd[0]) ? "yes (split)" : "no (shared)");
        fflush(stdout);
        _exit(0);
    }
    waitpid(p, NULL, 0);
}

int main(void) {
    printf("== unshare(2) of the six thread-group flags, Linux 7.2.9 ==\n");
    for (unsigned i = 0; i < sizeof FLAGS / sizeof FLAGS[0]; i++) {
        measure(FLAGS[i], 1);
        measure(FLAGS[i], 0);
    }

    printf("\n== does CLONE_FS actually split? ==\n");
    fs_scenario("shared (no unshare)", 0);
    fs_scenario("after unshare(CLONE_FS)", 1);

    printf("\n== does CLONE_FILES actually split? ==\n");
    files_scenario("shared (no unshare)", 0);
    files_scenario("after unshare(CLONE_FILES)", 1);
    return 0;
}
