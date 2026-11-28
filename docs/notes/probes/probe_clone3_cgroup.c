// Probe: clone3(2)'s CLONE_INTO_CGROUP on this host's Linux.
// Run as root: it makes a group under /sys/fs/cgroup and cleans it up.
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

#ifndef SYS_clone3
#define SYS_clone3 435
#endif
#define CLONE_INTO_CGROUP 0x0200000000UL
#define CLONE_CLEAR_SIGHAND 0x100000000UL
#define CLONE_PIDFD 0x00001000UL
#define CLONE_THREAD 0x00010000UL
#define CLONE_SIGHAND 0x00000800UL
#define CLONE_VM 0x00000100UL

struct clone_args {
	uint64_t flags, pidfd, child_tid, parent_tid, exit_signal, stack, stack_size, tls, set_tid, set_tid_size, cgroup;
};

static int cg_line(pid_t pid, char *out, size_t n) {
	char path[64]; snprintf(path, sizeof path, "/proc/%d/cgroup", (int)pid);
	int fd = open(path, O_RDONLY); if (fd < 0) return -1;
	ssize_t r = read(fd, out, n - 1); close(fd);
	if (r < 0) return -1;
	out[r] = 0;
	return 0;
}

static const char *e(int err) { static char b[64]; snprintf(b, sizeof b, "%s (%d)", strerrorname_np(err) ? strerrorname_np(err) : "?", err); return b; }

// Run one clone3 with the given args; wait for the child (which sleeps 200ms
// and exits 0) and report. Returns the child pid or -1 with errno in *errn.
static pid_t try_clone(uint64_t flags, int cgroup_fd, uint64_t exit_signal, int *errn) {
	struct clone_args a; memset(&a, 0, sizeof a);
	size_t stack = 1 << 20;
	void *st = mmap(NULL, stack, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS|MAP_STACK, -1, 0);
	if (st == MAP_FAILED) { *errn = errno; return -1; }
	a.flags = flags; a.cgroup = (uint64_t)(int64_t)cgroup_fd;
	a.stack = (uint64_t)st; a.stack_size = stack; a.exit_signal = exit_signal;
	errno = 0;
	long r = syscall(SYS_clone3, &a, sizeof a);
	if (r < 0) { *errn = errno; munmap(st, stack); return -1; }
	munmap(st, stack);
	int status; waitpid((pid_t)r, &status, 0);
	*errn = 0;
	return (pid_t)r;
}

