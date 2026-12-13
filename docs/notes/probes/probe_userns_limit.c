/* What does Linux answer when the user-namespace ucount ceiling is reached?
 *
 * The ceiling in /proc/sys/user/max_user_namespaces is charged to the *real
 * uid* and counts live namespaces.  Two doors are measured:
 *   - unshare(CLONE_NEWUSER), repeatedly, from the namespace just made (a
 *     chain, so every live namespace stays charged until the process exits);
 *   - clone(CLONE_NEWUSER) once per child, with the children kept alive until
 *     the loop has finished (a set of siblings).
 *
 * Each experiment runs in a child of its own so the first one's namespaces are
 * gone before the second starts.  Run it as a fresh real uid under a lowered
 * ceiling; an unprivileged uid on a host with
 * kernel.apparmor_restrict_unprivileged_userns=1 is allowed one level only,
 * which is a host restriction rather than the ucount ceiling - run the probe
 * as root there if the chain is what is being measured.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static int sleeper(void *arg)
{
	(void)arg;
	for (;;)
		pause();
	return 0;
}

static void chain_unshare(void)
{
	int served = 0;

	for (int i = 0; i < 64; i++) {
		if (unshare(CLONE_NEWUSER) == 0) {
			served++;
			continue;
		}
		printf("unshare refused after %d: errno=%d (%s)\n", served, errno,
		       strerror(errno));
		printf("unshare-served=%d\n", served);
		return;
	}
	printf("unshare never refused, served=%d\n", served);
	printf("unshare-served=%d\n", served);
}

static void live_clone(void)
{
	int served = 0;
	int pids[64];
	char *stacks[64];

	for (int i = 0; i < 64; i++) {
		char *stack = malloc(256 * 1024);
		if (!stack)
			break;
		int pid = clone(sleeper, stack + 256 * 1024,
			       CLONE_NEWUSER | SIGCHLD, NULL);
		if (pid < 0) {
			printf("clone refused after %d: errno=%d (%s)\n", served,
			       errno, strerror(errno));
			free(stack);
			break;
		}
		pids[served] = pid;
		stacks[served] = stack;
		served++;
	}
	printf("clone-served=%d\n", served);
	for (int i = 0; i < served; i++) {
		kill(pids[i], SIGKILL);
		waitpid(pids[i], NULL, 0);
		free(stacks[i]);
	}
}

/* The same set through unshare: each child makes one namespace and then
 * blocks, so the count is live rather than a chain (and an unprivileged uid on
 * an AppArmor-restricted host may make first-level namespaces freely). */
static void live_unshare(void)
{
	int served = 0;
	int pids[64];

	for (int i = 0; i < 64; i++) {
		int fds[2];
		if (pipe(fds) != 0)
			break;
		pid_t pid = fork();
		if (pid == 0) {
			close(fds[0]);
			int error = unshare(CLONE_NEWUSER) == 0 ? 0 : errno;
			ssize_t wrote = write(fds[1], &error, sizeof(error));
			(void)wrote;
			close(fds[1]);
			if (error)
				_exit(0);
			for (;;)
				pause();
		}
		close(fds[1]);
		int error = -1;
		ssize_t got = read(fds[0], &error, sizeof(error));
		close(fds[0]);
		if (pid < 0 || got != sizeof(error)) {
			printf("unshare child failed after %d\n", served);
			break;
		}
		if (error != 0) {
			printf("unshare refused after %d: errno=%d (%s)\n", served,
			       error, strerror(error));
			waitpid(pid, NULL, 0);
			break;
		}
		pids[served] = pid;
		served++;
	}
	printf("unshare-live-served=%d\n", served);
	for (int i = 0; i < served; i++) {
		kill(pids[i], SIGKILL);
		waitpid(pids[i], NULL, 0);
	}
}

static void run_in_child(const char *name, void (*fn)(void))
{
	pid_t pid = fork();
	if (pid == 0) {
		printf("--- %s ---\n", name);
		fn();
		_exit(0);
	}
	int status = 0;
	waitpid(pid, &status, 0);
	/* A user namespace's ucount is returned on its last reference's free,
	 * which can trail the reaping of the task that held it; let it settle so
	 * the next door is not measured against the previous experiment's
	 * charges. */
	sleep(1);
	if (!WIFEXITED(status) || WEXITSTATUS(status) != 0)
		printf("%s child status=0x%x\n", name, status);
}

int main(void)
{
	setvbuf(stdout, NULL, _IONBF, 0);
	printf("uid=%d euid=%d\n", getuid(), geteuid());
	run_in_child("unshare-live", live_unshare);
	run_in_child("clone-live", live_clone);
	run_in_child("unshare-chain", chain_unshare);
	return 0;
}