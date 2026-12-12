/*
 * probe_alarm_nanosleep.c - what `clock_nanosleep` on the two alarm clocks
 * answers, and in which order the capability hides behind the request.
 *
 * Build: cc -O2 -o probe-alarm-nanosleep probe_alarm_nanosleep.c
 * Run:   ./probe-alarm-nanosleep           # uid 1000: the refusals
 *        sudo ./probe-alarm-nanosleep      # root: served by the base clock
 *
 * Measured on the host (2026-12-12), the answers the pin in `t-nanosleep`
 * mirrors:
 *
 *   * uid 1000: both ids answer `EPERM` for every form - relative zero, a
 *     real span, absolute past and absolute future;
 *   * but `NULL` as the request is **`EFAULT`** and a `tv_nsec` of exactly a
 *     billion is **`EINVAL`**, both *before* the capability is asked;
 *   * root (the initial user namespace's `CAP_WAKE_ALARM`): all of them are
 *     served - the relative spans by the base clock, the absolute past
 *     instant returning at once, the future one sleeping to it.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static void one(const char *label, clockid_t clk, int flags, struct timespec *req,
		struct timespec *remp)
{
	struct timespec rem = {0};
	int r = clock_nanosleep(clk, flags, req, remp ? remp : &rem);
	printf("%s: uid=%d r=%d (%s) rem=%ld.%09ld\n", label, getuid(), r,
	       r ? strerror(r) : "Success", (long)rem.tv_sec, (long)rem.tv_nsec);
	fflush(stdout);
}

int main(void)
{
	struct timespec zero = {0};
	one("alarm 8 rel zero", CLOCK_REALTIME_ALARM, 0, &zero, NULL);
	one("alarm 9 rel zero", CLOCK_BOOTTIME_ALARM, 0, &zero, NULL);
	struct timespec ten_ms = {0, 10000000};
	one("alarm 8 rel 10ms", CLOCK_REALTIME_ALARM, 0, &ten_ms, NULL);
	one("alarm 9 rel 10ms", CLOCK_BOOTTIME_ALARM, 0, &ten_ms, NULL);
	struct timespec past = {0, 1000000};
	one("alarm 8 abs 1ms past", CLOCK_REALTIME_ALARM, TIMER_ABSTIME, &past, NULL);
	one("alarm 9 abs 1ms past", CLOCK_BOOTTIME_ALARM, TIMER_ABSTIME, &past, NULL);
	struct timespec now;
	clock_gettime(CLOCK_REALTIME, &now);
	struct timespec future = now;
	future.tv_nsec += 10000000;
	if (future.tv_nsec >= 1000000000) {
		future.tv_nsec -= 1000000000;
		future.tv_sec++;
	}
	one("alarm 8 abs +10ms", CLOCK_REALTIME_ALARM, TIMER_ABSTIME, &future, NULL);
	one("alarm 8 with NULL req", CLOCK_REALTIME_ALARM, 0, NULL, NULL);
	struct timespec bad = {0, 1000000000};
	one("alarm 8 rel bad nsec", CLOCK_REALTIME_ALARM, 0, &bad, NULL);
	return 0;
}