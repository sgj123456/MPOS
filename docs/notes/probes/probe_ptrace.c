/* Probe host Linux's ptrace ATTACH/DETACH answers for t-ptrace-attach. */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <errno.h>
#include <signal.h>
#include <sys/ptrace.h>
#include <sys/wait.h>
#include <sys/syscall.h>
#include <fcntl.h>
#include <time.h>

static void show(const char *tag, long r) {
    printf("%-52s -> %ld (errno=%d %s)\n", tag, r, r < 0 ? errno : 0,
           r < 0 ? strerror(errno) : "");
}

int main(void) {
    printf("yama=%d\n", open("/proc/sys/kernel/yama/ptrace_scope", O_RDONLY));

    /* control: no such pid */
    errno = 0;
    show("ATTACH 9999", ptrace(PTRACE_ATTACH, 9999, 0, 0));

    pid_t child = fork();
    if (child == 0) {
        struct timespec ts = {2, 0};
        nanosleep(&ts, 0);
        _exit(0);
    }
    errno = 0;
    show("SETSIGINFO on live but untraced child",
         ptrace(PTRACE_SETSIGINFO, child, 0, 0));
    errno = 0;
    show("ATTACH own child", ptrace(PTRACE_ATTACH, child, 0, 0));
    errno = 0;
    show("DETACH child with SIGCONT",
         ptrace(PTRACE_DETACH, child, 0, (void *)(long)SIGCONT));

    /* orphan: grandchild reparented to init, not ours any more */
    unlink("/tmp/probe_ptrace.pid");
    pid_t inter = fork();
    if (inter == 0) {
        pid_t orphan = fork();
        if (orphan == 0) {
            struct timespec ts = {10, 0};
            nanosleep(&ts, 0);
            _exit(0);
        }
        char out[16];
        int n = snprintf(out, sizeof out, "%d", orphan);
        int fd = open("/tmp/probe_ptrace.pid", O_WRONLY | O_CREAT, 0644);
        write(fd, out, n);
        close(fd);
        _exit(0);
    }
    int st;
    waitpid(inter, &st, 0);
    struct timespec nap = {1, 0};
    nanosleep(&nap, 0);
    char buf[16] = {0};
    int fd = open("/tmp/probe_ptrace.pid", O_RDONLY);
    read(fd, buf, sizeof buf - 1);
    close(fd);
    pid_t orphan = atoi(buf);
    printf("orphan=%d\n", orphan);
    errno = 0;
    show("ATTACH orphan (not ours)", ptrace(PTRACE_ATTACH, orphan, 0, 0));
    errno = 0;
    show("DETACH orphan with SIGCONT",
         ptrace(PTRACE_DETACH, orphan, 0, (void *)(long)SIGCONT));
    /* leave the orphan alone */
    kill(orphan, SIGKILL);

    /* user stop: kill -STOP, WUNTRACED report, attach, detach(0) keeps stop */
    pid_t stopped = fork();
    if (stopped == 0) {
        struct timespec ts = {0, 800000000};
        nanosleep(&ts, 0);
        _exit(0);
    }
    errno = 0;
    show("kill -STOP", kill(stopped, SIGSTOP));
    int saw_stop = 0;
    for (int i = 0; i < 40; i++) {
        struct timespec ts = {0, 25000000};
        nanosleep(&ts, 0);
        st = 0;
        if (waitpid(stopped, &st, WNOHANG | WUNTRACED) > 0) {
            saw_stop = WIFSTOPPED(st);
            break;
        }
    }
    printf("user stop reported (WIFSTOPPED): %d\n", saw_stop);
    if (saw_stop) {
        errno = 0;
        show("ATTACH user-stopped", ptrace(PTRACE_ATTACH, stopped, 0, 0));
        errno = 0;
        show("DETACH user-stopped with 0", ptrace(PTRACE_DETACH, stopped, 0, 0));
        int gone = 0;
        for (int i = 0; i < 30; i++) {
            struct timespec ts = {0, 50000000};
            nanosleep(&ts, 0);
            st = 0;
            if (waitpid(stopped, &st, WNOHANG) > 0) { gone = 1; break; }
        }
        printf("collected after detach(0) (want 0): %d\n", gone);
        kill(stopped, SIGCONT);
        gone = 0;
        for (int i = 0; i < 40; i++) {
            struct timespec ts = {0, 50000000};
            nanosleep(&ts, 0);
            st = 0;
            if (waitpid(stopped, &st, WNOHANG) > 0) { gone = 1; break; }
        }
        printf("collected after user SIGCONT (want 1): %d\n", gone);
        if (!gone) kill(stopped, SIGKILL);
    }
    return 0;
}
