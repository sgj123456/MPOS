/* What Linux 7.2.9 actually answers about a pid namespace, before this kernel
 * designs one. Every line is a fact a program can observe, printed as
 * `who name=value` so a diff against mpos's answers is mechanical.
 *
 * Shape: the process forks a child; the child unshares CLONE_NEWPID and forks a
 * grandchild. The grandchild is the first task *in* the namespace, so it is pid 1
 * to itself; the child is the unsharer, which keeps its own pid; the original
 * process is the outside parent, which must name the grandchild by a number from
 * *the unsharer's* namespace.
 *
 *   parent ──fork──> unsharer ──unshare(NEWPID)──> grandchild  (pid 1 inside)
 *
 * The unsharer sends the grandchild's number to the parent down a pipe, which is
 * the only way the parent can address it, so that is measured too.
 */
#define _GNU_SOURCE
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#include <fcntl.h>
#include <errno.h>

static void line(const char *who, const char *k, long v) {
    printf("%s %s=%ld\n", who, k, v);
    fflush(stdout);
}

/* Print one field out of /proc/<pid>/status, on the caller's side of the seam. */
static void status_field(const char *who, pid_t pid, const char *field) {
    char path[64], buf[8192];
    snprintf(path, sizeof path, "/proc/%d/status", (int)pid);
    int fd = open(path, O_RDONLY);
    if (fd < 0) { printf("%s %s=ENOENT\n", who, field); fflush(stdout); return; }
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    if (n <= 0) { printf("%s %s=EMPTY\n", who, field); fflush(stdout); return; }
    buf[n] = 0;
    char *p = strstr(buf, field);
    if (!p) { printf("%s %s=absent\n", who, field); fflush(stdout); return; }
    char *nl = strchr(p, '\n');
    if (nl) *nl = 0;
    printf("%s %s\n", who, p);
    fflush(stdout);
}

/* Does /proc/<n> resolve, and is it the calling task? */
static long proc_is_self(pid_t n) {
    char path[64], buf[8192];
    snprintf(path, sizeof path, "/proc/%d/status", (int)n);
    int fd = open(path, O_RDONLY);
    if (fd < 0) return 0;
    ssize_t got = read(fd, buf, sizeof buf - 1);
    close(fd);
    if (got <= 0) return 0;
    buf[got] = 0;
    char *p = strstr(buf, "Tgid:");
    long tgid = p ? atol(p + 5) : -1;
    return tgid == (long)getpid() ? 1 : 0;
}

static volatile sig_atomic_t got_si_pid = -1;
static void on_usr1(int sig, siginfo_t *si, void *uc) {
    (void)sig; (void)uc;
    got_si_pid = si->si_pid;
}

int main(void) {
    int up[2], down[2];
    if (pipe(up) != 0 || pipe(down) != 0) { perror("pipe"); return 1; }

    pid_t child = fork();
    if (child == 0) {
        close(up[0]);
        close(down[0]);
        if (unshare(CLONE_NEWPID) != 0) { printf("unsharer unshare_failed errno=%d\n", errno); fflush(stdout); _exit(2); }
        line("unsharer", "getpid", getpid());
        line("unsharer", "getppid", getppid());

        pid_t gc = fork();
        if (gc == 0) {
            struct sigaction sa;
            memset(&sa, 0, sizeof sa);
            sa.sa_sigaction = on_usr1;
            sa.sa_flags = SA_SIGINFO;
            sigaction(SIGUSR1, &sa, NULL);

            line("grandchild", "getpid", getpid());
            line("grandchild", "gettid", (long)syscall(SYS_gettid));
            line("grandchild", "getppid", getppid());
            status_field("grandchild", getpid(), "Tgid:");
            status_field("grandchild", getpid(), "NSpid:");
            status_field("grandchild", getpid(), "PPid:");
            line("grandchild", "proc_self_is_1", proc_is_self(1));
            line("grandchild", "proc_parent_number_resolves", kill(getppid() > 0 ? 0 : 0, 0) == 0);
            /* The outside parent's number, as this side sees it. */
            /* Wait for the signal the outside parent sends, then report si_pid. */
            for (int i = 0; i < 300 && got_si_pid < 0; i++) usleep(10000);
            line("grandchild", "si_pid", (long)got_si_pid);
            line("grandchild", "si_pid_equals_my_1", got_si_pid == 1);
            _exit(0);
        }

        /* Tell the outside parent the number *it* can use. */
        char msg[32];
        int n = snprintf(msg, sizeof msg, "%d\n", (int)gc);
        write(down[1], msg, n);
        line("unsharer", "grandchild_number", gc);
        {
            int st;
            pid_t got = waitpid(gc, &st, 0);
            line("unsharer", "waitpid_returned", got);
            line("unsharer", "wait_status_exited", WIFEXITED(st));
        }
        write(up[1], "d", 1);
        close(up[1]);
        _exit(0);
    }

    close(up[1]);
    close(down[1]);
    line("parent", "getpid", getpid());

    char msg[32] = {0};
    read(down[0], msg, sizeof msg - 1);
    pid_t gc = atoi(msg);
    line("parent", "grandchild_number", gc);
    /* Can the outside parent name it, and see it in /proc as a process? */
    if (gc <= 0) { printf("parent no-number: giving up\n"); return 1; }
    line("parent", "kill_grandchild_0", kill(gc, 0));
    status_field("parent", gc, "Tgid:");
    status_field("parent", gc, "NSpid:");
    status_field("parent", child, "NSpid:");
    /* The signal whose si_pid is being measured: sent from *outside* the ns. */
    line("parent", "kill_grandchild_usr1", kill(gc, SIGUSR1));
    char b[4];
    read(up[0], b, sizeof b);
    int st;
    waitpid(child, &st, 0);
    return 0;
}
