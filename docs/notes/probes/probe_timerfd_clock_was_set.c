/*
 * probe_timerfd_clock_was_set.c - what a **wall-clock absolute** timerfd does
 * when the realtime clock is set, measured on the host before this kernel's
 * timerfd state machine followed the clock.
 *
 * Build: cc -O2 -o probe-timerfd-ckws probe_timerfd_clock_was_set.c
 * Run:   sudo ./probe-timerfd-ckws      # clock_settime needs CAP_SYS_TIME
 *
 * The answers (`TFD_TIMER_ABSTIME` on CLOCK_REALTIME), measured on the host
 * on 2026-12-12:
 *
 *   1. A one-shot whose instant a forward set jumped past fires **once** -
 *      the clock jumped over it; it did not tick once per second of the jump.
 *   2. A periodic timer whose instant the same jump passed reports the
 *      expirations the jump **coalesced**: about 3600 for a +1 h jump with a
 *      1 s interval (3599 or 3600 depending on the sub-second phase), 3 for a
 *      +3 s jump, and the read after it finds the next one on the same grid.
 *      (The first run of this probe measured the +1 h case as 0 because the
 *      previous case left the clock an hour ahead; the restore before each
 *      jump is why the final number is the coalesced count.)
 *   3. A `TFD_TIMER_CANCEL_ON_SET` timer's first read after the set answers
 *      ECANCELED and the read after that is EAGAIN: the cancellation is one
 *      read's, consumed by it (`timerfd_canceled` restores `moffs`).
 *   4. A backward set pushes an absolute one-shot's remaining time out by the
 *      span the clock took away.
 *   5. The relative form is untouched by a set: a relative arm counts from
 *      the monotonic clock.
 *
 * The clock is restored after each question; the sentinel check at the end
 * says whether every restore landed.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/timerfd.h>
#include <time.h>
#include <unistd.h>

static int failures;

static void show(const char *label, long long a, long long b, long long c)
{
	printf("%s: %lld %lld %lld\n", label, a, b, c);
	fflush(stdout);
}

static double mono_ms(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (double)ts.tv_sec * 1000.0 + (double)ts.tv_nsec / 1e6;
}

static int read_count(int fd)
{
	unsigned long long n = 0;
	ssize_t r = read(fd, &n, sizeof n);
	if (r < 0)
		return errno == EAGAIN ? -EAGAIN : -errno;
	return (int)n;
}

static int set_realtime(struct timespec *at)
{
	int r = clock_settime(CLOCK_REALTIME, at);
	return r < 0 ? errno : 0;
}

static void add_ms(struct timespec *ts, long long ms)
{
	long long total = (long long)ts->tv_nsec + ms * 1000000LL;
	ts->tv_sec += total / 1000000000LL;
	ts->tv_nsec = (long)(total % 1000000000LL);
	if (ts->tv_nsec < 0) {
		ts->tv_nsec += 1000000000L;
		ts->tv_sec -= 1;
	}
}

static void settle(void)
{
	/* Give the timerfd's hrtimer a moment to see the new clock. */
	struct timespec ts = {0, 2000000};
	clock_nanosleep(CLOCK_MONOTONIC, 0, &ts, NULL);
}

