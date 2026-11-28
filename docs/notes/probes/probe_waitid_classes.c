// Whether a dead child with only WSTOPPED asked is ECHILD or the WNOHANG 0,
// for P_PID and P_PIDFD: the class question is the wait's, not the pidfd's.
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef P_PIDFD
#define P_PIDFD 3
#endif

static const char *errname(int e) {
    switch (e) { case 0: return "0"; case ECHILD: return "ECHILD"; case EINVAL: return "EINVAL";
                 case EBADF: return "EBADF"; default: return "?"; }
}
#define SHOW(expr) do { errno = 0; long r_ = (long)(expr); int e_ = errno; \
    printf("%-64s = %-6ld errno %d %s\n", #expr, r_, e_, errname(e_)); } while (0)

int main(void) {
    siginfo_t si;
    int status;
    // A live child.
    pid_t c = fork();
    if (c == 0) { for (;;) pause(); }
    int fd = (int)syscall(SYS_pidfd_open, c, 0);
    memset(&si, 0x5a, sizeof si);
    SHOW(waitid(P_PID, c, &si, WSTOPPED | WNOHANG));
    memset(&si, 0x5a, sizeof si);
    SHOW(waitid(P_PIDFD, fd, &si, WSTOPPED | WNOHANG));
    // Make it a zombie (not reaped).
    kill(c, SIGKILL);
    while (waitpid(c, &status, WNOHANG) == 0) usleep(1000);
    // The child is still in the table as a zombie? waitpid WNOHANG returned
    // the pid and reaped it; so use a second child and do not wait.
    close(fd);
    pid_t z = fork();
    if (z == 0) _exit(4);
    usleep(100000);
    int zfd = (int)syscall(SYS_pidfd_open, z, 0);
    memset(&si, 0x5a, sizeof si);
    SHOW(waitid(P_PID, z, &si, WSTOPPED | WNOHANG));
    memset(&si, 0x5a, sizeof si);
    SHOW(waitid(P_PIDFD, zfd, &si, WSTOPPED | WNOHANG));
    memset(&si, 0x5a, sizeof si);
    SHOW(waitid(P_PID, z, &si, WCONTINUED | WNOHANG));
    memset(&si, 0x5a, sizeof si);
    SHOW(waitid(P_PIDFD, zfd, &si, WCONTINUED | WNOHANG));
    memset(&si, 0x5a, sizeof si);
    SHOW(waitid(P_PID, z, &si, WEXITED | WNOHANG));
    memset(&si, 0x5a, sizeof si);
    SHOW(waitid(P_PIDFD, zfd, &si, WEXITED | WNOHANG));
    waitpid(z, &status, 0);
    close(zfd);
    return 0;
}
