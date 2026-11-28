/* The second half of Linux's mqueue contract: what a queue descriptor *is* as a
 * file, what poll says about it, how notification is registered and cleared, and
 * where the rlimit lands. The first probe (`probe_mqueue.c`) measured names,
 * attributes, priority order, EAGAIN/ETIMEDOUT and unlink.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/wait.h>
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

static void say(const char *what, long rc)
{
	int e = errno;
	printf("  %-56s -> rc %ld", what, rc);
	if (rc < 0)
		printf(" errno %s (%d)", strerror(e), e);
	printf("\n");
	errno = 0;
}

int main(void)
{
	setvbuf(stdout, NULL, _IONBF, 0);
	struct mq_attr want = { .mq_maxmsg = 2, .mq_msgsize = 16 };
	char buf[32];
	struct mq_attr a;

	{
		char line[256] = {0};
		FILE *f = fopen("/proc/mounts", "r");
		printf("== mounts with 'mqueue' ==\n");
		while (f && fgets(line, sizeof line, f))
			if (strstr(line, "mqueue"))
				printf("  %s", line);
		if (f)
			fclose(f);
	}

	printf("\n== a descriptor's own file shape ==\n");
	mq_unlink("/p2");
	mq_unlink("/p2r");
	mq_unlink("/p2w");
	mqd_t rw = mq_open("/p2", O_CREAT | O_RDWR, 0600, &want);
	mqd_t ro = mq_open("/p2r", O_CREAT | O_RDONLY, 0600, &want);
	mqd_t wo = mq_open("/p2w", O_CREAT | O_WRONLY, 0600, &want);
	say("mq_open(q, O_RDWR)", rw == (mqd_t)-1 ? -1 : 0);
	say("mq_open(q, O_RDONLY)", ro == (mqd_t)-1 ? -1 : 0);
	say("mq_open(q, O_WRONLY)", wo == (mqd_t)-1 ? -1 : 0);
	say("x", 0);

	struct stat st;
	memset(&st, 0, sizeof st);
	say("fstat on an O_RDWR mqd", fstat((int)rw, &st));
	printf("     mode=0%o ino=%lu size=%ld blksize=%ld dev=%lu\n",
	       st.st_mode, (unsigned long)st.st_ino, (long)st.st_size,
	       (long)st.st_blksize, (unsigned long)st.st_dev);

	errno = 0;
	say("read() on an mqd", read((int)rw, buf, sizeof buf));
	errno = 0;
	say("write() on an mqd", write((int)rw, "x", 1));
	errno = 0;
	say("lseek() on an mqd", lseek((int)rw, 0, SEEK_SET));

	errno = 0;
	say("mq_send on an O_RDONLY mqd", mq_send(ro, "x", 1, 0));
	errno = 0;
	say("mq_receive on an O_WRONLY mqd", mq_receive(wo, buf, sizeof buf, NULL));
	errno = 0;
	say("mq_send on an O_WRONLY mqd", mq_send(wo, "x", 1, 0));
	struct mq_attr nb = { .mq_flags = O_NONBLOCK };
	mq_setattr(ro, &nb, NULL);
	errno = 0;
	say("mq_receive on an empty O_RDONLY mqd (non-blocking)",
	    mq_receive(ro, buf, sizeof buf, NULL));

	printf("\n== poll and epoll ==\n");
	struct pollfd p = { .fd = (int)rw, .events = POLLIN | POLLOUT };
	say("poll(empty, POLLIN|POLLOUT)", poll(&p, 1, 0));
	printf("     revents=0x%x\n", p.revents);
	say("mq_send 1 byte", mq_send(rw, "a", 1, 0));
	p.revents = 0;
	say("poll(after one send)", poll(&p, 1, 0));
	printf("     revents=0x%x\n", p.revents);
	say("mq_send second byte (queue now full)", mq_send(rw, "b", 1, 0));
	p.revents = 0;
	say("poll(full)", poll(&p, 1, 0));
	printf("     revents=0x%x\n", p.revents);
	int ep = epoll_create1(0);
	struct epoll_event ev = { .events = EPOLLIN, .data.u64 = 0xfeed };
	say("epoll_ctl(ADD mqd, EPOLLIN)", epoll_ctl(ep, EPOLL_CTL_ADD, (int)rw, &ev));
	struct epoll_event out[2];
	say("epoll_wait(0) with the queue full", epoll_wait(ep, out, 2, 0));
	printf("     events=0x%x data=0x%llx\n", out[0].events,
	       (unsigned long long)out[0].data.u64);

	printf("\n== timed send on a full queue ==\n");
	struct timespec abs;
	clock_gettime(CLOCK_REALTIME, &abs);
	abs.tv_nsec += 20000000;
	if (abs.tv_nsec >= 1000000000) {
		abs.tv_sec++;
		abs.tv_nsec -= 1000000000;
	}
	errno = 0;
	say("mq_timedsend(20 ms absolute) on a full queue",
	    mq_timedsend(rw, "c", 1, 0, &abs));

	printf("\n== notification, cleanly ==\n");
	struct sigaction sa;
	memset(&sa, 0, sizeof sa);
	sa.sa_sigaction = on_msg;
	sa.sa_flags = SA_SIGINFO;
	sigemptyset(&sa.sa_mask);
	sigaction(SIGUSR1, &sa, NULL);
	struct sigevent ev1, none, thr;
	memset(&ev1, 0, sizeof ev1);
	ev1.sigev_notify = SIGEV_SIGNAL;
	ev1.sigev_signo = SIGUSR1;
	ev1.sigev_value.sival_int = 7;
	memset(&none, 0, sizeof none);
	none.sigev_notify = SIGEV_NONE;
	memset(&thr, 0, sizeof thr);
	thr.sigev_notify = SIGEV_THREAD;

	mqd_t nq = mq_open("/p2n", O_CREAT | O_RDWR, 0600, &want);
	say("mq_notify(SIGEV_NONE) on a fresh queue", mq_notify(nq, &none));
	say("mq_notify(SIGEV_SIGNAL) on a fresh queue", mq_notify(nq, &ev1));
	say("mq_notify(SIGEV_NONE) while registered", mq_notify(nq, &none));
	say("mq_send after that SIGEV_NONE (unregistered?)", mq_send(nq, "z", 1, 0));
	usleep(30000);
	printf("     got=%d (unchanged means SIGEV_NONE deregistered)\n", (int)got);
	mq_receive(nq, buf, sizeof buf, NULL);
	say("mq_notify(SIGEV_SIGNAL) again", mq_notify(nq, &ev1));
	say("mq_notify(SIGEV_SIGNAL) twice on one queue", mq_notify(nq, &ev1));
	say("mq_send (delivers once, clears the registration)", mq_send(nq, "y", 1, 0));
	usleep(30000);
	printf("     got=%d\n", (int)got);
	mq_receive(nq, buf, sizeof buf, NULL);
	say("mq_send after delivery (no registration left)", mq_send(nq, "w", 1, 0));
	usleep(30000);
	printf("     got=%d (unchanged means the registration was cleared)\n", (int)got);
	say("mq_notify(SIGEV_THREAD) on an unregistered queue", mq_notify(nq, &thr));

	printf("\n== one registration per queue, across processes ==\n");
	mqd_t cq = mq_open("/p2c", O_CREAT | O_RDWR, 0600, &want);
	pid_t pid = fork();
	if (pid == 0) {
		struct sigevent cev = ev1;
		cev.sigev_value.sival_int = 1;
		int rc = mq_notify(cq, &cev);
		printf("  child: mq_notify -> rc %d errno %d\n", rc, errno);
		_exit(0);
	}
	int status = 0;
	waitpid(pid, &status, 0);
	say("parent registers after the child did (child exited)",
	    mq_notify(cq, &ev1));

	printf("\n== rlimit ==\n");
	struct rlimit old, zero = { 0, 0 };
	getrlimit(RLIMIT_MSGQUEUE, &old);
	printf("     RLIMIT_MSGQUEUE soft=%llu hard=%llu\n",
	       (unsigned long long)old.rlim_cur, (unsigned long long)old.rlim_max);
	setrlimit(RLIMIT_MSGQUEUE, &zero);
	mq_unlink("/p2l");
	mqd_t lq = mq_open("/p2l", O_CREAT | O_RDWR, 0600, &want);
	say("mq_open with RLIMIT_MSGQUEUE 0", lq == (mqd_t)-1 ? -1 : 0);
	errno = 0;
	say("mq_send with RLIMIT_MSGQUEUE 0", mq_send(lq, "x", 1, 0));
	setrlimit(RLIMIT_MSGQUEUE, &old);
	return 0;
}
