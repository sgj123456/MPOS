/*
 * probe_cpu_nanosleep.c - what `clock_nanosleep(CLOCK_{PROCESS,THREAD}_CPUTIME_ID)`
 * answers, measured at the raw libc door on a host Linux before this kernel
 * served it.
 *
 * Build: cc -O2 -pthread -o probe-cpu-nanosleep probe_cpu_nanosleep.c
 * Run:   ./probe-cpu-nanosleep
 *
 * The questions, each a claim the pin in `t-nanosleep` mirrors:
 *
 *   1. An **absolute** CPU-time instant already past returns 0 at once.
 *   2. A **relative** process-CPU sleep runs down while a sibling thread
 *      burns the group's CPU, and returns 0 when the requested CPU time is
 *      consumed (the wall elapsed is the requested CPU plus scheduling slack).
 *   3. A signal ends a process-CPU sleep with `EINTR`, and `rem` carries the
 *      CPU time that was still owed.
 *   4. A **thread**-CPU relative sleep cannot end on its own (the sleeping
 *      thread accrues no CPU), so it blocks until a signal: `EINTR`, with the
 *      request still in `rem`. That asymmetry is why Linux's own answer is a
 *      deadlock risk rather than a bug.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static atomic_int burn = 1;

static void *spinner(void *arg)
{
	(void)arg;
	volatile unsigned long x = 0;
	while (atomic_load(&burn))
		x++;
	return NULL;
}

static void on_alarm(int sig)
{
	(void)sig;
}

static double mono_ms(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (double)ts.tv_sec * 1000.0 + (double)ts.tv_nsec / 1e6;
}

static void show(const char *label, int r, int err, struct timespec *rem,
		 double elapsed)
{
	printf("%s: r=%d errno=%d (%s) elapsed=%.3fms rem=%ld.%09ld\n",
	       label, r, err, strerror(err), elapsed, (long)rem->tv_sec,
	       (long)rem->tv_nsec);
	fflush(stdout);
}

static void arm_alarm(unsigned seconds)
{
	struct sigaction sa;
	memset(&sa, 0, sizeof sa);
	sa.sa_handler = on_alarm;
	sigaction(SIGALRM, &sa, NULL);
	alarm(seconds);
}

int main(void)
{
	struct timespec rem;
	pthread_t thread;

	/* 1. A past absolute CPU instant. Every process has used > 1 ms of CPU
	 * by the time this line runs, but make it certain. */
	rem = (struct timespec){ .tv_sec = 0, .tv_nsec = 0 };
	struct timespec past = { .tv_sec = 0, .tv_nsec = 1000000 };
	double t0 = mono_ms();
	int r = clock_nanosleep(CLOCK_PROCESS_CPUTIME_ID, TIMER_ABSTIME, &past, &rem);
	show("1 absolute 1ms CPU (already past)", r, errno, &rem, mono_ms() - t0);

	/* 2. A relative 20 ms of process CPU, supplied by a sibling thread. */
	atomic_store(&burn, 1);
	if (pthread_create(&thread, NULL, spinner, NULL) != 0) {
		perror("pthread_create");
		return 1;
	}
	struct timespec req = { .tv_sec = 0, .tv_nsec = 20000000 };
	rem = (struct timespec){ .tv_sec = 0, .tv_nsec = 0 };
	t0 = mono_ms();
	r = clock_nanosleep(CLOCK_PROCESS_CPUTIME_ID, 0, &req, &rem);
	double elapsed = mono_ms() - t0;
	show("2 relative 20ms process CPU, sibling burns", r, errno, &rem, elapsed);
	atomic_store(&burn, 0);
	pthread_join(thread, NULL);

	/* 3. A signal ends a process-CPU sleep; `rem` is the CPU still owed. */
	arm_alarm(1);
	atomic_store(&burn, 1);
	pthread_create(&thread, NULL, spinner, NULL);
	struct timespec long_req = { .tv_sec = 5, .tv_nsec = 0 };
	rem = (struct timespec){ .tv_sec = 0, .tv_nsec = 0 };
	t0 = mono_ms();
	r = clock_nanosleep(CLOCK_PROCESS_CPUTIME_ID, 0, &long_req, &rem);
	elapsed = mono_ms() - t0;
	show("3 relative 5s process CPU, SIGALRM at 1s", r, errno, &rem, elapsed);
	atomic_store(&burn, 0);
	pthread_join(thread, NULL);

	/* 4. A thread-CPU sleep of its own CPU cannot finish while it sleeps. */
	arm_alarm(1);
	struct timespec thread_req = { .tv_sec = 0, .tv_nsec = 100000000 };
	rem = (struct timespec){ .tv_sec = 0, .tv_nsec = 0 };
	t0 = mono_ms();
	r = clock_nanosleep(CLOCK_THREAD_CPUTIME_ID, 0, &thread_req, &rem);
	elapsed = mono_ms() - t0;
	show("4 relative 100ms thread CPU (blocks until signal)", r, errno, &rem,
	     elapsed);

	/* 5. The thread clock's past absolute instant is served at once. */
	struct timespec thread_past = { .tv_sec = 0, .tv_nsec = 1000000 };
	rem = (struct timespec){ .tv_sec = 0, .tv_nsec = 0 };
	t0 = mono_ms();
	r = clock_nanosleep(CLOCK_THREAD_CPUTIME_ID, TIMER_ABSTIME, &thread_past, &rem);
	show("5 absolute 1ms thread CPU (already past)", r, errno, &rem,
	     mono_ms() - t0);

	/* 6. A zero thread-CPU request: the class answer without any waiting. */
	struct timespec zero = { .tv_sec = 0, .tv_nsec = 0 };
	rem = (struct timespec){ .tv_sec = 0, .tv_nsec = 0 };
	t0 = mono_ms();
	r = clock_nanosleep(CLOCK_THREAD_CPUTIME_ID, 0, &zero, &rem);
	show("6 relative zero thread CPU", r, errno, &rem, mono_ms() - t0);

	/* 7. A zero process-CPU request. */
	rem = (struct timespec){ .tv_sec = 0, .tv_nsec = 0 };
	t0 = mono_ms();
	r = clock_nanosleep(CLOCK_PROCESS_CPUTIME_ID, 0, &zero, &rem);
	show("7 relative zero process CPU", r, errno, &rem, mono_ms() - t0);

	/* 8. A thread clock named by pthread_getcpuclockid (the encoded tid a
	 * caller can pass), to tell "this clock class is refused" from "the
	 * CLOCK_THREAD_CPUTIME_ID spelling resolves to something else". */
	clockid_t own;
	if (pthread_getcpuclockid(pthread_self(), &own) == 0) {
		rem = (struct timespec){ .tv_sec = 0, .tv_nsec = 0 };
		t0 = mono_ms();
		r = clock_nanosleep(own, 0, &zero, &rem);
		show("8 relative zero via pthread_getcpuclockid", r, errno, &rem,
		     mono_ms() - t0);
	} else {
		printf("8 pthread_getcpuclockid failed\n");
	}

	/* 9. The refusal order the handler must keep: clock first or pointer
	 * first, on each of the two CPU clocks and on a bogus id. */
	t0 = mono_ms();
	r = clock_nanosleep(CLOCK_THREAD_CPUTIME_ID, 0, NULL, NULL);
	show("9 thread CPU with NULL req", r, errno, &(struct timespec){0}, mono_ms() - t0);
	t0 = mono_ms();
	r = clock_nanosleep(CLOCK_PROCESS_CPUTIME_ID, 0, NULL, NULL);
	show("10 process CPU with NULL req", r, errno, &(struct timespec){0}, mono_ms() - t0);
	t0 = mono_ms();
	r = clock_nanosleep((clockid_t)999, 0, NULL, NULL);
	show("11 bogus clock with NULL req", r, errno, &(struct timespec){0}, mono_ms() - t0);

	/* 12. A relative process-CPU sleep of zero while a sibling burns: it
	 * still returns at once (the clock class is not judged only at entry). */
	rem = (struct timespec){ .tv_sec = 0, .tv_nsec = 0 };
	t0 = mono_ms();
	r = clock_nanosleep(CLOCK_PROCESS_CPUTIME_ID, TIMER_ABSTIME, &zero, &rem);
	show("12 absolute zero process CPU", r, errno, &rem, mono_ms() - t0);

	/* 13. An absolute **future** process-CPU instant waits for the sibling to
	 * burn the CPU up to it. */
	struct timespec cpu_now;
	clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &cpu_now);
	struct timespec cpu_future = cpu_now;
	cpu_future.tv_nsec += 20000000;
	if (cpu_future.tv_nsec >= 1000000000) {
		cpu_future.tv_nsec -= 1000000000;
		cpu_future.tv_sec += 1;
	}
	atomic_store(&burn, 1);
	pthread_create(&thread, NULL, spinner, NULL);
	rem = (struct timespec){ .tv_sec = 0, .tv_nsec = 0 };
	t0 = mono_ms();
	r = clock_nanosleep(CLOCK_PROCESS_CPUTIME_ID, TIMER_ABSTIME, &cpu_future, &rem);
	elapsed = mono_ms() - t0;
	show("13 absolute +20ms process CPU, sibling burns", r, errno, &rem, elapsed);
	atomic_store(&burn, 0);
	pthread_join(thread, NULL);

	/* 14. Does an interrupted **absolute** CPU sleep touch rem? The sentinel
	 * says whether the call wrote anything at all. */
	clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &cpu_now);
	struct timespec cpu_far = { .tv_sec = cpu_now.tv_sec + 60, .tv_nsec = 0 };
	rem = (struct timespec){ .tv_sec = 7, .tv_nsec = 777777777 };
	arm_alarm(1);
	atomic_store(&burn, 1);
	pthread_create(&thread, NULL, spinner, NULL);
	t0 = mono_ms();
	r = clock_nanosleep(CLOCK_PROCESS_CPUTIME_ID, TIMER_ABSTIME, &cpu_far, &rem);
	elapsed = mono_ms() - t0;
	show("14 absolute +60s process CPU, SIGALRM at 1s (rem sentinel)", r, errno,
	     &rem, elapsed);
	atomic_store(&burn, 0);
	pthread_join(thread, NULL);

	return 0;
}