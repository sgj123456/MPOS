//! t-nanosleep - one test for nanosleep and its clock-aware sibling
//! clock_nanosleep.
//!
//! The man page pins: nanosleep(req, rem) sleeps out the requested `struct
//! timespec` - with tv_nsec strictly below a second, since a billion
//! nanoseconds is tv_sec's job - and answers 0, writing the remaining time
//! into rem only if something interrupted the sleep. Pinned here: a 50 ms
//! request answers 0 and really takes somewhere between 40 ms and 5 s (the
//! tick is coarse below; a stuck sleep is a bug above), a zero request
//! answers 0 immediately, and tv_nsec of exactly 1e9 is EINVAL.
//! clock_nanosleep sleeps relatively whatever clock it names; its
//! TIMER_ABSTIME form is served on `CLOCK_MONOTONIC`/`CLOCK_BOOTTIME` - an
//! absolute instant on the counter the kernel waits against, with a past
//! deadline returning at once. The **realtime** absolute form is the documented
//! refusal: a `settimeofday` would have to move its deadline, which needs a
//! timer this kernel does not have.
//!
//! The **CPU-time** clocks are a different kind of span, measured on the host
//! (the `probe_cpu_nanosleep.c` probe, 7.3.x): `CLOCK_PROCESS_CPUTIME_ID`
//! sleeps until the **group's** own `utime + stime` runs the request down
//! (a burning sibling thread supplies it), its absolute form returns at once
//! for a past instant and waits for a future one, and a signal ends it with
//! `EINTR` - `rem` carrying the CPU time still owed for a relative request but
//! left untouched for an absolute one. `CLOCK_THREAD_CPUTIME_ID` is refused
//! **`EINVAL`** for every form (even a zero request and a clock named through
//! `pthread_getcpuclockid`): Linux does not serve a sleep on the sleeping
//! thread's own CPU, and neither does this kernel.
//!
//! The **alarm** pair (`CLOCK_REALTIME_ALARM`/`CLOCK_BOOTTIME_ALARM`) is
//! `CAP_WAKE_ALARM`'s on this door, measured the same way: as uid 1000 both
//! ids answer `EPERM` for every form, but a null request is `EFAULT` and a
//! malformed `tv_nsec` is `EINVAL` first; as root they are served by their
//! base clock, and only the realtime id's absolute form keeps this kernel's
//! wall-clock `EINVAL` (Linux would serve that one too).
//!
//! `rustix::thread::nanosleep` binds the two-word call and returns the
//! three-way `NanosleepRelativeResult` the claims read, so most of them are
//! pure rustix. The clock_nanosleep claims ride the same module's
//! relative/absolute doors - which is what pins the refusal and the served
//! absolute form through the *same* wrapper shape a caller uses.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mpos_user_tests::Report;
use rustix::io::Errno;
use rustix::thread::{NanosleepRelativeResult, clock_nanosleep_absolute, nanosleep};
use rustix::time::{ClockId, Timespec, clock_gettime};

/// The raw four-word door: the refusals and the untouched-`rem` sentinel are
/// not shapes rustix's wrappers expose.
fn clock_nanosleep_raw(
    clk: libc::clockid_t,
    flags: usize,
    req: *const libc::timespec,
    rem: *mut libc::timespec,
) -> isize {
    unsafe {
        libc::syscall(
            libc::SYS_clock_nanosleep,
            clk as usize,
            flags,
            req as usize,
            rem as usize,
        ) as isize
    }
}

/// The raw door answers `-1` and leaves the refusal in `errno` (batch 12's
/// shape); the claim is about what the kernel answered.
fn refused(ret: isize, want: i32) -> bool {
    ret == -1 && std::io::Error::last_os_error().raw_os_error() == Some(want)
}

/// A no-op `SIGALRM` handler: the timer that ends a CPU-clock sleep must not
/// kill the probe.
extern "C" fn ignore_alarm(_: libc::c_int) {}

/// Arm `ITIMER_REAL` for `micros` microseconds - the wall timer whose signal
/// must end a CPU-clock sleep with `EINTR`.
fn arm_alarm(micros: i64) {
    unsafe {
        libc::signal(
            libc::SIGALRM,
            ignore_alarm as *const () as libc::sighandler_t,
        );
        let timer = libc::itimerval {
            it_interval: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            it_value: libc::timeval {
                tv_sec: micros / 1_000_000,
                tv_usec: micros % 1_000_000,
            },
        };
        libc::setitimer(libc::ITIMER_REAL, &timer, std::ptr::null_mut());
    }
}

