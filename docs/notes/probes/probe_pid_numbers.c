// Probe: which namespace's number does each pid door answer with, for a caller
// *inside* a pid namespace? Run as an ordinary user: it makes its own
// user+pid namespace and never touches anything outside it.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>
#include <stdint.h>

struct clone_args { uint64_t flags, pidfd, child_tid, parent_tid, exit_signal, stack, stack_size, tls, set_tid, set_tid_size, cgroup; };
#define CNEWPID 0x20000000
#define CPARENT_SETTID 0x00100000

static void wf(const char *p, const char *s) {
	int fd = open(p, O_WRONLY); if (fd < 0) { perror(p); _exit(9); }
	if (write(fd, s, strlen(s)) < 0) _exit(9);
	close(fd);
}
static void announce(int w) { int me = getpid(); if (write(w, &me, sizeof me) != sizeof me) _exit(9); close(w); }
static int learn(int r) { int v = -1; if (read(r, &v, sizeof v) != sizeof v) return -1; close(r); return v; }

// clone3: flags, then the child announces its own getpid and exits 0.
static long raw_clone3(uint64_t flags, int w) {
	struct clone_args a; memset(&a, 0, sizeof a);
	a.flags = flags; a.exit_signal = SIGCHLD;
	long r = syscall(SYS_clone3, &a, sizeof a);
	if (r == 0) { announce(w); _exit(0); }
	return r;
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

	// ---- pid 1 of the new namespace ----
	printf("ns init getpid=%d ppid=%d\n", getpid(), getppid());
	int r, w;

	// 1. fork: the parent's answer, the child's own getpid, the wait's answer.
	int p1[2]; pipe(p1);
	int f = fork();
	if (f == 0) { announce(p1[1]); _exit(0); }
	close(p1[1]);
	int child_number = learn(p1[0]);
	int st; int waited = wait4(-1, &st, 0, NULL);
	printf("1 fork: parent answer %d, child getpid %d, wait4(-1) %d\n", f, child_number, waited);

	// 2. clone(CLONE_PARENT_SETTID): the word the parent's memory receives.
	int p2[2]; pipe(p2);
	int parent_tid = -1;
	f = syscall(SYS_clone, (long)(SIGCHLD | CPARENT_SETTID), 0L, &parent_tid, 0L, 0L);
	if (f == 0) { announce(p2[1]); _exit(0); }
	close(p2[1]);
	child_number = learn(p2[0]);
	waited = wait4(-1, &st, 0, NULL);
	printf("2 clone(PARENT_SETTID): parent_tid %d, child getpid %d, wait4(-1) %d\n",
	       parent_tid, child_number, waited);

	// 3. clone(CLONE_NEWPID|CLONE_PARENT_SETTID): the child is pid 1 to itself.
	int p3[2]; pipe(p3);
	parent_tid = -1;
	f = syscall(SYS_clone, (long)(SIGCHLD | CPARENT_SETTID | CNEWPID), 0L, &parent_tid, 0L, 0L);
	if (f == 0) { announce(p3[1]); _exit(0); }
	close(p3[1]);
	child_number = learn(p3[0]);
	waited = wait4(-1, &st, 0, NULL);
	printf("3 clone(NEWPID|PARENT_SETTID): parent_tid %d, child getpid %d, wait4(-1) %d\n",
	       parent_tid, child_number, waited);

	// 4. clone3: the return value, and the wait's.
	int p4[2]; pipe(p4);
	long c3 = raw_clone3(0, p4[1]);
	close(p4[1]);
	child_number = learn(p4[0]);
	waited = wait4(-1, &st, 0, NULL);
	printf("4 clone3: return %ld, child getpid %d, wait4(-1) %d\n", c3, child_number, waited);

	// 5. waitid(P_PID)'s si_pid for a named child.
	int p5[2]; pipe(p5);
	int n5 = fork();
	if (n5 == 0) { announce(p5[1]); _exit(0); }
	close(p5[1]);
	child_number = learn(p5[0]);
	siginfo_t si; memset(&si, 0, sizeof si);
	waitid(P_PID, child_number, &si, WEXITED);
	printf("5 waitid(P_PID, %d): si_pid %d\n", child_number, (int)si.si_pid);

	// 6. Inside a *nested* pid namespace the child's own number is 1, and its
	// parent's namespace knows it by another: which does clone(2)'s
	// CLONE_PARENT_SETTID carry? (Same shape as 3 but read from the child's
	// own copy of the word - it shares memory only with CLONE_VM, so the
	// child reports the value it sees.)
	int p6[2]; pipe(p6);
	parent_tid = -1;
	f = syscall(SYS_clone, (long)(SIGCHLD | CPARENT_SETTID | CNEWPID), 0L, &parent_tid, 0L, 0L);
	if (f == 0) {
		// A fresh pid namespace: pid 1 here. The word at parent_tid is in
		// this copy's memory - the value the kernel wrote before the copy.
		int seen = parent_tid;
		if (write(p6[1], &seen, sizeof seen) != sizeof seen) _exit(9);
		close(p6[1]);
		_exit(0);
	}
	close(p6[1]);
	int seen = -1; if (read(p6[0], &seen, sizeof seen) == sizeof seen) {}
	waited = wait4(-1, &st, 0, NULL);
	printf("6 child's copy of PARENT_SETTID: %d (parent's copy %d), wait4(-1) %d\n",
	       seen, parent_tid, waited);
	// 7. CLONE_CHILD_SETTID: which number does the *child's* own word carry
	// when the child is pid 1 of a namespace of its own?
	int p7[2]; pipe(p7);
	int child_word = -1;
	f = syscall(SYS_clone, (long)(SIGCHLD | 0x01000000 /*CLONE_CHILD_SETTID*/ | CNEWPID),
	            0L, 0L, &child_word, 0L);
	if (f == 0) {
		int seen7 = child_word;
		if (write(p7[1], &seen7, sizeof seen7) != sizeof seen7) _exit(9);
		close(p7[1]);
		_exit(0);
	}
	close(p7[1]);
	int seen7 = -1; if (read(p7[0], &seen7, sizeof seen7) == sizeof seen7) {}
	waited = wait4(-1, &st, 0, NULL);
	printf("7 CLONE_CHILD_SETTID|NEWPID: child's word %d (child getpid 1), wait4(-1) %d\n",
	       seen7, waited);

	(void)r; (void)w;
	return 0;
}
