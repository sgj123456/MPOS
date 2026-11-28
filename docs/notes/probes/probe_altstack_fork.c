#define _GNU_SOURCE
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>
int main(void) {
    size_t sz = 1 << 16;
    char *p = malloc(sz);
    stack_t ss = { .ss_sp = p, .ss_size = sz, .ss_flags = 0 };
    sigaltstack(&ss, NULL);
    pid_t k = fork();
    if (k == 0) {
        stack_t q; sigaltstack(NULL, &q);
        printf("fork child: flags=%d sp_same=%d size=%zu\n", q.ss_flags, q.ss_sp == p, q.ss_size);
        fflush(stdout); _exit(0);
    }
    waitpid(k, NULL, 0);
    stack_t q; sigaltstack(NULL, &q);
    printf("parent:     flags=%d sp_same=%d size=%zu\n", q.ss_flags, q.ss_sp == p, q.ss_size);
    return 0;
}
