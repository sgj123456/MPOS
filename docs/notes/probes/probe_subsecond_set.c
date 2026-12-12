/*
 * probe_subsecond_set.c - whether a **sub-second** `settimeofday` /
 * `clock_settime` lands in the wall clock, measured on the host before this
 * kernel began keeping its boot anchor in nanoseconds.
 *
 * Build: cc -O2 -o probe-subsecond-set probe_subsecond_set.c
 * Run:   sudo ./probe-subsecond-set    # clock_settime needs CAP_SYS_TIME
 *
 * A set names a whole second ten (twenty) seconds ahead plus a fraction; the
 * next read must carry that fraction. Measured on 2026-12-12: settimeofday
 * with 500000 microseconds read back 0 ms past the named instant (only the
 * call's own elapsed time), and clock_settime with 250000000 nanoseconds the
 * same - the kernel keeps the anchor in nanoseconds, and a whole-second
 * anchor would read ~500 ms (or ~250 ms) low.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

int main(void)
{
	struct timespec base, after;
	clock_gettime(CLOCK_REALTIME, &base);

	/* settimeofday: a half second. */
	struct timeval tv;
	gettimeofday(&tv, NULL);
	long target_sec = tv.tv_sec + 10;
	struct timeval set = { target_sec, 500000 };
	int r = settimeofday(&set, NULL);
	clock_gettime(CLOCK_REALTIME, &after);
	long long diff_ms = (after.tv_sec - target_sec) * 1000 +
			    (after.tv_nsec - 500000000) / 1000000;
	printf("settimeofday(+.5s): r=%d reads=%lldms past the instant\n", r, diff_ms);
	struct timeval back = { base.tv_sec, base.tv_nsec / 1000 };
	settimeofday(&back, NULL);

	/* clock_settime: a quarter second. */
	clock_gettime(CLOCK_REALTIME, &base);
	long target2 = base.tv_sec + 20;
	struct timespec ts = { target2, 250000000 };
	r = clock_settime(CLOCK_REALTIME, &ts);
	clock_gettime(CLOCK_REALTIME, &after);
	diff_ms = (after.tv_sec - target2) * 1000 + (after.tv_nsec - 250000000) / 1000000;
	printf("clock_settime(+.25s): r=%d reads=%lldms past the instant\n", r, diff_ms);
	clock_settime(CLOCK_REALTIME, &base);
	return 0;
}