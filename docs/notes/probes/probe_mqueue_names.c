/* What the *kernel* wants in `mq_open`'s name, with the libc wrapper out of the
 * way: musl strips the leading '/' before calling, glibc rejects a name that has
 * none, so the wrapper's rule is not the ABI's. Raw `syscall(2)` here.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

static void try_open(const char *what, const char *name, int flags)
{
	struct {
		long flags, maxmsg, msgsize, curmsgs;
	} attr = { 0, 4, 16, 0 };
	errno = 0;
	long rc = syscall(SYS_mq_open, name, flags, 0600, &attr);
	int e = errno;
	printf("  %-34s name=\"%s\" -> rc %ld", what, name, rc);
	if (rc < 0)
		printf(" errno %s (%d)", strerror(e), e);
	printf("\n");
	if (rc >= 0) {
		syscall(SYS_mq_unlink, name);
		close((int)rc);
	}
}

int main(void)
{
	setvbuf(stdout, NULL, _IONBF, 0);
	printf("== the name as the kernel receives it ==\n");
	try_open("with leading slash", "/probe-raw", O_CREAT | O_RDWR);
	try_open("without leading slash", "probe-raw", O_CREAT | O_RDWR);
	try_open("leading slash then a slash", "/a/b", O_CREAT | O_RDWR);
	try_open("no leading, one inner slash", "a/b", O_CREAT | O_RDWR);
	try_open("empty string", "", O_CREAT | O_RDWR);
	static char longname[400];
	longname[0] = '/';
	// 254 x's after the slash = 255 chars including it.
	memset(longname + 1, 'x', 254);
	longname[255] = 0;
	try_open("255 chars with slash", longname, O_CREAT | O_RDWR);
	memset(longname + 1, 'x', 255);
	longname[256] = 0;
	try_open("256 chars with slash", longname, O_CREAT | O_RDWR);
	memset(longname + 1, 'x', 299);
	longname[300] = 0;
	try_open("300 chars with slash", longname, O_CREAT | O_RDWR);
	memset(longname, 'y', 254);
	longname[254] = 0;
	try_open("254 chars, no slash", longname, O_CREAT | O_RDWR);
	memset(longname, 'y', 255);
	longname[255] = 0;
	try_open("255 chars, no slash", longname, O_CREAT | O_RDWR);
	memset(longname, 'y', 256);
	longname[256] = 0;
	try_open("256 chars, no slash", longname, O_CREAT | O_RDWR);
	// Does a name with a slash collide with the same name without one?
	printf("\n== does '/' matter for identity? ==\n");
	errno = 0;
	long a = syscall(SYS_mq_open, "/same", O_CREAT | O_RDWR, 0600, &(int[4]){0, 4, 16, 0}[0]);
	long b = syscall(SYS_mq_open, "same", O_CREAT | O_RDWR, 0600, &(int[4]){0, 4, 16, 0}[0]);
	printf("  \"/same\" -> %ld (errno %d), \"same\" -> %ld (errno %d)\n", a, a < 0 ? errno : 0, b, b < 0 ? errno : 0);
	if (a >= 0)
		syscall(SYS_mq_unlink, "/same");
	if (b >= 0) {
		syscall(SYS_mq_unlink, "same");
		close((int)b);
	}
	if (a >= 0)
		close((int)a);
	return 0;
}
