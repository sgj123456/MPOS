#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#include <stdint.h>
#ifndef SYS_clone3
#define SYS_clone3 435
#endif
struct clone_args { uint64_t flags, pidfd, child_tid, parent_tid, exit_signal, stack, stack_size, tls, set_tid, set_tid_size, cgroup; };
int main(void) {
	setvbuf(stdout, NULL, _IONBF, 0);
	system("rmdir /sys/fs/cgroup/mposprobe 2>/dev/null");
	mkdir("/sys/fs/cgroup/mposprobe", 0755);
	int dir = open("/sys/fs/cgroup/mposprobe", O_RDONLY|O_DIRECTORY|O_CLOEXEC);
	int bad = open("/ticks", O_RDONLY|O_CLOEXEC); (void)bad;
	int nullfd = open("/dev/null", O_RDONLY|O_CLOEXEC);
	// a: bad cgroup fd beside a null pidfd destination -> EFAULT or EBADF?
	struct clone_args a; memset(&a, 0, sizeof a);
	a.flags = 0x0200000000UL | 0x00001000UL; a.cgroup = nullfd; a.pidfd = 0; a.exit_signal = SIGCHLD;
	errno = 0; long r = syscall(SYS_clone3, &a, sizeof a);
	printf("a bad cgroup + pidfd 0: %ld errno %d\n", r, errno);
	// b: good cgroup fd beside a null pidfd destination -> EFAULT?
	int stackfd = open("/proc/self/map_files/0", O_RDONLY); (void)stackfd;
	memset(&a, 0, sizeof a);
	a.flags = 0x0200000000UL | 0x00001000UL; a.cgroup = dir; a.pidfd = 0; a.exit_signal = SIGCHLD;
	errno = 0; r = syscall(SYS_clone3, &a, sizeof a);
	printf("b good cgroup + pidfd 0: %ld errno %d\n", r, errno);
	// c: bad cgroup fd beside a bad stack pair -> EINVAL?
	memset(&a, 0, sizeof a);
	a.flags = 0x0200000000UL; a.cgroup = nullfd; a.stack = 4096; a.exit_signal = SIGCHLD;
	errno = 0; r = syscall(SYS_clone3, &a, sizeof a);
	printf("c bad cgroup + stack only: %ld errno %d\n", r, errno);
	// d: bad cgroup fd beside an unknown flag bit -> EINVAL?
	memset(&a, 0, sizeof a);
	a.flags = 0x0200000000UL | (1UL << 40); a.cgroup = nullfd; a.exit_signal = SIGCHLD;
	errno = 0; r = syscall(SYS_clone3, &a, sizeof a);
	printf("d bad cgroup + unknown bit: %ld errno %d\n", r, errno);
	// e: the flag with a good fd but no exit_signal (0): served, a "clone" child?
	memset(&a, 0, sizeof a);
	a.flags = 0x0200000000UL; a.cgroup = dir; a.exit_signal = 0;
	errno = 0; r = syscall(SYS_clone3, &a, sizeof a);
	if (r == 0) _exit(0);
	printf("e exit_signal 0: %ld errno %d\n", r, errno);
	if (r > 0) waitpid((pid_t)r, NULL, 0);
	close(dir); close(nullfd); rmdir("/sys/fs/cgroup/mposprobe");
	return 0;
}
