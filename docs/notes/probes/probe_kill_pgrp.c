// Probe: does a signal aimed at a *process group* reach a multi-threaded
// process once or once per thread? Measured inside a fresh pid namespace.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>
static volatile sig_atomic_t count;
static void bump(int s) { (void)s; count++; }
static int idle(void *a) { (void)a; for (;;) pause(); return 0; }
static void wf(const char *p, const char *s) {
	int fd = open(p, O_WRONLY); if (fd < 0) _exit(9);
	if (write(fd, s, strlen(s)) < 0) _exit(9);
	close(fd);
}
int main(void) {
	setvbuf(stdout, NULL, _IONBF, 0);
	uid_t uid = getuid(); gid_t gid = getgid();
	if (unshare(CLONE_NEWUSER) != 0) { perror("unshare user"); return 2; }
	wf("/proc/self/setgroups", "deny");
	char m[64]; snprintf(m, sizeof m, "0 %d 1", uid); wf("/proc/self/uid_map", m);
	snprintf(m, sizeof m, "0 %d 1", gid); wf("/proc/self/gid_map", m);
	if (unshare(CLONE_NEWPID) != 0) { perror("unshare pid"); return 2; }
	pid_t kid = fork();
	if (kid > 0) { int st; waitpid(kid, &st, 0); return 0; }
	struct sigaction sa; memset(&sa, 0, sizeof sa); sa.sa_handler = bump; sigaction(SIGUSR1, &sa, 0);
	int b = fork();
	if (b == 0) {
		setpgid(0, 0);
		void *st = mmap(NULL, 1 << 20, PROT_READ | PROT_WRITE,
		                MAP_PRIVATE | MAP_ANONYMOUS | MAP_STACK, -1, 0);
		clone(idle, (char *)st + (1 << 20), CLONE_THREAD | CLONE_VM | CLONE_SIGHAND | SIGCHLD, NULL);
		usleep(400000);
		_exit(count > 1 ? count : (count == 1 ? 0 : 1));
	}
	setpgid(b, b);
	usleep(200000);
	count = 0;
	int r = kill(-b, SIGUSR1);
	int st = -1; waitpid(b, &st, 0);
	printf("kill(-pgrp) of a two-thread process: r=%d exit=%d count=%d\n", r, WEXITSTATUS(st), (int)count);
	return 0;
}
