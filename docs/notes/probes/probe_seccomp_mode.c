#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <sys/syscall.h>
#include <linux/seccomp.h>
int main(void) {
    errno = 0;
    long r = syscall(SYS_seccomp, SECCOMP_MODE_STRICT, 0, 0);
    printf("STRICT flags0 -> %ld errno=%d %s\n", r, errno, strerror(errno));
    return 0;
}
