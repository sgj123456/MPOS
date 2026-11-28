// probe_at_dirfd.c - what the `*at` family does with its dirfd when the name is
// absolute. MPOS answers EBADF for a dirfd nothing is open on whatever the name
// looks like; Linux is said to ignore the descriptor entirely when the name
// starts with '/'. Measured here, one line per call, on the host.
//
// Every call goes through syscall(2) and not through the libc wrapper: glibc
// rewrites `fchmodat`/`faccessat` (and, in newer releases, `fchmodat` with
// flags) into a `/proc/self/fd/<dirfd>/<name>` open whenever the dirfd is not
// AT_FDCWD, which would measure glibc's fallback rather than the kernel's rule.
//
// Three descriptor shapes are used:
//   closed   - the number FILENO_CLOSED, which nothing here ever opens, checked
//              with fcntl at startup (it must be far above anything a run opens,
//              or an `openat` that hands back the lowest free number quietly
//              makes it a live descriptor for the rest of the run - the first
//              version of this probe did exactly that with fd 5)
//   filefd   - open, and a regular file (/etc/passwd)
//   dirfd    - open, and a directory (/tmp)
//
// Build: cc -O0 -Wall -o probe_at_dirfd probe_at_dirfd.c && ./probe_at_dirfd

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/stat.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <unistd.h>

#ifndef SYS_faccessat2
#define SYS_faccessat2 439
#endif
#ifndef SYS_fchmodat2
#define SYS_fchmodat2 452
#endif

#define FILENO_CLOSED 1000

struct open_how {
	unsigned long long flags, mode, resolve;
};

static const char *SCRATCH = "/tmp/probe_at_dirfd.d";
static char F[128], F2[128], G[128], D1[128], L1[128], L2[128], L3[128], FIFO[128];

static int closed_fd = FILENO_CLOSED, filefd, dirfd_;
static int self_fd; /* the fixture the probe itself owns, for AT_EMPTY_PATH */

static void show(const char *what, long ret)
{
	int e = errno;
	printf("%-64s = %-5ld errno=%d\n", what, ret, e);
	errno = 0;
}

/* Print the answer, and close the descriptor when the call made one. */
#define SHOW(label, call)                     \
	do {                                  \
		long r_;                      \
		errno = 0;                    \
		r_ = (long)(call);            \
		show(label, r_);              \
		if (r_ >= 0 && r_ < 512)      \
			close((int)r_);       \
	} while (0)

#define ABS "--------- absolute name"

