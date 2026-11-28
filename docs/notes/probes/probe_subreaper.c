#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <signal.h>
#include <unistd.h>
#include <sys/prctl.h>
#include <sys/wait.h>

static void show(const char *what, long rc) {
    int e = errno;
    printf("%-44s rc=%-4ld errno=%d (%s)\n", what, rc, e, strerror(e));
}
static int get_sub(void) {
    int v = 0xffff;
    errno = 0;
    if (prctl(PR_GET_CHILD_SUBREAPER, &v) != 0) return -999;
    return v;
}
int main(void) {
    printf("fresh: get -> %d (ppid=%d)\n", get_sub(), getppid());
    errno = 0; show("set(1)", prctl(PR_SET_CHILD_SUBREAPER, 1));
    printf("  get -> %d\n", get_sub());
    errno = 0; show("set(7) (nonzero, not 1)", prctl(PR_SET_CHILD_SUBREAPER, 7));
    printf("  get -> %d\n", get_sub());
    errno = 0; show("get with NULL", prctl(PR_GET_CHILD_SUBREAPER, (int *)0));
    errno = 0; show("set(0)", prctl(PR_SET_CHILD_SUBREAPER, 0));
    printf("  get -> %d\n", get_sub());

    /* is it inherited by fork or exec? (a child reports what it reads) */
    prctl(PR_SET_CHILD_SUBREAPER, 1);
    int p[2]; pipe(p);
    pid_t c = fork();
    if (c == 0) {
        int v = get_sub();
        (void)!write(p[1], &v, sizeof v);
        _exit(0);
    }
    int got = -1;
    read(p[0], &got, sizeof got);
    waitpid(c, NULL, 0);
    printf("fork child reads %d (inherited=%s)\n", got, got == 1 ? "yes" : "no");

    /* the behaviour: an orphan comes to the subreaper, not to init */
    prctl(PR_SET_CHILD_SUBREAPER, 1);
    pid_t middle = fork();
    if (middle == 0) {
        pid_t grand = fork();
        if (grand == 0) {
            /* report our ppid after our parent has gone (retry briefly) */
            _exit(0);
        }
        _exit(0);   /* middle dies: the grandchild is orphaned */
    }
    int st;
    waitpid(middle, &st, 0);
    /* the grandchild should be ours to reap if we are its subreaper */
    pid_t reaped = waitpid(-1, &st, 0);
    printf("with subreaper: wait(-1) returned %d (middle=%d) status=%d\n", reaped, middle, WIFEXITED(st) ? WEXITSTATUS(st) : -1);
    if (reaped < 0) printf("  errno=%d (%s)\n", errno, strerror(errno));

    /* and without it, the same shape goes to init: our wait finds nothing */
    prctl(PR_SET_CHILD_SUBREAPER, 0);
    pid_t middle2 = fork();
    if (middle2 == 0) {
        pid_t grand = fork();
        if (grand == 0) { sleep(1); _exit(0); }
        _exit(0);
    }
    waitpid(middle2, &st, 0);
    usleep(200000);
    errno = 0;
    pid_t reaped2 = waitpid(-1, &st, WNOHANG);
    printf("without subreaper: wait(-1,WNOHANG) returned %d errno=%d (%s)\n", reaped2, errno, strerror(errno));
    return 0;
}
