#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <sched.h>
#include <signal.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <sys/syscall.h>

static void show(const char *what, long rc) { int e = errno; printf("%-48s rc=%-4ld errno=%d (%s)\n", what, rc, e, strerror(e)); }
static int child_tid_word;
int main(void) {
    unsigned long addr = 0xdeadbeef;
    errno = 0; show("GET_TID_ADDRESS on a plain process", prctl(PR_GET_TID_ADDRESS, &addr));
    printf("  address = %#lx (0 = never set)\n", addr);
    errno = 0; show("GET_TID_ADDRESS with NULL", prctl(PR_GET_TID_ADDRESS, (unsigned long *)0));
    errno = 0; show("GET_TID_ADDRESS with a bad pointer", prctl(PR_GET_TID_ADDRESS, (unsigned long *)0x10));
    errno = 0; show("GET_TID_ADDRESS with extra args", prctl(PR_GET_TID_ADDRESS, &addr, 1, 0, 0));

    /* the address a clone(CLONE_CHILD_CLEARTID) child was given, read by the child */
    int p[2]; pipe(p);
    pid_t c = syscall(SYS_clone, CLONE_CHILD_CLEARTID | SIGCHLD, 0, 0, &child_tid_word, 0);
    if (c == 0) {
        unsigned long own = 0;
        long rc = prctl(PR_GET_TID_ADDRESS, &own);
        int ok = (rc == 0 && own == (unsigned long)&child_tid_word);
        (void)!write(p[1], &ok, sizeof ok);
        _exit(0);
    }
    int ok = -1; read(p[0], &ok, sizeof ok);
    waitpid(c, NULL, 0);
    printf("clone child reads its own clear-tid word -> %s (parent's word at %p, value now %d)\n",
           ok == 1 ? "yes" : "NO", (void *)&child_tid_word, child_tid_word);
    return 0;
}
