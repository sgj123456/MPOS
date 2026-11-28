/* What does Linux do to a FIFO when the task parked in its *open* dies?
 *
 * `docs/uapi/` §5.2 names one residual of the FIFO's rendezvous: a fatal signal
 * delivered to a task parked in `open` must give back the read/write count that
 * open took, and this kernel's `exit`-inside-the-wait loses it. The claim that
 * Linux gives it back (its `fifo_open`'s `err_rd:` label, reached because
 * `wait_event_interruptible` returns `-ERESTARTSYS` for a fatal signal too) is
 * measured here rather than recalled.
 *
 * Three questions, in order:
 *
 *   1. does a *parked* opener count? (the premise: while the child is parked in
 *      `open(O_RDONLY)`, a non-blocking writer's open succeeds);
 *   2. a parked **reader** killed by a fatal signal - does the FIFO still count
 *      a reader? (a non-blocking writer's open is `ENXIO` if it does not);
 *   3. a parked **writer** killed the same way - does the FIFO still count a
 *      writer? (a non-blocking reader reads 0 - end of stream - if it does not).
 *
 * The killer is the child's own `ITIMER_REAL`: it is armed *before* the open, and
 * the open cannot return without a peer, so the signal can only arrive inside the
 * park. SIGALRM's default action terminates, which is the "fatal" case.
 *
 * Build: cc -O0 -o /tmp/probe_fifo_park .workbuddy/probe_fifo_park.c
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static const char *path = "/tmp/probe_fifo_park";

/* Fork a child that arms ITIMER_REAL for `ms` and then does a *blocking* open of
 * `flags`. A child whose open returned exits 101 (so a false pass is visible);
 * one the timer killed is a signal death to `waitpid`. */
static pid_t parked_opener(int flags, int ms) {
    pid_t kid = fork();
    if (kid == 0) {
        struct itimerval it = {
            .it_interval = {0, 0},
            .it_value = {ms / 1000, (ms % 1000) * 1000},
        };
        setitimer(ITIMER_REAL, &it, NULL);
        int fd = open(path, flags, 0644);
        fprintf(stderr, "  [child] open(%#x) returned %d errno %d\n", flags, fd, errno);
        _exit(fd < 0 ? 100 : 101);
    }
    return kid;
}

static void report_death(const char *who, pid_t kid) {
    int st = 0;
    waitpid(kid, &st, 0);
    if (WIFSIGNALED(st)) {
        printf("  %s killed: WIFSIGNALED, WTERMSIG=%d (%s)\n", who, WTERMSIG(st),
               strsignal(WTERMSIG(st)));
    } else {
        printf("  %s NOT killed: exit=%d  <-- the park returned, the fixture is wrong\n", who,
               WEXITSTATUS(st));
    }
}

int main(void) {
    unlink(path);
    if (mkfifo(path, 0666) != 0) {
        printf("mkfifo: %s\n", strerror(errno));
        return 1;
    }

    /* --- 1. a parked opener counts -------------------------------------- */
    printf("1. a reader parked in open(O_RDONLY), timer armed at 2000 ms\n");
    pid_t kid = parked_opener(O_RDONLY, 2000);
    usleep(200 * 1000);
    errno = 0;
    int w = open(path, O_WRONLY | O_NONBLOCK, 0644);
    printf("   open(O_WRONLY|O_NONBLOCK) while it is parked: %d errno=%d (%s)\n", w, errno,
           strerror(errno));
    printf("   [Linux: an fd, because a parked reader counts as a reader]\n");
    if (w >= 0) {
        close(w);
    }
    report_death("the parked reader (released by that writer)", kid);
    unlink(path);
    mkfifo(path, 0666);

    /* --- 2. a parked reader killed by a fatal signal --------------------- */
    printf("2. a reader parked in open(O_RDONLY), killed by SIGALRM inside the park\n");
    kid = parked_opener(O_RDONLY, 200);
    usleep(80 * 1000);
    report_death("the parked reader", kid);
    errno = 0;
    w = open(path, O_WRONLY | O_NONBLOCK, 0644);
    int e2 = errno;
    printf("   open(O_WRONLY|O_NONBLOCK) after that death: %d errno=%d (%s)\n", w, e2,
           strerror(e2));
    printf("   [Linux: -1/ENXIO (errno 6) - no reader is counted]\n");
    if (w >= 0) {
        close(w);
    }

    /* --- 3. a parked writer killed by a fatal signal --------------------- */
    printf("3. a writer parked in open(O_WRONLY), killed by SIGALRM inside the park\n");
    kid = parked_opener(O_WRONLY, 200);
    usleep(80 * 1000);
    report_death("the parked writer", kid);
    errno = 0;
    int rd = open(path, O_RDONLY | O_NONBLOCK, 0644);
    char b = 0;
    errno = 0;
    ssize_t n = rd < 0 ? -1 : read(rd, &b, 1);
    int e3 = errno;
    printf("   a reader's open=%d, read=%zd errno=%d (%s)\n", rd, n, e3, strerror(e3));
    printf("   [Linux: read 0 (end of stream) - no writer is counted]\n");
    if (rd >= 0) {
        close(rd);
    }

    /* --- 4. the rendezvous still pairs afterwards ------------------------ */
    printf("4. after both deaths the rendezvous still pairs\n");
    kid = fork();
    if (kid == 0) {
        int fd = open(path, O_RDONLY, 0644);
        char c;
        ssize_t got = read(fd, &c, 1);
        fprintf(stderr, "  [child] open=%d read=%zd\n", fd, got);
        _exit(got == 1 ? 0 : 1);
    }
    usleep(100 * 1000);
    int wp = open(path, O_WRONLY, 0644);
    ssize_t wrote = write(wp, "x", 1);
    close(wp);
    int st = 0;
    waitpid(kid, &st, 0);
    printf("   writer's blocking open=%d write=%zd; reader exit=%d\n", wp, wrote,
           WIFEXITED(st) ? WEXITSTATUS(st) : -1);
    printf("   [Linux: 3, 1, 0 - one round trip through the name]\n");

    unlink(path);
    return 0;
}
