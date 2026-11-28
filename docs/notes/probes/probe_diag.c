#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <sched.h>
#include <sys/syscall.h>
int main(void) {
    errno = 0;
    long r = syscall(SYS_setresuid, -1, 1, -1);
    printf("raw setresuid(-1,1,-1) -> %ld errno=%d %s\n", r, errno, strerror(errno));
    errno = 0;
    r = syscall(SYS_setresuid, 0xffffffffL, 1L, 0xffffffffL);
    printf("raw setresuid(0xffffffff,1,0xffffffff) -> %ld errno=%d %s\n", r, errno, strerror(errno));
    errno = 0;
    r = syscall(SYS_sched_getscheduler, 0);
    printf("raw sched_getscheduler(0) -> %ld errno=%d %s\n", r, errno, strerror(errno));
    errno = 0;
    r = sched_getscheduler(0);
    printf("glibc sched_getscheduler(0) -> %ld errno=%d %s\n", r, errno, strerror(errno));
    errno = 0;
    r = setresuid(-1, 1, -1);
    printf("glibc setresuid(-1,1,-1) -> %ld errno=%d %s\n", r, errno, strerror(errno));
    setresuid(-1, 0, -1);
    return 0;
}