int main(void) {
	setvbuf(stdout, NULL, _IONBF, 0);
	const char *group = "/sys/fs/cgroup/mposprobe";
	mkdir(group, 0755);
	char self[256]; cg_line(getpid(), self, sizeof self);
	printf("parent cgroup: %s", self);

	int dir = open(group, O_RDONLY|O_DIRECTORY|O_CLOEXEC);
	if (dir < 0) { printf("open group: %s\n", e(errno)); return 1; }
	int opath = open(group, O_PATH|O_DIRECTORY|O_CLOEXEC);
	int procs = open("/sys/fs/cgroup/mposprobe/cgroup.procs", O_RDONLY|O_CLOEXEC);
	int tmpdir = open("/tmp", O_RDONLY|O_DIRECTORY|O_CLOEXEC);
	int nullfd = open("/dev/null", O_RDONLY|O_CLOEXEC);

	// 1. The control: a plain dir fd, into an empty group.
	int err = 0;
	pid_t child = try_clone(CLONE_INTO_CGROUP, dir, SIGCHLD, &err);
	if (child < 0) printf("1 control: -1 %s\n", e(err));
	else { char line[256]; cg_line(child, line, sizeof line); printf("1 control: pid %d cgroup %s", (int)child, line); }

	// 2. The child's own fork stays in the group: run a child that forks a
	// grandchild and reports its pid, then sleeps.
	if (child >= 0) {
		int fds[2]; pipe(fds);
		struct clone_args a; memset(&a, 0, sizeof a);
		size_t stack = 1 << 20;
		void *st = mmap(NULL, stack, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS|MAP_STACK, -1, 0);
		a.flags = CLONE_INTO_CGROUP; a.cgroup = dir; a.stack = (uint64_t)st; a.stack_size = stack; a.exit_signal = SIGCHLD;
		long r = syscall(SYS_clone3, &a, sizeof a);
		if (r == 0) {
			close(fds[0]);
			pid_t g = fork();
			if (g == 0) { pause(); _exit(0); }
			write(fds[1], &g, sizeof g);
			sleep(1);
			_exit(0);
		}
		munmap(st, stack);
		close(fds[1]);
		pid_t g = -1; read(fds[0], &g, sizeof g); close(fds[0]);
		usleep(300000);
		if (g > 0) { char line[256]; if (cg_line(g, line, sizeof line) == 0) printf("2 grandchild (plain fork of an INTO child): %s", line); kill(g, SIGKILL); }
		kill((pid_t)r, SIGKILL); waitpid((pid_t)r, NULL, 0);
	}

	// 3. Wrong descriptors.
	int *fds[] = { &tmpdir, &nullfd, &procs, &opath };
	const char *names[] = { "tmpfs dir", "/dev/null", "cgroup.procs file", "O_PATH group dir" };
	for (int i = 0; i < 4; i++) {
		err = 0;
		pid_t p = try_clone(CLONE_INTO_CGROUP, *fds[i], SIGCHLD, &err);
		if (p < 0) printf("3 %s fd: -1 %s\n", names[i], e(err));
		else printf("3 %s fd: served pid %d\n", names[i], (int)p);
	}

	// 4. The same group as the caller's (the root) is a no-op success.
	int root = open("/sys/fs/cgroup", O_RDONLY|O_DIRECTORY|O_CLOEXEC);
	err = 0; pid_t p = try_clone(CLONE_INTO_CGROUP, root, SIGCHLD, &err);
	printf("4 into the caller's own group (root): %s\n", p < 0 ? e(err) : "served");

	// 5. The flag with cgroup = 0 (stdin) - an fd, not a null.
	err = 0; p = try_clone(CLONE_INTO_CGROUP, 0, SIGCHLD, &err);
	printf("5 cgroup = 0 (stdin): %s\n", p < 0 ? e(err) : "served");

	// 6. clone(2) carrying the bit: no cgroup field exists there.
	struct clone_args none; memset(&none, 0, sizeof none);
	void *st = mmap(NULL, 1<<20, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS|MAP_STACK, -1, 0);
	errno = 0;
	long r = syscall(SYS_clone, (unsigned long)(CLONE_INTO_CGROUP|SIGCHLD), (unsigned long)st + (1<<20), 0, 0, 0);
	if (r < 0) printf("6 clone(2) with the bit: -1 %s\n", e(errno));
	else { int status; waitpid((pid_t)r, &status, 0); printf("6 clone(2) with the bit: served pid %ld\n", r); }
	munmap(st, 1<<20);

	// 7. A thread (CLONE_THREAD|VM|SIGHAND) into a different group, and into
	// its own group.
	for (int i = 0; i < 2; i++) {
		int fd = i == 0 ? dir : root;
		struct clone_args a; memset(&a, 0, sizeof a);
		void *s = mmap(NULL, 1<<20, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS|MAP_STACK, -1, 0);
		a.flags = CLONE_INTO_CGROUP|CLONE_THREAD|CLONE_VM|CLONE_SIGHAND;
		a.cgroup = fd; a.stack = (uint64_t)s; a.stack_size = 1<<20; a.exit_signal = 0;
		errno = 0;
		r = syscall(SYS_clone3, &a, sizeof a);
		if (r < 0) printf("7 thread into %s: -1 %s\n", i == 0 ? "a different group" : "its own group", e(errno));
		else printf("7 thread into %s: served\n", i == 0 ? "a different group" : "its own group");
	}

	// 8. Error ordering: a bad cgroup fd beside an invalid exit_signal.
	err = 0; p = try_clone(CLONE_INTO_CGROUP, tmpdir, 99, &err);
	printf("8 bad fd + exit_signal 99: %s\n", p < 0 ? e(err) : "served");

	// 9. An unprivileged caller into a group it can only read.
	{
		pid_t kid = fork();
		if (kid == 0) {
			if (setgid(1000) || setuid(1000)) _exit(2);
			int d = open(group, O_RDONLY|O_DIRECTORY|O_CLOEXEC);
			if (d < 0) { printf("9 unprivileged open: %s\n", e(errno)); _exit(0); }
			struct clone_args a; memset(&a, 0, sizeof a);
			void *s = mmap(NULL, 1<<20, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS|MAP_STACK, -1, 0);
			a.flags = CLONE_INTO_CGROUP; a.cgroup = d; a.stack = (uint64_t)s; a.stack_size = 1<<20; a.exit_signal = SIGCHLD;
			errno = 0;
			long rr = syscall(SYS_clone3, &a, sizeof a);
			if (rr < 0) printf("9 unprivileged into a 0755 root group: -1 %s\n", e(errno));
			else { int st2; waitpid((pid_t)rr, &st2, 0); char line[256]; cg_line((pid_t)rr, line, sizeof line); printf("9 unprivileged into a 0755 root group: served (%s)", line); }
			_exit(0);
		}
		waitpid(kid, NULL, 0);
	}

	close(dir); close(opath); close(procs); close(tmpdir); close(nullfd); close(root);
	rmdir(group);
	return 0;
}