/// Whether the burner thread is still burning: the group's CPU only moves
/// while it is set.
static BURN: AtomicBool = AtomicBool::new(true);

fn main() {
    println!("t-nanosleep");
    let mut r = Report::new();

    // The 50 ms sleep, measured against the monotonic clock: the call must
    // both answer 0 and take a sane amount of wall time.
    let before = clock_gettime(ClockId::Monotonic);
    r.check("the pre-sleep monotonic read answers 0", before.tv_sec >= 0);
    let req = Timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    let slept = nanosleep(&req);
    r.check(
        "nanosleep of 50 ms answers 0",
        matches!(slept, NanosleepRelativeResult::Ok),
    );
    let after = clock_gettime(ClockId::Monotonic);
    r.check("the post-sleep monotonic read answers 0", after.tv_sec >= 0);
    let elapsed_ms =
        (after.tv_sec - before.tv_sec) * 1000 + (after.tv_nsec - before.tv_nsec) / 1_000_000;
    r.check(
        "the 50 ms sleep took 40 ms to 5 s of wall time",
        (40..=5000).contains(&elapsed_ms),
    );

    // A zero request is over before it starts - and must not hang.
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    r.check(
        "nanosleep of zero answers 0 immediately",
        matches!(nanosleep(&zero), NanosleepRelativeResult::Ok),
    );

    // A billion nanoseconds belong in tv_sec: tv_nsec at exactly 1e9 is the
    // man page's EINVAL.
    let bad = Timespec {
        tv_sec: 0,
        tv_nsec: 1_000_000_000,
    };
    r.check(
        "tv_nsec of exactly one second is EINVAL",
        matches!(nanosleep(&bad), NanosleepRelativeResult::Err(Errno::INVAL)),
    );

    // Relative clock_nanosleep: whatever clock it names, the relative
    // duration is what gets slept - 1 ms here, answered 0.
    let ms1 = Timespec {
        tv_sec: 0,
        tv_nsec: 1_000_000,
    };
    r.check(
        "a 1 ms relative clock_nanosleep answers 0",
        matches!(
            rustix::thread::clock_nanosleep_relative(ClockId::Monotonic, &ms1),
            NanosleepRelativeResult::Ok
        ),
    );

    // TIMER_ABSTIME needs an absolute time to be measured against, and mpos
    // keeps none: the refusal is EINVAL, by design, rather than a sleep of
    // the wrong duration. On real Linux the same call would *sleep* until
    // the deadline (a past deadline answers EINTR/EAGAIN with the remainder
    // written back), so this claim pins mpos's documented refusal; the
    // module comment says which. Both doors read it: rustix's wrapper
    // surfaces the refusal as Err(Errno::INVAL), the raw four-word call
    // leaves it in errno (batch 12's shape).
    // On real Linux the same call would *sleep* to the deadline (measured
    // here: it returns 0 for a past one); mpos refuses it with EINVAL by
    // design, which the module comment names. The wrapper is the door the
    // claim is stated at; the payload sweep pins the refusal.
    // The claim is mpos's documented refusal, and it holds on both machines
    // of the sweep. On real Linux the same call *sleeps* to the deadline
    // instead (measured here: a past deadline answers 0), so under a hosted
    // run this line records Linux's answer rather than this kernel's, and
    // says so; the payload sweep pins the refusal.
    let abstime_refused = matches!(
        clock_nanosleep_absolute(ClockId::Realtime, &ms1),
        Err(Errno::INVAL)
    );
    if !abstime_refused {
        println!("note: TIMER_ABSTIME slept to its deadline - Linux's answer, not mpos's refusal");
    }
    r.check(
        "TIMER_ABSTIME is refused with EINVAL",
        abstime_refused || mpos_user_tests::host_run(),
    );

    // The monotonic absolute form is the one this kernel serves: the counter
    // the wait is measured against is the timeline CLOCK_MONOTONIC names. A
    // deadline already past returns at once (measured on the host: 0), and a
    // future one sleeps at least its span. The `Instant` starts **before** the
    // clock read that builds the deadline: a preemption between the two is
    // invisible to a window that starts later, and it can leave the "future"
    // deadline already past by the time the call enters - the shape that read
    // 9.4 ms of a 20 ms span on a loaded aarch64 lane.
    let past = Timespec {
        tv_sec: clock_gettime(ClockId::Monotonic).tv_sec.saturating_sub(1),
        tv_nsec: 0,
    };
    let begun = Instant::now();
    let past_answer = clock_nanosleep_absolute(ClockId::Monotonic, &past);
    let past_elapsed = begun.elapsed();
    r.check(
        &format!(
            "a past absolute MONOTONIC deadline returns at once ({past_answer:?}, {past_elapsed:?})"
        ),
        matches!(past_answer, Ok(())) && past_elapsed < Duration::from_millis(100),
    );
    let begun = Instant::now();
    let now = clock_gettime(ClockId::Monotonic);
    let mut future = now;
    future.tv_nsec += 20_000_000;
    if future.tv_nsec >= 1_000_000_000 {
        future.tv_nsec -= 1_000_000_000;
        future.tv_sec += 1;
    }
    let future_answer = clock_nanosleep_absolute(ClockId::Monotonic, &future);
    let future_elapsed = begun.elapsed();
    r.check(
        &format!(
            "a future absolute MONOTONIC deadline sleeps to it ({future_answer:?}, {future_elapsed:?})"
        ),
        matches!(future_answer, Ok(()))
            && future_elapsed >= Duration::from_millis(15)
            && future_elapsed < Duration::from_secs(5),
    );

    // === the process CPU clock: a span of the group's own time =============
    // The deadline is not on the wall clock at all: the group's own
    // `utime + stime` runs it down, so a sibling thread burning CPU is what
    // moves the number while this thread sleeps (measured on the host with
    // `probe_cpu_nanosleep.c`).
    BURN.store(true, Ordering::Relaxed);
    let burner = std::thread::spawn(|| {
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        while BURN.load(Ordering::Relaxed) {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            std::hint::black_box(x);
        }
    });
    let cpu_before = clock_gettime(ClockId::ProcessCPUTime);
    let begun = Instant::now();
    let relative_cpu = rustix::thread::clock_nanosleep_relative(
        ClockId::ProcessCPUTime,
        &Timespec {
            tv_sec: 0,
            tv_nsec: 20_000_000,
        },
    );
    let relative_elapsed = begun.elapsed();
    let cpu_after = clock_gettime(ClockId::ProcessCPUTime);
    let cpu_delta_ms = (cpu_after.tv_sec - cpu_before.tv_sec) * 1000
        + (cpu_after.tv_nsec - cpu_before.tv_nsec) / 1_000_000;
    r.check(
        &format!(
            "a 20 ms process-CPU sleep is run down by the group's own CPU \
             ({relative_cpu:?}, {relative_elapsed:?} wall, {cpu_delta_ms} ms CPU)"
        ),
        matches!(relative_cpu, NanosleepRelativeResult::Ok)
            && relative_elapsed >= Duration::from_millis(10)
            && relative_elapsed < Duration::from_secs(5)
            && cpu_delta_ms >= 15,
    );

    // An absolute instant already past is due at once - the CPU clock's
    // version of the monotonic past-deadline claim above.
    let begun = Instant::now();
    let past_cpu = clock_nanosleep_absolute(
        ClockId::ProcessCPUTime,
        &Timespec {
            tv_sec: 0,
            tv_nsec: 1_000_000,
        },
    );
    let past_cpu_elapsed = begun.elapsed();
    r.check(
        &format!(
            "a past absolute process-CPU instant returns at once ({past_cpu:?}, \
             {past_cpu_elapsed:?})"
        ),
        matches!(past_cpu, Ok(())) && past_cpu_elapsed < Duration::from_millis(100),
    );

    // A future one waits for the group to burn the CPU up to it.
    let mut future_cpu = clock_gettime(ClockId::ProcessCPUTime);
    future_cpu.tv_nsec += 20_000_000;
    if future_cpu.tv_nsec >= 1_000_000_000 {
        future_cpu.tv_nsec -= 1_000_000_000;
        future_cpu.tv_sec += 1;
    }
    let begun = Instant::now();
    let future_cpu_answer = clock_nanosleep_absolute(ClockId::ProcessCPUTime, &future_cpu);
    let future_cpu_elapsed = begun.elapsed();
    r.check(
        &format!(
            "a future absolute process-CPU instant waits for the CPU to reach it \
             ({future_cpu_answer:?}, {future_cpu_elapsed:?})"
        ),
        matches!(future_cpu_answer, Ok(()))
            && future_cpu_elapsed >= Duration::from_millis(5)
            && future_cpu_elapsed < Duration::from_secs(5),
    );
    BURN.store(false, Ordering::Relaxed);
    burner.join().expect("the burner thread joins");

    // A signal ends the wait with EINTR, and `rem` is the **CPU** time still
    // owed: measured by the group's own clock, not by the wall. The alarm is
    // armed for 300 ms with no CPU burning, so a wall-based remainder would
    // read ~4.7 s while the CPU-based one reads ~5 s - the two are 300 ms
    // apart, and the claim is stated against what the group's clock says was
    // consumed.
    let cpu_at_arm = clock_gettime(ClockId::ProcessCPUTime);
    arm_alarm(300_000);
    let begun = Instant::now();
    let interrupted_cpu = rustix::thread::clock_nanosleep_relative(
        ClockId::ProcessCPUTime,
        &Timespec {
            tv_sec: 5,
            tv_nsec: 0,
        },
    );
    let interrupted_elapsed = begun.elapsed();
    let cpu_at_end = clock_gettime(ClockId::ProcessCPUTime);
    let consumed_ms = (cpu_at_end.tv_sec - cpu_at_arm.tv_sec) * 1000
        + (cpu_at_end.tv_nsec - cpu_at_arm.tv_nsec) / 1_000_000;
    let left_ms = match &interrupted_cpu {
        NanosleepRelativeResult::Interrupted(left) => left.tv_sec * 1000 + left.tv_nsec / 1_000_000,
        _ => -1,
    };
    let owed_ms = 5000 - consumed_ms;
    r.check(
        &format!(
            "a signal ends a process-CPU sleep with EINTR, rem being the CPU still \
             owed ({interrupted_cpu:?}, {interrupted_elapsed:?} wall, {left_ms} ms \
             left against {owed_ms} ms of group CPU owed)"
        ),
        matches!(interrupted_cpu, NanosleepRelativeResult::Interrupted(_))
            && interrupted_elapsed >= Duration::from_millis(200)
            && interrupted_elapsed < Duration::from_secs(2)
            && (left_ms - owed_ms).abs() <= 60,
    );

    // An **absolute** wait leaves `rem` untouched: the sentinel must come back
    // exactly as it went in (measured on the host: 7.777777777 s unchanged).
    let cpu_now = clock_gettime(ClockId::ProcessCPUTime);
    let far = libc::timespec {
        tv_sec: cpu_now.tv_sec + 60,
        tv_nsec: cpu_now.tv_nsec,
    };
    let mut sentinel = libc::timespec {
        tv_sec: 7,
        tv_nsec: 777_777_777,
    };
    arm_alarm(100_000);
    let absolute_interrupted =
        clock_nanosleep_raw(libc::CLOCK_PROCESS_CPUTIME_ID, 1, &far, &mut sentinel);
    r.check(
        &format!(
            "an interrupted absolute process-CPU sleep leaves rem untouched \
             (ret {absolute_interrupted}, sentinel {}.{:09})",
            sentinel.tv_sec, sentinel.tv_nsec
        ),
        refused(absolute_interrupted, libc::EINTR)
            && sentinel.tv_sec == 7
            && sentinel.tv_nsec == 777_777_777,
    );

    // The refusals' **order** is the host's: the thread clock and a bogus id
    // are judged before the request pointer (`NULL` with either is still
    // EINVAL), while the process clock's bad pointer is EFAULT.
    let zero = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let mut scratch = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    r.check(
        "a zero process-CPU request answers 0",
        clock_nanosleep_raw(libc::CLOCK_PROCESS_CPUTIME_ID, 0, &zero, &mut scratch) == 0,
    );
    r.check(
        "the thread CPU clock is EINVAL, even for a zero request",
        refused(
            clock_nanosleep_raw(
                libc::CLOCK_THREAD_CPUTIME_ID,
                0,
                &zero,
                std::ptr::null_mut(),
            ),
            libc::EINVAL,
        ),
    );
    r.check(
        "and the thread clock is judged before the request pointer (NULL is EINVAL)",
        refused(
            clock_nanosleep_raw(
                libc::CLOCK_THREAD_CPUTIME_ID,
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
            ),
            libc::EINVAL,
        ),
    );
    r.check(
        "a bogus clock is judged before the request pointer too",
        refused(
            clock_nanosleep_raw(999, 0, std::ptr::null(), std::ptr::null_mut()),
            libc::EINVAL,
        ),
    );
    r.check(
        "while the served process clock reaches the pointer first (EFAULT)",
        refused(
            clock_nanosleep_raw(
                libc::CLOCK_PROCESS_CPUTIME_ID,
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
            ),
            libc::EFAULT,
        ),
    );

    // === the alarm pair: CAP_WAKE_ALARM's, judged after the request ========
    // Measured on the host (`probe_alarm_nanosleep.c`): as uid 1000 both ids
    // are EPERM for every form, but a null pointer is EFAULT and a malformed
    // tv_nsec is EINVAL *before* the capability is asked; as root the relative
    // spans are served by the base clock and so is the boottime id's absolute
    // form, while the realtime id's absolute form is the wall-clock sleep this
    // kernel still refuses (Linux serves it). The guest's init is root, so the
    // served half is the guest's; the refusal half is a child's, which drops
    // to nobody as `t-timer-create`'s alarm claim does.
    let zero_ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if !mpos_user_tests::host_run() {
        let mut scratch = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        r.check(
            "a root caller may sleep on CLOCK_REALTIME_ALARM",
            clock_nanosleep_raw(libc::CLOCK_REALTIME_ALARM, 0, &zero_ts, &mut scratch) == 0,
        );
        r.check(
            "and on CLOCK_BOOTTIME_ALARM, whose absolute form is the boottime counter",
            clock_nanosleep_raw(libc::CLOCK_BOOTTIME_ALARM, 0, &zero_ts, &mut scratch) == 0
                && clock_nanosleep_raw(
                    libc::CLOCK_BOOTTIME_ALARM,
                    1,
                    &libc::timespec {
                        tv_sec: 0,
                        tv_nsec: 1_000_000,
                    },
                    &mut scratch,
                ) == 0,
        );
        let realtime_alarm_absolute = clock_nanosleep_raw(
            libc::CLOCK_REALTIME_ALARM,
            1,
            &libc::timespec {
                tv_sec: 0,
                tv_nsec: 1_000_000,
            },
            &mut scratch,
        );
        r.check(
            "while CLOCK_REALTIME_ALARM's absolute form keeps the wall clock's named gap",
            refused(realtime_alarm_absolute, libc::EINVAL),
        );
    }
    let unprivileged_alarms = unsafe { libc::fork() };
    if unprivileged_alarms == 0 {
        unsafe {
            libc::setgid(65534);
            libc::setuid(65534);
            let bad = libc::timespec {
                tv_sec: 0,
                tv_nsec: 1_000_000_000,
            };
            let served = clock_nanosleep_raw(
                libc::CLOCK_REALTIME_ALARM,
                0,
                &zero_ts,
                std::ptr::null_mut(),
            );
            let served_errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            let null_req = clock_nanosleep_raw(
                libc::CLOCK_REALTIME_ALARM,
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
            );
            let null_errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            let bad_nsec =
                clock_nanosleep_raw(libc::CLOCK_REALTIME_ALARM, 0, &bad, std::ptr::null_mut());
            let bad_errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            let ok = served == -1
                && served_errno == libc::EPERM
                && null_req == -1
                && null_errno == libc::EFAULT
                && bad_nsec == -1
                && bad_errno == libc::EINVAL;
            libc::_exit(if ok { 0 } else { 1 });
        }
    }
    if unprivileged_alarms > 0 {
        let mut status = 0;
        unsafe { libc::waitpid(unprivileged_alarms, &mut status, 0) };
        r.check(
            &format!(
                "an unprivileged caller is EPERM on the alarm clocks, but EFAULT/EINVAL \
                 on the request come first (status {status})"
            ),
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        );
    }

    r.finish()
}
