// The pidfd corners the first five probes left open: the order of the
// refusals, and the exact fstat shape of the descriptor.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef P_PIDFD
#define P_PIDFD 3
#endif

static void say(const char *fmt, ...) {
    va_list ap; va_start(ap, fmt); vprintf(fmt, ap); va_end(ap);
    putchar('\n'); fflush(stdout);
}
static const char *errname(int e) {
    switch (e) {
    case 0: return "0"; case EAGAIN: return "EAGAIN"; case EBADF: return "EBADF";
    case ECHILD: return "ECHILD"; case EFAULT: return "EFAULT"; case EINVAL: return "EINVAL";
    case EPERM: return "EPERM"; case ESRCH: return "ESRCH"; case ENOENT: return "ENOENT";
    default: return "?";
    }
}
#define SHOW(expr) do { errno = 0; long r_ = (long)(expr); int e_ = errno; \
    say("%-70s = %-10ld errno %d %s", #expr, r_, e_, errname(e_)); } while (0)

static void on_alarm(int sig) { (void)sig; }

static pid_t child_pause(void) {
    pid_t p = fork();
    if (p == 0) { for (;;) pause(); }
    return p;
}

int main(void) {
    say("== pidfd probe 6, Linux 7.2.11 ==");
    int c = child_pause();
    int cfd = (int)syscall(SYS_pidfd_open, c, 0);
    say("child=%d pidfd=%d", c, cfd);
    int devnull = open("/dev/null", O_RDONLY);

    // 1. send_signal's refusals, in order.
    SHOW(syscall(SYS_pidfd_send_signal, devnull, 0, NULL, 0));
    SHOW(syscall(SYS_pidfd_send_signal, 9999, 0, NULL, 0xffffffff));
    SHOW(syscall(SYS_pidfd_send_signal, cfd, 0, NULL, 0xffffffff));
    SHOW(syscall(SYS_pidfd_send_signal, cfd, 999, NULL, 0xffffffff));
    SHOW(syscall(SYS_pidfd_send_signal, devnull, 999, (void *)1, 0));
    SHOW(syscall(SYS_pidfd_send_signal, 9999, 999, (void *)1, 0));
    SHOW(syscall(SYS_pidfd_send_signal, cfd, 999, (void *)1, 0));

    siginfo_t info;
    memset(&info, 0, sizeof info);
    info.si_signo = SIGTERM;
    info.si_code = SI_USER;
    SHOW(syscall(SYS_pidfd_send_signal, cfd, 999, &info, 0));
    info.si_code = SI_TKILL;
    SHOW(syscall(SYS_pidfd_send_signal, cfd, 999, &info, 0));
    info.si_code = SI_QUEUE;
    SHOW(syscall(SYS_pidfd_send_signal, cfd, 999, &info, 0));
    // flags=3 with a bad info: which comes first?
    SHOW(syscall(SYS_pidfd_send_signal, cfd, 0, (void *)1, 3));
    // flags=3 with a bad fd
    SHOW(syscall(SYS_pidfd_send_signal, 9999, 0, NULL, 3));
    // sig matching the info's si_signo: an invalid signal number and the
    // kernel-code refusal, to see which question comes first.
    info.si_signo = 999;
    info.si_code = SI_QUEUE;
    SHOW(syscall(SYS_pidfd_send_signal, cfd, 999, &info, 0));
    info.si_code = SI_USER;
    SHOW(syscall(SYS_pidfd_send_signal, cfd, 999, &info, 0));
    // sig=0 with a matching zero signo and a kernel code
    info.si_signo = 0;
    SHOW(syscall(SYS_pidfd_send_signal, cfd, 0, &info, 0));
    // sig=0 with a *non-matching* signo
    info.si_signo = SIGTERM;
    SHOW(syscall(SYS_pidfd_send_signal, cfd, 0, &info, 0));

    // 2. a pidfd of a non-child that is *alive*: EPERM is about authority,
    //    ECHILD about the wait. Confirm send on pid 1 is EPERM (uid mismatch).
    int p1 = (int)syscall(SYS_pidfd_open, 1, 0);
    SHOW(syscall(SYS_pidfd_send_signal, p1, 0, NULL, 0));

    // 3. waitid's option classes against a live and a dead pidfd.
    siginfo_t si;
    memset(&si, 0x5a, sizeof si);
    SHOW(waitid(P_PIDFD, (id_t)cfd, &si, WSTOPPED | WNOHANG));
    SHOW(waitid(P_PIDFD, (id_t)cfd, &si, WCONTINUED | WNOHANG));
    SHOW(waitid(P_PIDFD, (id_t)cfd, &si, WSTOPPED | WCONTINUED | WNOHANG));
    // WNOWAIT with WNOHANG on a live child
    SHOW(waitid(P_PIDFD, (id_t)cfd, &si, WEXITED | WNOHANG | WNOWAIT));
    // P_PIDFD with a negative id
    SHOW(waitid(P_PIDFD, (id_t)-1, &si, WEXITED | WNOHANG));

    // 4. block on a live pidfd and interrupt it with an alarm: EINTR?
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alarm;
    sigaction(SIGALRM, &sa, NULL);
    alarm(1);
    errno = 0;
    int wr = waitid(P_PIDFD, (id_t)cfd, &si, WEXITED);
    int we = errno;
    say("waitid(P_PIDFD, live, WEXITED) with alarm = %d errno %d %s", wr, we, errname(we));

    // 5. the descriptor's exact fstat shape, and whether O_CLOEXEC changes it.
    struct stat st;
    int fr = fstat(cfd, &st);
    say("fstat(pidfd)=%d mode=0%o size=%lld nlink=%llu dev=%llu ino=%llu blksize=%lld",
        fr, fr == 0 ? (unsigned)st.st_mode : 0, fr == 0 ? (long long)st.st_size : 0,
        fr == 0 ? (unsigned long long)st.st_nlink : 0,
        fr == 0 ? (unsigned long long)st.st_dev : 0,
        fr == 0 ? (unsigned long long)st.st_ino : 0,
        fr == 0 ? (long long)st.st_blksize : 0);
    say("S_ISREG=%d S_ISDIR=%d S_ISCHR=%d S_ISSOCK=%d S_ISFIFO=%d S_ISLNK=%d",
        S_ISREG(st.st_mode), S_ISDIR(st.st_mode), S_ISCHR(st.st_mode),
        S_ISSOCK(st.st_mode), S_ISFIFO(st.st_mode), S_ISLNK(st.st_mode));

    // 6. O_NONBLOCK is the only flag, and O_CLOEXEC is implied.
    int nfd = (int)syscall(SYS_pidfd_open, getpid(), O_NONBLOCK);
    say("pidfd_open(self, O_NONBLOCK) F_GETFD=0x%x", fcntl(nfd, F_GETFD));
    close(nfd);

    // 7. pidfd of a zombie is still *waitable*, and a second open sees it too.
    syscall(SYS_pidfd_send_signal, cfd, SIGKILL, NULL, 0);
    waitpid(c, NULL, 0);
    int z = fork();
    if (z == 0) _exit(3);
    usleep(100000);
    int zfd = (int)syscall(SYS_pidfd_open, z, 0);
    SHOW(waitid(P_PIDFD, (id_t)zfd, &si, WSTOPPED | WNOHANG));
    SHOW(waitid(P_PIDFD, (id_t)zfd, &si, WEXITED | WNOWAIT));
    SHOW(waitid(P_PIDFD, (id_t)zfd, &si, WEXITED | WNOWAIT));
    SHOW(waitid(P_PIDFD, (id_t)zfd, &si, WEXITED));
    SHOW(waitid(P_PIDFD, (id_t)zfd, &si, WEXITED | WNOHANG));
    close(zfd);
    waitpid(z, NULL, 0);

    close(p1);
    close(cfd);
    close(devnull);
    say("== done ==");
    return 0;
}
