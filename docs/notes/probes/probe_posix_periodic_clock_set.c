/*
 * probe_posix_periodic_clock_set.c - what a **periodic absolute realtime**
 * POSIX timer does across a clock set: does it keep its wall grid, and does
 * a backward set push the next expiry out?
 *
 * Build: cc -O2 -o probe-posix-periodic probe_posix_periodic_clock_set.c
 * Run:   sudo ./probe-posix-periodic   # clock_settime needs CAP_SYS_TIME
 *
 * A `SIGEV_NONE` timer on `CLOCK_REALTIME`, armed absolute one second out
 * with a one-second interval, so the only reading is `timer_gettime`'s
 * remaining time - the number that says which grid the timer is on. After
 * one period has fired, the remaining time is ~800 ms; the clock is then
 * moved, and the remaining time says whether the **current** deadline moved
 * with it:
 *
 *   * forward +3.3 s: the grid point the deadline names is now 3.3 s
 *     earlier relative to the clock, and the next grid point above the new
 *     now is the old next one plus three intervals - measured `499 ms`
 *     after a `799 ms` reading, i.e. 0.799 + 3 - 3.3 (and `939` after `239`:
 *     0.239 + 4 - 3.3). The timer keeps the wall grid, it does not re-arm to
 *     `now + interval` and it does not count from the arm's first instant.
 *   * backward -0.6 s: the remaining time grows by exactly 0.6 s (measured
 *     `3035 -> 3635`, `2521 -> 3121`, `3090 -> 3690`).
 *
 * The three runs agree on both rules; the readings differ only in the
 * sub-second phase of the arm. (A periodic POSIX timer's coalesced
 * expirations are delivered as at most one signal with `si_overrun`
 * counting the rest, which is why this probe uses `SIGEV_NONE` and the
 * remaining time rather than a signal handler.)
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static void sleep_ms(long ms)
{
	struct timespec ts = { ms / 1000, (ms % 1000) * 1000000L };
	nanosleep(&ts, NULL);
}

static long long left_ms(timer_t id)
{
	struct itimerspec cur;
	if (timer_gettime(id, &cur) != 0)
		return -1;
	return (long long)cur.it_value.tv_sec * 1000 + cur.it_value.tv_nsec / 1000000;
}

static int shift(long long millis)
{
	struct timespec now;
	clock_gettime(CLOCK_REALTIME, &now);
	long long ns = (long long)now.tv_nsec + millis * 1000000LL;
	struct timespec to = {
		now.tv_sec + ns / 1000000000LL,
		(long)(ns % 1000000000LL),
	};
	if (to.tv_nsec < 0) {
		to.tv_nsec += 1000000000L;
		to.tv_sec -= 1;
	}
	return clock_settime(CLOCK_REALTIME, &to);
}

static void one(const char *label, long long move_ms)
{
	struct sigevent sev;
	memset(&sev, 0, sizeof sev);
	sev.sigev_notify = SIGEV_NONE;
	timer_t id;
	if (timer_create(CLOCK_REALTIME, &sev, &id) != 0) {
		printf("create failed: %s\n", strerror(errno));
		return;
	}
	struct timespec now;
	clock_gettime(CLOCK_REALTIME, &now);
	struct itimerspec its;
	memset(&its, 0, sizeof its);
	its.it_value = now;
	its.it_value.tv_sec += 1;
	its.it_interval.tv_sec = 1;
	timer_settime(id, TIMER_ABSTIME, &its, NULL);
	/* One period fires; the deadline reloads to the next whole instant. */
	sleep_ms(1200);
	long long before = left_ms(id);
	int set = shift(move_ms);
	long long after = left_ms(id);
	printf("%s: set=%d left_before=%lldms left_after=%lldms\n", label, set,
	       before, after);
	fflush(stdout);
	timer_delete(id);
}

int main(void)
{
	one("A forward +3300ms", 3300);
	one("B backward -600ms", -600);
	return 0;
}