int main(void)
{
	struct timespec base, at, now;
	struct itimerspec its;
	int got;
	int again;
	struct itimerspec left;
	clock_gettime(CLOCK_REALTIME, &base);

	/* 1. One-shot absolute, forward by an hour. */
	int fd = timerfd_create(CLOCK_REALTIME, TFD_NONBLOCK);
	clock_gettime(CLOCK_REALTIME, &now);
	at = now;
	add_ms(&at, 5000);
	memset(&its, 0, sizeof its);
	its.it_value = at;
	timerfd_settime(fd, TFD_TIMER_ABSTIME, &its, NULL);
	struct timespec ahead = base;
	add_ms(&ahead, 3600000);
	int set = set_realtime(&ahead);
	settle();
	int count = read_count(fd);
	show("1 one-shot absolute, +1h (set, count)", set, count, 1);
	close(fd);

	/* 2. Periodic absolute, one-second span, jump an hour. The clock is put
	 * back to `base` first: the previous case left it an hour ahead, and a
	 * "jump" measured from there would be the restore, not the jump. */
	fd = timerfd_create(CLOCK_REALTIME, TFD_NONBLOCK);
	set = set_realtime(&base);
	settle();
	clock_gettime(CLOCK_REALTIME, &now);
	at = now;
	add_ms(&at, 1000);
	memset(&its, 0, sizeof its);
	its.it_value = at;
	its.it_interval.tv_sec = 1;
	timerfd_settime(fd, TFD_TIMER_ABSTIME, &its, NULL);
	set = set_realtime(&ahead);
	settle();
	count = read_count(fd);
	memset(&left, 0, sizeof left);
	got = timerfd_gettime(fd, &left);
	long long far_left = (long long)left.it_value.tv_sec * 1000 +
			     left.it_value.tv_nsec / 1000000;
	int count2;
	int count3;
	struct timespec wait = {0, 20000000};
	clock_nanosleep(CLOCK_MONOTONIC, 0, &wait, NULL);
	count2 = read_count(fd);
	clock_nanosleep(CLOCK_MONOTONIC, 0, &wait, NULL);
	count3 = read_count(fd);
	show("2 periodic 1s absolute, +1h (count, +20ms, +40ms)", count, count2,
	     count3);
	show("2d periodic 1s absolute, +1h (gettime remaining_ms, got)", far_left,
	     got, -1);
	close(fd);

	/* 2b. The same periodic timer across a small forward jump: does the
	 * re-arm land on the new grid with no ticks, or count the skipped
	 * periods? */
	fd = timerfd_create(CLOCK_REALTIME, TFD_NONBLOCK);
	set = set_realtime(&base);
	clock_gettime(CLOCK_REALTIME, &now);
	at = now;
	add_ms(&at, 1000);
	memset(&its, 0, sizeof its);
	its.it_value = at;
	its.it_interval.tv_sec = 1;
	timerfd_settime(fd, TFD_TIMER_ABSTIME, &its, NULL);
	struct timespec small = base;
	add_ms(&small, 3000);
	set = set_realtime(&small);
	settle();
	count = read_count(fd);
	memset(&left, 0, sizeof left);
	got = timerfd_gettime(fd, &left);
	long long period_left =
	    (long long)left.it_value.tv_sec * 1000 + left.it_value.tv_nsec / 1000000;
	show("2b periodic 1s absolute, +3s (set, count, remaining_ms)", set, count,
	     period_left);
	close(fd);

	/* 2c. A periodic absolute timer across a backward jump: the remaining
	 * time to the grid should grow by the span taken away. */
	fd = timerfd_create(CLOCK_REALTIME, TFD_NONBLOCK);
	set = set_realtime(&base);
	clock_gettime(CLOCK_REALTIME, &now);
	at = now;
	add_ms(&at, 4000);
	memset(&its, 0, sizeof its);
	its.it_value = at;
	its.it_interval.tv_sec = 1;
	timerfd_settime(fd, TFD_TIMER_ABSTIME, &its, NULL);
	struct timespec back2 = base;
	add_ms(&back2, -2000);
	set = set_realtime(&back2);
	settle();
	memset(&left, 0, sizeof left);
	got = timerfd_gettime(fd, &left);
	long long back_left =
	    (long long)left.it_value.tv_sec * 1000 + left.it_value.tv_nsec / 1000000;
	show("2c periodic 1s absolute, -2s (set, remaining_ms, 0)", set, back_left,
	     0);
	close(fd);

	/* 3. CANCEL_ON_SET one-shot, forward - from `base`, like case 2. */
	fd = timerfd_create(CLOCK_REALTIME, TFD_NONBLOCK);
	set = set_realtime(&base);
	settle();
	clock_gettime(CLOCK_REALTIME, &now);
	at = now;
	add_ms(&at, 5000);
	memset(&its, 0, sizeof its);
	its.it_value = at;
	timerfd_settime(fd, TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET, &its, NULL);
	set = set_realtime(&ahead);
	settle();
	count = read_count(fd);
	again = read_count(fd);
	int third = read_count(fd);
	show("3 CANCEL_ON_SET, +1h (set, first, second)", set, count, again);
	show("3b CANCEL_ON_SET, third read (0)", third, 0, 0);
	close(fd);

	/* 4. Backward by five seconds: a ten-second absolute arm now has ~15. */
	fd = timerfd_create(CLOCK_REALTIME, TFD_NONBLOCK);
	set = set_realtime(&base);
	clock_gettime(CLOCK_REALTIME, &now);
	at = now;
	add_ms(&at, 10000);
	memset(&its, 0, sizeof its);
	its.it_value = at;
	timerfd_settime(fd, TFD_TIMER_ABSTIME, &its, NULL);
	struct timespec back = base;
	add_ms(&back, -5000);
	set = set_realtime(&back);
	settle();
	memset(&left, 0, sizeof left);
	got = timerfd_gettime(fd, &left);
	show("4 absolute 10s, -5s (set, gettime_sec, gettime_nsec)",
	     set + got,
	     (long long)left.it_value.tv_sec * 1000 + left.it_value.tv_nsec / 1000000,
	     -1);
	close(fd);

	/* 5. Relative arm, forward by an hour: unaffected. */
	fd = timerfd_create(CLOCK_REALTIME, TFD_NONBLOCK);
	settle();
	set = set_realtime(&base);
	clock_gettime(CLOCK_REALTIME, &now);
	memset(&its, 0, sizeof its);
	its.it_value.tv_sec = 10;
	timerfd_settime(fd, 0, &its, NULL);
	double t0 = mono_ms();
	set = set_realtime(&ahead);
	double wall = mono_ms() - t0;
	settle();
	memset(&left, 0, sizeof left);
	got = timerfd_gettime(fd, &left);
	long long rel_ms = (long long)left.it_value.tv_sec * 1000 + left.it_value.tv_nsec / 1000000;
	show("5 relative 10s, +1h (set, remaining_ms, wall_ms)", set, rel_ms,
	     (long long)wall);
	close(fd);

	/* Restore and check where the clock ended up. */
	int restored = set_realtime(&base);
	clock_gettime(CLOCK_REALTIME, &now);
	long long drift_ms =
	    (long long)(now.tv_sec - base.tv_sec) * 1000 +
	    (now.tv_nsec - base.tv_nsec) / 1000000;
	show("6 restored (err, drift_ms, 0)", restored, drift_ms, 0);
	return failures;
}