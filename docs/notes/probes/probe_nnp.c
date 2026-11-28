#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <stddef.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <linux/seccomp.h>
#include <linux/filter.h>
#include <sys/wait.h>

static void show(const char *what, long rc) {
    int e = errno;
    printf("%-52s rc=%-4ld errno=%d (%s)\n", what, rc, e, strerror(e));
}
static int get_nnp(void) { return (int)prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0); }
int main(void) {
    printf("fresh: get -> %d (uid %d)\n", get_nnp(), getuid());
    errno = 0; show("set(1, 0,0,0)", prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0));
    printf("  get -> %d (a GET with garbage args is %d)\n", get_nnp(),
           (int)prctl(PR_GET_NO_NEW_PRIVS));
    errno = 0; show("set(2, 0,0,0)", prctl(PR_SET_NO_NEW_PRIVS, 2, 0, 0, 0));
    errno = 0; show("set(1, 1,0,0)", prctl(PR_SET_NO_NEW_PRIVS, 1, 1, 0, 0));
    errno = 0; show("set(0, 0,0,0) (clearing)", prctl(PR_SET_NO_NEW_PRIVS, 0, 0, 0, 0));
    printf("  get -> %d (still set: it is one-way)\n", get_nnp());

    int p[2]; pipe(p);
    pid_t c = fork();
    if (c == 0) {
        int v = get_nnp();
        _exit(v == 1 ? 0 : 1);
    }
    int st; waitpid(c, &st, 0);
    printf("fork child inherits it -> %s\n", WIFEXITED(st) && WEXITSTATUS(st) == 0 ? "yes" : "NO");

    return 0;
}