int main(void)
{
	struct stat st;
	struct statx stx;
	char buf[256];
	int f;

	if (fcntl(FILENO_CLOSED, F_GETFD) != -1) {
		printf("fd %d is open; pick a higher number\n", FILENO_CLOSED);
		return 1;
	}
	filefd = open("/etc/passwd", O_RDONLY);
	dirfd_ = open("/tmp", O_RDONLY | O_DIRECTORY);
	if (filefd < 0 || dirfd_ < 0) {
		perror("setup");
		return 1;
	}

	mkdir(SCRATCH, 0755);
	snprintf(F, sizeof F, "%s/f", SCRATCH);
	snprintf(F2, sizeof F2, "%s/f2", SCRATCH);
	snprintf(G, sizeof G, "%s/g", SCRATCH); /* never moved: the two-name cases
						 * and round 3 both need a name that
						 * still exists, and round 1 renames F */
	snprintf(D1, sizeof D1, "%s/d1", SCRATCH);
	snprintf(L1, sizeof L1, "%s/l1", SCRATCH);
	snprintf(L2, sizeof L2, "%s/l2", SCRATCH);
	snprintf(L3, sizeof L3, "%s/l3", SCRATCH);
	snprintf(FIFO, sizeof FIFO, "%s/fifo", SCRATCH);
	unlink(F);
	unlink(F2);
	unlink(G);
	unlink(L1);
	unlink(L2);
	unlink(L3);
	unlink(FIFO);
	rmdir(D1);
	f = open(F, O_CREAT | O_WRONLY | O_TRUNC, 0644);
	if (f >= 0) {
		if (write(f, "x", 1) != 1)
			perror("write");
		close(f);
	}
	f = open(G, O_CREAT | O_WRONLY | O_TRUNC, 0644);
	if (f >= 0) {
		if (write(f, "g", 1) != 1)
			perror("write");
		close(f);
	}
	self_fd = open(G, O_RDONLY); /* the caller's *own* file, for round 7 */

	printf("closed=%d filefd=%d(/etc/passwd) dirfd=%d(/tmp)\n", closed_fd,
	       filefd, dirfd_);

	printf("\n%s, a dirfd nothing is open on\n", ABS);
	SHOW("newfstatat(closed, \"/tmp\", &st, 0)",
	     syscall(SYS_newfstatat, closed_fd, "/tmp", &st, 0));
	SHOW("statx(closed, \"/tmp\", 0, BASIC_STATS, &stx)",
	     syscall(SYS_statx, closed_fd, "/tmp", 0, STATX_BASIC_STATS, &stx));
	SHOW("openat(closed, \"/etc/passwd\", O_RDONLY)",
	     syscall(SYS_openat, closed_fd, "/etc/passwd", O_RDONLY, 0));
	SHOW("faccessat2(closed, \"/tmp\", F_OK, 0)",
	     syscall(SYS_faccessat2, closed_fd, "/tmp", F_OK, 0));
	SHOW("readlinkat(closed, \"/proc/self/exe\", buf, 256)",
	     syscall(SYS_readlinkat, closed_fd, "/proc/self/exe", buf, 256));
	SHOW("utimensat(closed, F, NULL, 0)",
	     syscall(SYS_utimensat, closed_fd, F, NULL, 0));
	SHOW("mkdirat(closed, D1, 0755)",
	     syscall(SYS_mkdirat, closed_fd, D1, 0755));
	SHOW("unlinkat(closed, D1, AT_REMOVEDIR)",
	     syscall(SYS_unlinkat, closed_fd, D1, AT_REMOVEDIR));
	SHOW("symlinkat(\"/etc/passwd\", closed, L1)",
	     syscall(SYS_symlinkat, "/etc/passwd", closed_fd, L1));
	SHOW("readlinkat(closed, L1, buf, 256)  [did it land?]",
	     syscall(SYS_readlinkat, closed_fd, L1, buf, 256));
	SHOW("renameat(closed, L1, closed, L2)",
	     syscall(SYS_renameat, closed_fd, L1, closed_fd, L2));
	SHOW("linkat(closed, F, closed, L3, 0)",
	     syscall(SYS_linkat, closed_fd, F, closed_fd, L3, 0));
	SHOW("fchmodat(closed, F, 0600, 0)",
	     syscall(SYS_fchmodat, closed_fd, F, 0600, 0));
	SHOW("fchownat(closed, F, uid, gid, 0)",
	     syscall(SYS_fchownat, closed_fd, F, (unsigned)getuid(),
		    (unsigned)getgid(), 0));
	SHOW("mknodat(closed, FIFO, S_IFIFO|0644, 0)",
	     syscall(SYS_mknodat, closed_fd, FIFO, S_IFIFO | 0644, 0));
	SHOW("renameat2(closed, F, closed, F2, 0)",
	     syscall(SYS_renameat2, closed_fd, F, closed_fd, F2, 0));
	SHOW("fchmodat2(closed, F2, 0644, 0)",
	     syscall(SYS_fchmodat2, closed_fd, F2, 0644, 0));
	unlink(L2);
	unlink(L3);
	unlink(FIFO);
	rename(F2, F);

	printf("\n%s, a dirfd open on a regular file\n", ABS);
	SHOW("newfstatat(filefd, \"/tmp\", &st, 0)",
	     syscall(SYS_newfstatat, filefd, "/tmp", &st, 0));
	SHOW("openat(filefd, \"/etc/passwd\", O_RDONLY)",
	     syscall(SYS_openat, filefd, "/etc/passwd", O_RDONLY, 0));
	SHOW("mkdirat(filefd, D1, 0755)",
	     syscall(SYS_mkdirat, filefd, D1, 0755));
	SHOW("unlinkat(filefd, D1, AT_REMOVEDIR)",
	     syscall(SYS_unlinkat, filefd, D1, AT_REMOVEDIR));
	SHOW("statx(filefd, \"/tmp\", 0, BASIC_STATS, &stx)",
	     syscall(SYS_statx, filefd, "/tmp", 0, STATX_BASIC_STATS, &stx));
	SHOW("faccessat2(filefd, \"/tmp\", F_OK, 0)",
	     syscall(SYS_faccessat2, filefd, "/tmp", F_OK, 0));

	printf("\ncontrol: AT_FDCWD, which is not a descriptor\n");
	SHOW("newfstatat(AT_FDCWD, \"/tmp\", &st, 0)",
	     syscall(SYS_newfstatat, AT_FDCWD, "/tmp", &st, 0));
	SHOW("openat(AT_FDCWD, \"/etc/passwd\", O_RDONLY)",
	     syscall(SYS_openat, AT_FDCWD, "/etc/passwd", O_RDONLY, 0));

	printf("\n--------- relative name\n");
	printf("a dirfd nothing is open on\n");
	SHOW("newfstatat(closed, \"passwd\", &st, 0)",
	     syscall(SYS_newfstatat, closed_fd, "passwd", &st, 0));
	SHOW("statx(closed, \"passwd\", 0, BASIC_STATS, &stx)",
	     syscall(SYS_statx, closed_fd, "passwd", 0, STATX_BASIC_STATS, &stx));
	SHOW("openat(closed, \"passwd\", O_RDONLY)",
	     syscall(SYS_openat, closed_fd, "passwd", O_RDONLY, 0));
	SHOW("faccessat2(closed, \"passwd\", F_OK, 0)",
	     syscall(SYS_faccessat2, closed_fd, "passwd", F_OK, 0));
	SHOW("readlinkat(closed, \"passwd\", buf, 256)",
	     syscall(SYS_readlinkat, closed_fd, "passwd", buf, 256));
	SHOW("utimensat(closed, \"f\", NULL, 0)",
	     syscall(SYS_utimensat, closed_fd, "f", NULL, 0));
	SHOW("mkdirat(closed, \"d\", 0755)",
	     syscall(SYS_mkdirat, closed_fd, "d", 0755));
	SHOW("unlinkat(closed, \"f\", 0)",
	     syscall(SYS_unlinkat, closed_fd, "f", 0));
	SHOW("symlinkat(\"/etc/passwd\", closed, \"l\")",
	     syscall(SYS_symlinkat, "/etc/passwd", closed_fd, "l"));
	SHOW("renameat(closed, \"a\", dirfd, \"b\")",
	     syscall(SYS_renameat, closed_fd, "a", dirfd_, "b"));
	SHOW("linkat(closed, \"a\", dirfd, \"b\", 0)  [olddirfd]",
	     syscall(SYS_linkat, closed_fd, "a", dirfd_, "b", 0));
	SHOW("linkat(dirfd, \"nonexistent\", closed, \"b\", 0)  [newdirfd]",
	     syscall(SYS_linkat, dirfd_, "nonexistent", closed_fd, "b", 0));
	SHOW("fchmodat(closed, \"f\", 0600, 0)",
	     syscall(SYS_fchmodat, closed_fd, "f", 0600, 0));
	SHOW("fchownat(closed, \"f\", uid, gid, 0)",
	     syscall(SYS_fchownat, closed_fd, "f", (unsigned)getuid(),
		    (unsigned)getgid(), 0));
	SHOW("mknodat(closed, \"n\", S_IFIFO|0644, 0)",
	     syscall(SYS_mknodat, closed_fd, "n", S_IFIFO | 0644, 0));

	printf("\na dirfd open on a regular file  [\"passwd\" exists under /etc]\n");
	SHOW("newfstatat(filefd, \"passwd\", &st, 0)",
	     syscall(SYS_newfstatat, filefd, "passwd", &st, 0));
	SHOW("openat(filefd, \"passwd\", O_RDONLY)",
	     syscall(SYS_openat, filefd, "passwd", O_RDONLY, 0));
	SHOW("faccessat2(filefd, \"passwd\", F_OK, 0)",
	     syscall(SYS_faccessat2, filefd, "passwd", F_OK, 0));
	SHOW("mkdirat(filefd, \"d\", 0755)",
	     syscall(SYS_mkdirat, filefd, "d", 0755));
	SHOW("unlinkat(filefd, \"passwd\", 0)",
	     syscall(SYS_unlinkat, filefd, "passwd", 0));

	printf("\n--------- both questions bad: which one answers\n");
	SHOW("newfstatat(closed, (char*)1, &st, 0)  [bad name + bad dirfd]",
	     syscall(SYS_newfstatat, closed_fd, (char *)1, &st, 0));
	SHOW("openat(closed, (char*)1, O_RDONLY)",
	     syscall(SYS_openat, closed_fd, (char *)1, O_RDONLY, 0));
	SHOW("newfstatat(closed, NULL, &st, 0)",
	     syscall(SYS_newfstatat, closed_fd, NULL, &st, 0));
	SHOW("readlinkat(closed, (char*)1, buf, 256)",
	     syscall(SYS_readlinkat, closed_fd, (char *)1, buf, 256));
	SHOW("mkdirat(closed, (char*)1, 0755)",
	     syscall(SYS_mkdirat, closed_fd, (char *)1, 0755));
	SHOW("newfstatat(dirfd, (char*)1, &st, 0)  [bad name, good dirfd]",
	     syscall(SYS_newfstatat, dirfd_, (char *)1, &st, 0));
	SHOW("openat(dirfd, (char*)1, O_RDONLY)",
	     syscall(SYS_openat, dirfd_, (char *)1, O_RDONLY, 0));
	SHOW("newfstatat(closed, (char*)1, &st, 0x4000)",
	     syscall(SYS_newfstatat, closed_fd, (char *)1, &st, 0x4000));
	SHOW("openat(closed, (char*)1, 0x80000000)",
	     syscall(SYS_openat, closed_fd, (char *)1, 0x80000000, 0));
	SHOW("newfstatat(closed, \"/tmp\", &st, 0x4000)  [unknown flag, good name]",
	     syscall(SYS_newfstatat, closed_fd, "/tmp", &st, 0x4000));
	SHOW("openat(closed, \"/tmp\", 0x80000000)  [unknown flag, good name]",
	     syscall(SYS_openat, closed_fd, "/tmp", 0x80000000, 0));
	SHOW("faccessat2(closed, (char*)1, F_OK, 0)",
	     syscall(SYS_faccessat2, closed_fd, (char *)1, F_OK, 0));
	SHOW("faccessat2(closed, (char*)1, F_OK, 0x8)  [bad flag + bad name]",
	     syscall(SYS_faccessat2, closed_fd, (char *)1, F_OK, 0x8));

	printf("\n--------- two names: which of them is asked first\n");
	SHOW("statx(dirfd, <fixture>, 0, BASIC, &stx)  [it is there]",
	     syscall(SYS_statx, dirfd_, G, 0, STATX_BASIC_STATS, &stx));
	SHOW("linkat(dirfd, <fixture>, closed, \"b\", 0)  [new dirfd bad]",
	     syscall(SYS_linkat, dirfd_, G, closed_fd, "b", 0));
	SHOW("linkat(dirfd, <missing>, closed, \"b\", 0)  [old walk first?]",
	     syscall(SYS_linkat, dirfd_, "probe_at_dirfd.d/gone", closed_fd, "b",
		     0));
	SHOW("linkat(dirfd, <missing>, closed, (char*)1, 0)  [old walk vs new name]",
	     syscall(SYS_linkat, dirfd_, "probe_at_dirfd.d/gone", closed_fd,
		    (char *)1, 0));
	SHOW("renameat(dirfd, <fixture>, closed, \"b\")  [new dirfd bad]",
	     syscall(SYS_renameat, dirfd_, G, closed_fd, "b"));
	SHOW("renameat(dirfd, <missing>, closed, \"b\")  [old walk first?]",
	     syscall(SYS_renameat, dirfd_, "probe_at_dirfd.d/gone", closed_fd,
		    "b"));
	SHOW("renameat(dirfd, <missing>, closed, (char*)1)  [old walk vs new name]",
	     syscall(SYS_renameat, dirfd_, "probe_at_dirfd.d/gone", closed_fd,
		    (char *)1));
	SHOW("renameat2(dirfd, <missing>, closed, (char*)1, 0)",
	     syscall(SYS_renameat2, dirfd_, "probe_at_dirfd.d/gone", closed_fd,
		    (char *)1, 0));
	SHOW("renameat(dirfd, <fixture2>, closed, <absolute>)  [new name absolute]",
	     syscall(SYS_renameat, dirfd_, F, closed_fd, L2));
	SHOW("renameat(dirfd, <fixture2>) back, through the same door",
	     syscall(SYS_renameat, AT_FDCWD, L2, AT_FDCWD, F));

	printf("\n--------- an empty name, with a dirfd nothing is open on\n");
	SHOW("newfstatat(closed, \"\", &st, 0)",
	     syscall(SYS_newfstatat, closed_fd, "", &st, 0));
	SHOW("statx(closed, \"\", 0, BASIC_STATS, &stx)",
	     syscall(SYS_statx, closed_fd, "", 0, STATX_BASIC_STATS, &stx));
	SHOW("statx(closed, \"\", AT_EMPTY_PATH, BASIC_STATS, &stx)",
	     syscall(SYS_statx, closed_fd, "", AT_EMPTY_PATH, STATX_BASIC_STATS,
		    &stx));
	SHOW("openat(closed, \"\", O_RDONLY)",
	     syscall(SYS_openat, closed_fd, "", O_RDONLY, 0));
	SHOW("mkdirat(closed, \"\", 0755)",
	     syscall(SYS_mkdirat, closed_fd, "", 0755));
	SHOW("unlinkat(closed, \"\", 0)", syscall(SYS_unlinkat, closed_fd, "", 0));
	SHOW("symlinkat(\"/etc/passwd\", closed, \"\")",
	     syscall(SYS_symlinkat, "/etc/passwd", closed_fd, ""));
	SHOW("readlinkat(closed, \"\", buf, 256)",
	     syscall(SYS_readlinkat, closed_fd, "", buf, 256));
	SHOW("utimensat(closed, \"\", NULL, 0)",
	     syscall(SYS_utimensat, closed_fd, "", NULL, 0));
	SHOW("faccessat2(closed, \"\", F_OK, 0)",
	     syscall(SYS_faccessat2, closed_fd, "", F_OK, 0));
	SHOW("fchmodat(closed, \"\", 0600, 0)",
	     syscall(SYS_fchmodat, closed_fd, "", 0600, 0));
	SHOW("newfstatat(dirfd, \"\", &st, AT_EMPTY_PATH)  [control]",
	     syscall(SYS_newfstatat, dirfd_, "", &st, AT_EMPTY_PATH));

	printf("\n--------- the dirfd's kind, good and relative\n");
	SHOW("newfstatat(dirfd, \"probe_at_dirfd.d\", &st, 0)",
	     syscall(SYS_newfstatat, dirfd_, "probe_at_dirfd.d", &st, 0));
	SHOW("openat(dirfd, \"probe_at_dirfd.d/f\", O_RDONLY)",
	     syscall(SYS_openat, dirfd_, "probe_at_dirfd.d/f", O_RDONLY, 0));

	printf("\n--------- round 3: the name read first, member by member\n");
	printf("an unreadable name pointer, with a dirfd nothing is open on\n");
	SHOW("statx(closed, (char*)1, 0, BASIC, &stx)",
	     syscall(SYS_statx, closed_fd, (char *)1, 0, STATX_BASIC_STATS, &stx));
	SHOW("utimensat(closed, (char*)1, NULL, 0)",
	     syscall(SYS_utimensat, closed_fd, (char *)1, NULL, 0));
	SHOW("unlinkat(closed, (char*)1, 0)",
	     syscall(SYS_unlinkat, closed_fd, (char *)1, 0));
	SHOW("symlinkat((char*)1, closed, \"l\")  [the target]",
	     syscall(SYS_symlinkat, (char *)1, closed_fd, "l"));
	SHOW("symlinkat(\"/etc/passwd\", closed, (char*)1)  [the new name]",
	     syscall(SYS_symlinkat, "/etc/passwd", closed_fd, (char *)1));
	SHOW("renameat(closed, (char*)1, dirfd, \"b\")  [old name]",
	     syscall(SYS_renameat, closed_fd, (char *)1, dirfd_, "b"));
	SHOW("renameat(dirfd, <existing>, closed, (char*)1)  [new name]",
	     syscall(SYS_renameat, dirfd_, "probe_at_dirfd.d/f", closed_fd,
		    (char *)1));
	SHOW("renameat2(closed, (char*)1, dirfd, \"b\", 0)",
	     syscall(SYS_renameat2, closed_fd, (char *)1, dirfd_, "b", 0));
	SHOW("linkat(closed, (char*)1, dirfd, \"b\", 0)  [old name]",
	     syscall(SYS_linkat, closed_fd, (char *)1, dirfd_, "b", 0));
	SHOW("linkat(dirfd, <fixture>, closed, (char*)1, 0)  [new name]",
	     syscall(SYS_linkat, dirfd_, G, closed_fd,
		    (char *)1, 0));
	SHOW("linkat(dirfd, \"nonexistent\", closed, (char*)1, 0)  [both wrong]",
	     syscall(SYS_linkat, dirfd_, "nonexistent", closed_fd, (char *)1, 0));
	SHOW("fchmodat(closed, (char*)1, 0600, 0)",
	     syscall(SYS_fchmodat, closed_fd, (char *)1, 0600, 0));
	SHOW("fchmodat2(closed, (char*)1, 0600, 0)",
	     syscall(SYS_fchmodat2, closed_fd, (char *)1, 0600, 0));
	SHOW("fchownat(closed, (char*)1, uid, gid, 0)",
	     syscall(SYS_fchownat, closed_fd, (char *)1, (unsigned)getuid(),
		    (unsigned)getgid(), 0));
	SHOW("mknodat(closed, (char*)1, S_IFIFO|0644, 0)",
	     syscall(SYS_mknodat, closed_fd, (char *)1, S_IFIFO | 0644, 0));

	printf("\nlinkat's new name, with the new dirfd *good* [controls]\n");
	SHOW("linkat(dirfd, <existing>, dirfd, (char*)1, 0)",
	     syscall(SYS_linkat, dirfd_, "probe_at_dirfd.d/f", dirfd_, (char *)1,
		     0));
	SHOW("linkat(dirfd, <existing>, dirfd, \"\", 0)  [empty]",
	     syscall(SYS_linkat, dirfd_, "probe_at_dirfd.d/f", dirfd_, "", 0));
	SHOW("linkat(dirfd, <existing>, dirfd, <new>, 0)  [the one that works]",
	     syscall(SYS_linkat, dirfd_, "probe_at_dirfd.d/f", dirfd_, L3, 0));
	SHOW("linkat(dirfd, <existing>, dirfd, <new>, 0)  [again: EEXIST]",
	     syscall(SYS_linkat, dirfd_, "probe_at_dirfd.d/f", dirfd_, L3, 0));
	SHOW("linkat(closed, <existing>, dirfd, <new2>, 0)  [old dirfd bad]",
	     syscall(SYS_linkat, closed_fd, "probe_at_dirfd.d/f", dirfd_, L2, 0));
	SHOW("linkat(dirfd, <missing>, dirfd, <new2>, 0)  [old name missing]",
	     syscall(SYS_linkat, dirfd_, "probe_at_dirfd.d/gone", dirfd_, L2, 0));
	unlink(L2);
	unlink(L3);

	printf("\n--------- round 4: the three doors the rounds above did not walk\n");
	SHOW("faccessat(closed, \"/tmp\", F_OK)  [the 3-argument legacy call]",
	     syscall(SYS_faccessat, closed_fd, "/tmp", F_OK));
	SHOW("faccessat(closed, \"passwd\", F_OK)",
	     syscall(SYS_faccessat, closed_fd, "passwd", F_OK));
	SHOW("faccessat(closed, \"\", F_OK)",
	     syscall(SYS_faccessat, closed_fd, "", F_OK));
	SHOW("faccessat(closed, (char*)1, F_OK)",
	     syscall(SYS_faccessat, closed_fd, (char *)1, F_OK));
	SHOW("futimesat(closed, F, NULL)",
	     syscall(SYS_futimesat, closed_fd, F, NULL));
	SHOW("futimesat(closed, \"f\", NULL)",
	     syscall(SYS_futimesat, closed_fd, "f", NULL));
	SHOW("futimesat(closed, \"\", NULL)",
	     syscall(SYS_futimesat, closed_fd, "", NULL));
	SHOW("futimesat(closed, (char*)1, NULL)",
	     syscall(SYS_futimesat, closed_fd, (char *)1, NULL));
	{
		struct open_how how = { O_RDONLY, 0, 0 };

		SHOW("openat2(closed, \"/etc/passwd\", {RDONLY}, 24)",
		     syscall(SYS_openat2, closed_fd, "/etc/passwd", &how,
			     sizeof how));
		SHOW("openat2(closed, \"passwd\", {RDONLY}, 24)",
		     syscall(SYS_openat2, closed_fd, "passwd", &how,
			     sizeof how));
		SHOW("openat2(closed, \"\", {RDONLY}, 24)",
		     syscall(SYS_openat2, closed_fd, "", &how, sizeof how));
		SHOW("openat2(closed, (char*)1, {RDONLY}, 24)",
		     syscall(SYS_openat2, closed_fd, (char *)1, &how,
			     sizeof how));
	}

	printf("\nan empty name, for the members round 2 did not cover\n");
	SHOW("renameat(closed, \"\", dirfd, \"b\")",
	     syscall(SYS_renameat, closed_fd, "", dirfd_, "b"));
	SHOW("renameat(dirfd, \"x\", closed, \"\")  [old dirfd good]",
	     syscall(SYS_renameat, dirfd_, "x", closed_fd, ""));
	SHOW("linkat(closed, \"\", dirfd, \"b\", 0)",
	     syscall(SYS_linkat, closed_fd, "", dirfd_, "b", 0));
	SHOW("fchownat(closed, \"\", uid, gid, 0)",
	     syscall(SYS_fchownat, closed_fd, "", (unsigned)getuid(),
		    (unsigned)getgid(), 0));
	SHOW("mknodat(closed, \"\", S_IFIFO|0644, 0)",
	     syscall(SYS_mknodat, closed_fd, "", S_IFIFO | 0644, 0));
	SHOW("fchmodat2(closed, \"\", 0600, 0)",
	     syscall(SYS_fchmodat2, closed_fd, "", 0600, 0));

	printf("\n--------- round 5: the empty name, in the other descriptor shapes\n");
	printf("a dirfd open on a regular file  [the kind must not answer first]\n");
	SHOW("newfstatat(filefd, \"\", &st, 0)",
	     syscall(SYS_newfstatat, filefd, "", &st, 0));
	SHOW("statx(filefd, \"\", 0, BASIC, &stx)",
	     syscall(SYS_statx, filefd, "", 0, STATX_BASIC_STATS, &stx));
	SHOW("openat(filefd, \"\", O_RDONLY)",
	     syscall(SYS_openat, filefd, "", O_RDONLY, 0));
	SHOW("openat(filefd, \"\", O_CREAT|O_RDWR, 0644)",
	     syscall(SYS_openat, filefd, "", O_CREAT | O_RDWR, 0644));
	SHOW("mkdirat(filefd, \"\", 0755)",
	     syscall(SYS_mkdirat, filefd, "", 0755));
	SHOW("unlinkat(filefd, \"\", 0)",
	     syscall(SYS_unlinkat, filefd, "", 0));
	SHOW("fchmodat(filefd, \"\", 0600, 0)",
	     syscall(SYS_fchmodat, filefd, "", 0600, 0));
	SHOW("mknodat(filefd, \"\", S_IFIFO|0644, 0)",
	     syscall(SYS_mknodat, filefd, "", S_IFIFO | 0644, 0));
	SHOW("faccessat2(filefd, \"\", F_OK, 0)",
	     syscall(SYS_faccessat2, filefd, "", F_OK, 0));
	SHOW("symlinkat(\"/etc/passwd\", filefd, \"\")",
	     syscall(SYS_symlinkat, "/etc/passwd", filefd, ""));
	SHOW("readlinkat(filefd, \"\", buf, 256)",
	     syscall(SYS_readlinkat, filefd, "", buf, 256));
	SHOW("renameat(filefd, \"\", dirfd, \"b\")",
	     syscall(SYS_renameat, filefd, "", dirfd_, "b"));
	SHOW("linkat(filefd, \"\", dirfd, \"b\", 0)",
	     syscall(SYS_linkat, filefd, "", dirfd_, "b", 0));
	SHOW("futimesat(filefd, \"\", NULL)",
	     syscall(SYS_futimesat, filefd, "", NULL));

	printf("\nAT_EMPTY_PATH is the exception: the descriptor is the target\n");
	SHOW("newfstatat(closed, \"\", &st, AT_EMPTY_PATH)",
	     syscall(SYS_newfstatat, closed_fd, "", &st, AT_EMPTY_PATH));
	SHOW("newfstatat(dirfd, \"\", &st, AT_EMPTY_PATH)",
	     syscall(SYS_newfstatat, dirfd_, "", &st, AT_EMPTY_PATH));
	SHOW("fchownat(closed, \"\", uid, gid, AT_EMPTY_PATH)",
	     syscall(SYS_fchownat, closed_fd, "", (unsigned)getuid(),
		    (unsigned)getgid(), AT_EMPTY_PATH));
	SHOW("fchownat(dirfd, \"\", uid, gid, AT_EMPTY_PATH)",
	     syscall(SYS_fchownat, dirfd_, "", (unsigned)getuid(),
		    (unsigned)getgid(), AT_EMPTY_PATH));
	SHOW("fchmodat2(closed, \"\", 0600, AT_EMPTY_PATH)",
	     syscall(SYS_fchmodat2, closed_fd, "", 0600, AT_EMPTY_PATH));
	SHOW("fchmodat2(dirfd, \"\", 0644, AT_EMPTY_PATH)",
	     syscall(SYS_fchmodat2, dirfd_, "", 0644, AT_EMPTY_PATH));
	SHOW("faccessat2(closed, \"\", F_OK, AT_EMPTY_PATH)",
	     syscall(SYS_faccessat2, closed_fd, "", F_OK, AT_EMPTY_PATH));
	SHOW("faccessat2(dirfd, \"\", F_OK, AT_EMPTY_PATH)",
	     syscall(SYS_faccessat2, dirfd_, "", F_OK, AT_EMPTY_PATH));
	SHOW("utimensat(closed, \"\", NULL, AT_EMPTY_PATH)",
	     syscall(SYS_utimensat, closed_fd, "", NULL, AT_EMPTY_PATH));
	SHOW("utimensat(dirfd, \"\", NULL, AT_EMPTY_PATH)",
	     syscall(SYS_utimensat, dirfd_, "", NULL, AT_EMPTY_PATH));

	printf("\nan empty *new* name, with both dirfds good\n");
	SHOW("linkat(dirfd, <fixture>, dirfd, \"\", 0)",
	     syscall(SYS_linkat, dirfd_, G, dirfd_, "", 0));
	SHOW("renameat(dirfd, <fixture>, dirfd, \"\")",
	     syscall(SYS_renameat, dirfd_, G, dirfd_, ""));
	SHOW("symlinkat(\"/etc/passwd\", dirfd, \"\")",
	     syscall(SYS_symlinkat, "/etc/passwd", dirfd_, ""));
	SHOW("renameat2(dirfd, <fixture>, dirfd, \"\", 0)",
	     syscall(SYS_renameat2, dirfd_, G, dirfd_, "", 0));

	printf("\n--------- round 6: the empty name through a *directory* dirfd\n");
	printf("the answer that must not change: ENOENT, from the name\n");
	SHOW("newfstatat(dirfd, \"\", &st, 0)", syscall(SYS_newfstatat, dirfd_, "", &st, 0));
	SHOW("statx(dirfd, \"\", 0, BASIC, &stx)",
	     syscall(SYS_statx, dirfd_, "", 0, STATX_BASIC_STATS, &stx));
	SHOW("openat(dirfd, \"\", O_RDONLY)", syscall(SYS_openat, dirfd_, "", O_RDONLY, 0));
	SHOW("openat(dirfd, \"\", O_CREAT|O_RDWR, 0644)",
	     syscall(SYS_openat, dirfd_, "", O_CREAT | O_RDWR, 0644));
	SHOW("faccessat(dirfd, \"\", F_OK)", syscall(SYS_faccessat, dirfd_, "", F_OK));
	SHOW("faccessat2(dirfd, \"\", F_OK, 0)",
	     syscall(SYS_faccessat2, dirfd_, "", F_OK, 0));
	SHOW("readlinkat(dirfd, \"\", buf, 256)", syscall(SYS_readlinkat, dirfd_, "", buf, 256));
	SHOW("utimensat(dirfd, \"\", NULL, 0)", syscall(SYS_utimensat, dirfd_, "", NULL, 0));
	SHOW("futimesat(dirfd, \"\", NULL)", syscall(SYS_futimesat, dirfd_, "", NULL));
	SHOW("mkdirat(dirfd, \"\", 0755)", syscall(SYS_mkdirat, dirfd_, "", 0755));
	SHOW("unlinkat(dirfd, \"\", 0)", syscall(SYS_unlinkat, dirfd_, "", 0));
	SHOW("symlinkat(\"/etc/passwd\", dirfd, \"\")",
	     syscall(SYS_symlinkat, "/etc/passwd", dirfd_, ""));
	SHOW("renameat(dirfd, \"\", dirfd, \"b\")", syscall(SYS_renameat, dirfd_, "", dirfd_, "b"));
	SHOW("renameat2(dirfd, \"\", dirfd, \"b\", 0)",
	     syscall(SYS_renameat2, dirfd_, "", dirfd_, "b", 0));
	SHOW("linkat(dirfd, \"\", dirfd, \"b\", 0)",
	     syscall(SYS_linkat, dirfd_, "", dirfd_, "b", 0));
	SHOW("fchmodat(dirfd, \"\", 0600, 0)", syscall(SYS_fchmodat, dirfd_, "", 0600, 0));
	SHOW("fchmodat2(dirfd, \"\", 0600, 0)", syscall(SYS_fchmodat2, dirfd_, "", 0600, 0));
	SHOW("fchownat(dirfd, \"\", uid, gid, 0)",
	     syscall(SYS_fchownat, dirfd_, "", (unsigned)getuid(), (unsigned)getgid(), 0));
	SHOW("mknodat(dirfd, \"\", S_IFIFO|0644, 0)",
	     syscall(SYS_mknodat, dirfd_, "", S_IFIFO | 0644, 0));
	{
		struct open_how how = { O_RDONLY, 0, 0 };

		SHOW("openat2(dirfd, \"\", {RDONLY}, 24)",
		     syscall(SYS_openat2, dirfd_, "", &how, sizeof how));
	}

	printf("\n--------- round 7: AT_EMPTY_PATH over a descriptor the caller owns\n");
	printf("the flag names the descriptor, and is inert beside a real name\n");
	SHOW("newfstatat(fd_of_own_file, \"\", &st, AT_EMPTY_PATH)",
	     syscall(SYS_newfstatat, self_fd, "", &st, AT_EMPTY_PATH));
	SHOW("statx(fd_of_own_file, \"\", AT_EMPTY_PATH, BASIC, &stx)",
	     syscall(SYS_statx, self_fd, "", AT_EMPTY_PATH, STATX_BASIC_STATS, &stx));
	SHOW("fchownat(fd_of_own_file, \"\", uid, gid, AT_EMPTY_PATH)",
	     syscall(SYS_fchownat, self_fd, "", (unsigned)getuid(),
		    (unsigned)getgid(), AT_EMPTY_PATH));
	SHOW("fchmodat2(fd_of_own_file, \"\", 0644, AT_EMPTY_PATH)",
	     syscall(SYS_fchmodat2, self_fd, "", 0644, AT_EMPTY_PATH));
	SHOW("utimensat(fd_of_own_file, \"\", NULL, AT_EMPTY_PATH)",
	     syscall(SYS_utimensat, self_fd, "", NULL, AT_EMPTY_PATH));
	SHOW("faccessat2(fd_of_own_file, \"\", F_OK, AT_EMPTY_PATH)",
	     syscall(SYS_faccessat2, self_fd, "", F_OK, AT_EMPTY_PATH));
	SHOW("faccessat2(fd_of_own_file, \"\", R_OK, AT_EMPTY_PATH)",
	     syscall(SYS_faccessat2, self_fd, "", R_OK, AT_EMPTY_PATH));
	SHOW("faccessat2(fd_of_own_file, \"\", F_OK, AT_EACCESS|AT_EMPTY_PATH)",
	     syscall(SYS_faccessat2, self_fd, "", F_OK,
		    AT_EACCESS | AT_EMPTY_PATH));

	printf("the same flag beside a name that is there  [inert]\n");
	SHOW("newfstatat(closed, <F>, &st, AT_EMPTY_PATH)",
	     syscall(SYS_newfstatat, closed_fd, F, &st, AT_EMPTY_PATH));
	SHOW("faccessat2(closed, <F>, F_OK, AT_EMPTY_PATH)",
	     syscall(SYS_faccessat2, closed_fd, F, F_OK, AT_EMPTY_PATH));
	SHOW("utimensat(closed, <F>, NULL, AT_EMPTY_PATH)",
	     syscall(SYS_utimensat, closed_fd, F, NULL, AT_EMPTY_PATH));
	SHOW("newfstatat(closed, <F>, &st, AT_EMPTY_PATH|AT_SYMLINK_NOFOLLOW)",
	     syscall(SYS_newfstatat, closed_fd, F, &st,
		    AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW));

	printf("the descriptor spelling, with a descriptor nothing is open on\n");
	SHOW("utimensat(closed, \"\", NULL, AT_EMPTY_PATH)",
	     syscall(SYS_utimensat, closed_fd, "", NULL, AT_EMPTY_PATH));

	unlink(F);
	unlink(F2);
	unlink(L1);
	unlink(L2);
	unlink(L3);
	unlink(FIFO);
	rmdir(D1);
	rmdir(SCRATCH);
	return 0;
}
