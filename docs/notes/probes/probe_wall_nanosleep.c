/*
 * probe_wall_nanosleep.c - what an **absolute `CLOCK_REALTIME` sleep** does
 * when the realtime clock is set, measured on the host before this kernel
 * served the form.
 *
 * Build: cc -O2 -pthread -o probe-wall-nanosleep probe_wall_nanosleep.c
 * Run:   sudo ./probe-wall-nanosleep     # clock_settime needs CAP_SYS_TIME
 *
 * The clock moves from a helper thread while the main thread sleeps; the
 * answers measured on 2026-12-12:
 *
 *   1. A five-second absolute sleep, the clock put an hour forward 50 ms in:
 *      returns 0 at ~50 ms - the instant it named is now in the past.
 *   2. A one-second absolute sleep, the clock put one second back 50 ms in:
 *      returns at ~2050 ms, not ~1050 - the sleep waits until the adjusted
 *      clock reaches the instant (POSIX's rule for an absolute sleep; the
 *      man page's NOTES say the new clock value decides).
 *   3. A three-second absolute sleep with the clock one second back at
 *      100 ms: ~4100 ms (the same rule with more room).
 *   4. A three-second absolute sleep with the clock one second forward (not
 *      past) at 100 ms: ~2100 ms.
 *
 * A **relative** sleep is untouched by any of this: it counts monotonic time
 * whatever clock it names, which the `probe_timerfd_clock_was_set.c` probe's
 * relative case shows for the descriptor's sibling.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static long long g_shift_ms;
static unsigned g_delay_ms;

static void *mover(void *arg)
{
	struct timespec base;
	(void)arg;
	clock_gettime(CLOCK_REALTIME, &base);
	long long ns = (long long)base.tv_nsec + g_shift_ms * 1000000LL;
	struct timespec to = {
		base.tv_sec + ns / 1000000000LL,
		(long)(ns % 1000000000LL),
	};
	if (to.tv_nsec < 0) {
		to.tv_nsec += 1000000000L;
		to.tv_sec -= 1;
	}
	usleep(g_delay_ms * 1000);
	if (clock_settime(CLOCK_REALTIME, &to) < 0)
		fprintf(stderr, "set failed: %s\n", strerror(errno));
	return NULL;
}

static double mono_ms(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (double)ts.tv_sec * 1000.0 + (double)ts.tv_nsec / 1e6;
}

/* Sleep absolutely `seconds` out while the mover applies `shift_ms` after
 * `delay_ms`, and print the answer and the wall time it took. */
static void question(const char *label, long long seconds, long long shift_ms,
		     unsigned delay_ms)
{
	pthread_t t;
	struct timespec base, at, now;

	clock_gettime(CLOCK_REALTIME, &base);
	clock_gettime(CLOCK_REALTIME, &now);
	at = now;
	at.tv_sec += seconds;
	g_shift_ms = shift_ms;
	g_delay_ms = delay_ms;
	pthread_create(&t, NULL, mover, NULL);
	double t0 = mono_ms();
	int r = clock_nanosleep(CLOCK_REALTIME, TIMER_ABSTIME, &at, NULL);
	double elapsed = mono_ms() - t0;
	pthread_join(t, NULL);
	printf("%s: r=%d elapsed=%.1fms\n", label, r, elapsed);
	fflush(stdout);
	clock_settime(CLOCK_REALTIME, &base);
}

int main(void)
{
	question("1 +5s absolute, clock +1h at 50ms", 5, 3600000, 50);
	question("2 +1s absolute, clock -1s at 50ms", 1, -1000, 50);
	question("3 +3s absolute, clock -1s at 100ms", 3, -1000, 100);
	question("4 +3s absolute, clock +1s at 100ms", 3, 1000, 100);
	return 0;
}