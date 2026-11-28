// Probe: kill(-1, sig)'s scope, measured inside a fresh user+pid namespace so
// nothing outside the probe can be signalled.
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
#include <stdint.h>

static volatile sig_atomic_t self_count;
static int thread_fn(void *arg) { (void)arg; for (;;) pause(); return 0; }
static void bump(int sig) { (void)sig; self_count++; }

static void write_file(const char *p, const char *s) {
	int fd = open(p, O_WRONLY); if (fd < 0) { perror(p); exit(2); }
	if (write(fd, s, strlen(s)) < 0) { perror("write"); exit(2); }
	close(fd);
}

// A parking loop: the signal's handler runs and we wake.
static void park_ms(int ms) { usleep(ms * 1000); }

int main(void) {
	setvbuf(stdout, NULL, _IONBF, 0);
	uid_t uid = getuid(); gid_t gid = getgid();
	if (unshare(CLONE_NEWUSER) != 0) { perror("unshare user"); return 2; }
	write_file("/proc/self/setgroups", "deny");
	char map[64];
	snprintf(map, sizeof map, "0 %d 1", uid); write_file("/proc/self/uid_map", map);
	snprintf(map, sizeof map, "0 %d 1", gid); write_file("/proc/self/gid_map", map);
	if (unshare(CLONE_NEWPID) != 0) { perror("unshare pid"); return 2; }

	pid_t kid = fork();
	if (kid < 0) { perror("fork"); return 2; }
	if (kid > 0) { int st; waitpid(kid, &st, 0); return 0; }

	// ---- pid 1 of the new namespace ----
	printf("probe pid=%d ppid=%d\n", getpid(), getppid());
	struct sigaction sa; memset(&sa, 0, sizeof sa);
	sa.sa_handler = bump; sigaction(SIGUSR1, &sa, NULL);

	// 1. The only process that exists is this one: kill(-1) has nobody.
	errno = 0;
	int r = kill(-1, SIGUSR1);
	printf("1 only self: kill(-1,SIGUSR1)=%d errno=%d(%s) self_count=%d\n",
	       r, errno, strerrorname_np(errno) ? strerrorname_np(errno) : "0", self_count);
	errno = 0;
	int r0 = kill(-1, 0);
	printf("1b only self: kill(-1,0)=%d errno=%d(%s)\n", r0, errno,
	       strerrorname_np(errno) ? strerrorname_np(errno) : "0");

	// 2. A sibling in its own process group, and a two-thread process.
	int a = fork();
	if (a == 0) {
		setpgid(0, 0);
		struct sigaction h; memset(&h, 0, sizeof h); h.sa_handler = bump; sigaction(SIGUSR1, &h, NULL);
		for (int i = 0; i < 200; i++) { usleep(5000); if (self_count) break; }
		_exit(self_count > 0 ? 0 : 1);
	}
	setpgid(a, a);
	int b = fork();
	if (b == 0) {
		// a second thread of this process, sharing the address space: the
		// handler's counter is shared by both, so two deliveries would read 2.
		static volatile sig_atomic_t shared;
		void *stack = mmap(NULL, 1 << 20, PROT_READ | PROT_WRITE,
		                   MAP_PRIVATE | MAP_ANONYMOUS | MAP_STACK, -1, 0);
		int tid = clone(thread_fn, (char *)stack + (1 << 20),
		                CLONE_THREAD | CLONE_VM | CLONE_SIGHAND | SIGCHLD, NULL);
		(void)tid;
		struct sigaction h; memset(&h, 0, sizeof h);
		// The handler increments a shared word through the global below: the
		// threads share memory, so one global is enough.
		h.sa_handler = bump; sigaction(SIGUSR1, &h, NULL);
		usleep(300000);
		_exit(self_count > 1 ? 2 : (self_count == 1 ? 0 : 1));
	}
	usleep(100000); // both children installed their handlers
	self_count = 0;
	errno = 0;
	r = kill(-1, SIGUSR1);
	printf("2 with %d and %d alive: kill(-1,SIGUSR1)=%d errno=%d self_count=%d\n",
	       a, b, r, errno, self_count);
	int sa_st = -1, sb_st = -1;
	waitpid(a, &sa_st, 0); waitpid(b, &sb_st, 0);
	printf("2 sibling in another pgrp exit=%d (0 received) ; two-thread process exit=%d (0 one copy)\n",
	       WEXITSTATUS(sa_st), WEXITSTATUS(sb_st));

	// 3. A nested pid namespace's process is not named by this one's kill(-1).
	int c = fork();
	if (c == 0) {
		if (unshare(CLONE_NEWPID) != 0) _exit(3);
		int g = fork();
		if (g == 0) {
			struct sigaction h; memset(&h, 0, sizeof h);
			h.sa_handler = (void (*)(int))_exit; // any signal ends it
			// A handler that cannot return cleanly: just die on delivery.
			signal(SIGUSR1, SIG_DFL);
			for (;;) pause();
		}
		usleep(150000);
		// Is the grandchild still there after the outer kill(-1)? The caller
		// (probe) will send it; we only observe.
		usleep(200000);
		int alive = (kill(g, 0) == 0);
		kill(g, SIGKILL);
		waitpid(g, NULL, 0);
		_exit(alive ? 0 : 1);
	}
	usleep(150000);
	self_count = 0;
	r = kill(-1, SIGUSR1);
	int sc_st = -1; waitpid(c, &sc_st, 0);
	printf("3 nested-ns child survives the outer kill(-1): exit=%d (0 survives)\n", WEXITSTATUS(sc_st));

	// 4. kill(-1, 0) with others present answers 0.
	errno = 0;
	r0 = kill(-1, 0);
	printf("4 with others alive: kill(-1,0)=%d errno=%d\n", r0, errno);
	(void)r;
	return 0;
}
