/* What Linux's POSIX message queues actually do, call by call.
 *
 * The family is the prerequisite the IPC namespace names, and this kernel has
 * none of it: mq_open and its five siblings fall through to ENOSYS. The rules
 * below are the ones a caller can see - validation order, the queue's own
 * accounting, the priority rule, the timeout's clock, the notification state
 * machine, and what unlink does to a descriptor that already holds the object.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t got;

static void on_msg(int sig, siginfo_t *si, void *ctx)
{
	(void)ctx;
	got = sig;
	printf("  signal %d si_code=%d si_value=%d\n", sig, si->si_code,
	       si->si_value.sival_int);
}

static void say(const char *what, int rc)
{
	int e = errno;
	printf("  %-52s -> rc %d", what, rc);
	if (rc < 0)
		printf(" errno %s (%d)", strerror(e), e);
	printf("\n");
	errno = 0;
}

static void limits(void)
{
	const char *paths[] = { "/proc/sys/fs/mqueue/msg_max",
				"/proc/sys/fs/mqueue/msgsize_max",
				"/proc/sys/fs/mqueue/queues_max" };
	for (unsigned i = 0; i < sizeof paths / sizeof paths[0]; i++) {
		char buf[64] = {0};
		FILE *f = fopen(paths[i], "r");
		if (!f) {
			printf("%s unreadable\n", paths[i]);
			continue;
		}
		if (!fgets(buf, sizeof buf, f))
			buf[0] = 0;
		fclose(f);
		printf("%s = %s", paths[i], buf);
	}
}

int main(void)
{
	setvbuf(stdout, NULL, _IONBF, 0);
	struct mq_attr a;
	mqd_t q, q2;
	char msg[16];

	limits();

	printf("\n== open and name validation ==\n");
	errno = 0;
	say("mq_open(\"noslash\")", (q = mq_open("noslash", O_CREAT | O_RDWR, 0600,
						 NULL)) == (mqd_t)-1 ? -1 : 0);
	if (q != (mqd_t)-1)
		mq_unlink("noslash");
	errno = 0;
	say("mq_open(\"/a/b\")", (q = mq_open("/a/b", O_CREAT | O_RDWR, 0600,
					      NULL)) == (mqd_t)-1 ? -1 : 0);
	if (q != (mqd_t)-1)
		mq_unlink("/a/b");
	// A name of 256 bytes (NAME_MAX is 255 for a queue name).
	char longname[300];
	longname[0] = '/';
	memset(longname + 1, 'x', 299);
	longname[299] = 0;
	errno = 0;
	say("mq_open(300-byte name)", (q = mq_open(longname, O_CREAT | O_RDWR,
						  0600, NULL)) == (mqd_t)-1 ? -1 : 0);
	if (q != (mqd_t)-1)
		mq_unlink(longname);

	printf("\n== a fresh queue's attributes ==\n");
	mq_unlink("/probe");
	q = mq_open("/probe", O_CREAT | O_RDWR, 0600, NULL);
	say("mq_open(/probe, O_CREAT|O_RDWR, 0600, NULL)",
	    q == (mqd_t)-1 ? -1 : 0);
	memset(&a, 0, sizeof a);
	say("mq_getattr", mq_getattr(q, &a));
	printf("     flags=0x%lx maxmsg=%ld msgsize=%ld curmsgs=%ld\n",
	       (unsigned long)a.mq_flags, a.mq_maxmsg, a.mq_msgsize,
	       a.mq_curmsgs);

	struct mq_attr want = {
		.mq_maxmsg = 8,
		.mq_msgsize = 16,
	};
	errno = 0;
	say("mq_open(/probe, O_CREAT|O_EXCL, ...) on an existing name",
	    mq_open("/probe", O_CREAT | O_EXCL | O_RDWR, 0600, &want) ==
			    (mqd_t)-1
			? -1
			: 0);
	mq_unlink("/probe");
	q = mq_open("/probe", O_CREAT | O_RDWR, 0600, &want);
	say("mq_open with maxmsg=8 msgsize=16", q == (mqd_t)-1 ? -1 : 0);
	if (q != (mqd_t)-1) {
		mq_getattr(q, &a);
		printf("     flags=0x%lx maxmsg=%ld msgsize=%ld curmsgs=%ld\n",
		       (unsigned long)a.mq_flags, a.mq_maxmsg, a.mq_msgsize,
		       a.mq_curmsgs);
	}

	struct mq_attr zero = { .mq_maxmsg = 0, .mq_msgsize = 0 };
	errno = 0;
	say("mq_open with maxmsg=0 msgsize=0",
	    mq_open("/probe0", O_CREAT | O_RDWR, 0600, &zero) == (mqd_t)-1
		    ? -1
		    : 0);
	mq_unlink("/probe0");
	struct mq_attr big = { .mq_maxmsg = 11, .mq_msgsize = 8192 };
	errno = 0;
	say("mq_open with maxmsg=11 (over msg_max 10)",
	    mq_open("/probeb", O_CREAT | O_RDWR, 0600, &big) == (mqd_t)-1 ? -1
									 : 0);
	mq_unlink("/probeb");

	printf("\n== send and receive: priority, FIFO, full and empty ==\n");
	say("mq_send(\"low\", prio 1)", mq_send(q, "low", 3, 1));
	say("mq_send(\"high\", prio 9)", mq_send(q, "high", 4, 9));
	say("mq_send(\"mid-a\", prio 5)", mq_send(q, "mid-a", 5, 5));
	say("mq_send(\"mid-b\", prio 5)", mq_send(q, "mid-b", 5, 5));
	memset(&a, 0, sizeof a);
	say("mq_getattr (curmsgs after four sends)", mq_getattr(q, &a));
	printf("     curmsgs=%ld\n", a.mq_curmsgs);
	struct mq_attr nb = { .mq_flags = O_NONBLOCK };
	mq_setattr(q, &nb, NULL);
	for (int i = 0; i < 4; i++)
		mq_send(q, "fill", 4, 0);
	memset(&a, 0, sizeof a);
	mq_getattr(q, &a);
	printf("     curmsgs now %ld of %ld\n", a.mq_curmsgs, a.mq_maxmsg);
	say("mq_send on a full queue (non-blocking)", mq_send(q, "x", 1, 1));

	struct timespec now;
	clock_gettime(CLOCK_REALTIME, &now);
	struct timespec abs = now;
	abs.tv_sec += 0;	/* already due: a non-blocking send. */
	(void)abs;

	for (int i = 0; i < 8; i++) {
		unsigned prio = 0;
		ssize_t n = mq_receive(q, msg, sizeof msg, &prio);
		msg[n > 0 ? n : 0] = 0;
		printf("     receive %d: n=%zd prio=%u \"%s\"\n", i, n, prio,
		       msg);
	}
	errno = 0;
	say("mq_receive on an empty queue (non-blocking)",
	    mq_receive(q, msg, sizeof msg, NULL));

	printf("\n== timed receive: absolute time, ETIMEDOUT ==\n");
	struct timespec abs2;
	clock_gettime(CLOCK_REALTIME, &abs2);
	abs2.tv_nsec += 20000000; /* 20 ms */
	if (abs2.tv_nsec >= 1000000000) {
		abs2.tv_sec++;
		abs2.tv_nsec -= 1000000000;
	}
	struct mq_attr block = { .mq_flags = 0 };
	mq_setattr(q, &block, NULL);
	errno = 0;
	say("mq_timedreceive(20 ms absolute) on an empty queue",
	    mq_timedreceive(q, msg, sizeof msg, NULL, &abs2));

	printf("\n== mq_setattr / mq_getattr ==\n");
	struct mq_attr set = { .mq_flags = O_NONBLOCK };
	struct mq_attr old;
	memset(&old, 0, sizeof old);
	say("mq_setattr(O_NONBLOCK)", mq_setattr(q, &set, &old));
	printf("     old flags=0x%lx\n", (unsigned long)old.mq_flags);
	mq_getattr(q, &a);
	printf("     now flags=0x%lx\n", (unsigned long)a.mq_flags);
	struct mq_attr set2 = { .mq_flags = 0 };
	say("mq_setattr(0)", mq_setattr(q, &set2, NULL));

	printf("\n== notification ==\n");
	struct sigaction sa;
	memset(&sa, 0, sizeof sa);
	sa.sa_sigaction = on_msg;
	sa.sa_flags = SA_SIGINFO;
	sigemptyset(&sa.sa_mask);
	sigaction(SIGUSR1, &sa, NULL);
	struct sigevent ev;
	memset(&ev, 0, sizeof ev);
	ev.sigev_notify = SIGEV_SIGNAL;
	ev.sigev_signo = SIGUSR1;
	ev.sigev_value.sival_int = 42;
	say("mq_notify(SIGEV_SIGNAL SIGUSR1/42)", mq_notify(q, &ev));
	say("mq_notify a second time (one registration per queue)",
	    mq_notify(q, &ev));
	say("mq_send into the empty queue with a registration",
	    mq_send(q, "notify", 6, 0));
	usleep(50000);
	printf("     got=%d\n", (int)got);
	errno = 0;
	say("mq_send again with no registration", mq_send(q, "x", 1, 0));
	usleep(20000);
	struct sigevent none;
	memset(&none, 0, sizeof none);
	none.sigev_notify = SIGEV_NONE;
	say("mq_notify(SIGEV_NONE) with nothing registered",
	    mq_notify(q, &none));
	say("mq_notify(SIGEV_NONE) after a registration",
	    (mq_notify(q, &ev), mq_notify(q, &none)));
	struct sigevent thr;
	memset(&thr, 0, sizeof thr);
	thr.sigev_notify = SIGEV_THREAD;
	errno = 0;
	say("mq_notify(SIGEV_THREAD) reaching the kernel",
	    mq_notify(q, &thr));

	printf("\n== sizes and priorities on the wire ==\n");
	errno = 0;
	say("mq_send 17 bytes into a 16-byte queue", mq_send(q, "0123456789abcdefg", 17, 0));
	errno = 0;
	say("mq_send with priority 32768", mq_send(q, "x", 1, 32768));
	errno = 0;
	say("mq_send with priority 32767", mq_send(q, "x", 1, 32767));
	errno = 0;
	say("mq_receive with a buffer smaller than msgsize",
	    mq_receive(q, msg, 8, NULL));

	printf("\n== close and unlink ==\n");
	q2 = mq_open("/probe", O_RDWR);
	say("a second mq_open of the same name", q2 == (mqd_t)-1 ? -1 : 0);
	say("mq_unlink(/probe)", mq_unlink("/probe"));
	errno = 0;
	say("mq_open(/probe, O_RDWR) after the unlink",
	    mq_open("/probe", O_RDWR) == (mqd_t)-1 ? -1 : 0);
	memset(&a, 0, sizeof a);
	say("the descriptor that outlived the name still answers mq_getattr",
	    mq_getattr(q, &a));
	printf("     curmsgs=%ld\n", a.mq_curmsgs);
	say("mq_close(q2)", mq_close(q2));
	say("mq_close(q)", mq_close(q));
	errno = 0;
	say("mq_unlink(/probe) once more", mq_unlink("/probe"));
	return 0;
}
