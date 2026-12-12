//! t-timerfd - the timer that reports through a descriptor.
//!
//! Pinned here, per timerfd_create(2): the five clocks are the ones the
//! call takes (and a CPU-time clock is EINVAL), the create flags are
//! TFD_NONBLOCK and TFD_CLOEXEC alone, a read shorter than eight bytes is
//! the man page's own EINVAL, an empty nonblocking read is EAGAIN, a
//! disarmed timer gettimes as zeros, an arm is visible in the remaining
//! time, a one-shot's read hands back exactly one expiration, an interval
//! timer's read hands back the pile that built up, and the disarm a zero
//! `it_value` spells is real. A settled wall clock moves a **wall-clock
//! absolute** arm's deadline - a backward set pushes it out, a forward one
//! past it coalesces the expirations - and a `TFD_TIMER_CANCEL_ON_SET` arm
//! answers `ECANCELED` on the first read after the set and `EAGAIN` on the
//! next (measured on the host with `probe_timerfd_clock_was_set.c`).
//!
//! rustix binds the whole family (`timerfd_create`/`timerfd_settime`/
//! `timerfd_gettime`, `ClockId`-typed) except the two out-of-vocabulary
//! words this program claims: the unknown create flag 0xFFFF rides the raw
//! door (clause (c) against rustix's typed flags), and the CPU-time clock -
//! a `ClockId` variant rustix *does* name but timerfd refuses - rides it
//! too, because the claim is the refusal at the syscall level.

use mpos_user_tests::Report;
use rustix::fs::{AtFlags, CWD};
use rustix::io::{Errno, read};
use rustix::pipe::{PipeFlags, pipe_with};
use rustix::time::{
    Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, timerfd_create,
    timerfd_gettime, timerfd_settime,
};
use std::os::fd::AsRawFd;

/// The machine's `struct epoll_event`, x86_64-only packing and all - the same
/// shape `t-epoll` spells, because the wait writes it back.
#[cfg(target_arch = "x86_64")]
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Ev {
    events: u32,
    data: u64,
}
#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Clone, Copy)]
struct Ev {
    events: u32,
    data: u64,
}

/// The door returns `-1` and leaves the refusal in `errno` (batch 12's
/// measurement); the claim is about what the kernel answered.
fn refused(ret: isize, want: i32) -> bool {
    ret == -1 && std::io::Error::last_os_error().raw_os_error() == Some(want)
}

fn sleep_ms(ms: i64) {
    let req = Timespec {
        tv_sec: ms / 1000,
        tv_nsec: (ms % 1000) * 1_000_000,
    };
    let _ = rustix::thread::nanosleep(&req);
}

/// `clock_gettime(CLOCK_REALTIME)` as the wire record: the instant an
/// absolute wall arm names.
fn wall_now() -> libc::timespec {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
    ts
}

/// `clock_settime(CLOCK_REALTIME, at)`: 0 or `-1`/errno. The sweep's programs
/// are root, which is the capability the call wants; a host run as an
/// ordinary user is refused, which is why the clock-moving section is the
/// guest's.
fn set_wall_clock(at: &libc::timespec) -> isize {
    unsafe {
        libc::syscall(
            libc::SYS_clock_settime,
            libc::CLOCK_REALTIME as usize,
            at as *const libc::timespec as usize,
        ) as isize
    }
}

/// `ts` moved by `millis`, normalized into the two-field shape.
fn shift_ms(ts: &mut libc::timespec, millis: i64) {
    let total = ts.tv_nsec + millis * 1_000_000;
    ts.tv_sec += total.div_euclid(1_000_000_000);
    ts.tv_nsec = total.rem_euclid(1_000_000_000);
}

/// The wire record as the rustix wrapper takes it.
fn wire(at: &libc::timespec) -> Timespec {
    Timespec {
        tv_sec: at.tv_sec,
        tv_nsec: at.tv_nsec,
    }
}

/// The eight-byte count a read hands over.
fn take_count(fd: &impl std::os::fd::AsFd) -> Result<u64, Errno> {
    let mut buf = [0u8; 8];
    read(fd, &mut buf)?;
    Ok(u64::from_ne_bytes(buf))
}

fn main() {
    println!("t-timerfd");
    let mut r = Report::new();

    // The clockids the call takes - and the CPU-time one it does not.
    let cpu = unsafe {
        libc::syscall(
            libc::SYS_timerfd_create,
            libc::CLOCK_PROCESS_CPUTIME_ID,
            0u64,
        ) as isize
    };
    r.check(
        "a CPU-time clock answers EINVAL",
        refused(cpu, libc::EINVAL),
    );
    let bad_flags = unsafe {
        libc::syscall(libc::SYS_timerfd_create, libc::CLOCK_MONOTONIC, 0xFFFFu64) as isize
    };
    r.check(
        "unknown create flags answer EINVAL",
        refused(bad_flags, libc::EINVAL),
    );
    // The alarm clocks are `CAP_WAKE_ALARM`'s. A root caller holds the bit and
    // is served (the host run's unprivileged user is not, so that half is the
    // guest's); a child that drops to nobody is refused both ids with EPERM -
    // measured on the host as an unprivileged caller (the cns-probe's tfd.c:
    // both ids EPERM, a bad flags word EINVAL first, which the order above
    // already pins).
    if !mpos_user_tests::host_run() {
        let alarm = unsafe {
            libc::syscall(
                libc::SYS_timerfd_create,
                8u64, /* REALTIME_ALARM */
                0u64,
            ) as isize
        };
        r.check(
            &format!("a root caller may create an alarm timerfd (fd={alarm})"),
            alarm >= 0,
        );
        if alarm >= 0 {
            unsafe { libc::close(alarm as i32) };
        }
    }
    let unprivileged = unsafe { libc::fork() };
    if unprivileged == 0 {
        unsafe {
            libc::setgid(65534);
            libc::setuid(65534);
            let mut ok = true;
            for id in [8u64 /* REALTIME_ALARM */, 9 /* BOOTTIME_ALARM */] {
                let fd = libc::syscall(libc::SYS_timerfd_create, id, 0u64) as isize;
                if fd != -1 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EPERM) {
                    ok = false;
                }
            }
            libc::_exit(if ok { 0 } else { 1 });
        }
    }
    if unprivileged > 0 {
        let mut status = 0;
        unsafe { libc::waitpid(unprivileged, &mut status, 0) };
        r.check(
            "an unprivileged caller is refused the alarm clocks with EPERM",
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        );
    }
    let fd = match timerfd_create(TimerfdClockId::Monotonic, TimerfdFlags::empty()) {
        Ok(fd) => {
            r.check("create hands back a descriptor", true);
            fd
        }
        Err(_) => {
            r.check("create hands back a descriptor", false);
            r.finish();
        }
    };

    // The read's own validation: fewer than eight bytes is EINVAL, and an
    // empty nonblocking timer is EAGAIN rather than a park.
    let mut four = [0u8; 4];
    r.check(
        "a 4-byte read answers EINVAL",
        read(&fd, &mut four) == Err(Errno::INVAL),
    );

    let nb = match timerfd_create(TimerfdClockId::Monotonic, TimerfdFlags::NONBLOCK) {
        Ok(fd) => {
            r.check("the nonblocking create succeeds", true);
            fd
        }
        Err(_) => {
            r.check("the nonblocking create succeeds", false);
            r.finish();
        }
    };
    let mut eight = [0u8; 8];
    r.check(
        "an empty nonblocking read answers EAGAIN",
        read(&nb, &mut eight) == Err(Errno::AGAIN),
    );

    // A disarmed timer gettimes as zeros throughout.
    match timerfd_gettime(&fd) {
        Ok(curr) => {
            r.check("gettime on a fresh timer succeeds", true);
            r.check(
                "a disarmed timer reports zeros",
                curr.it_value.tv_sec == 0
                    && curr.it_value.tv_nsec == 0
                    && curr.it_interval.tv_sec == 0,
            );
        }
        Err(_) => {
            r.check("gettime on a fresh timer succeeds", false);
            r.check("a disarmed timer reports zeros", false);
        }
    }

    // Arm 200ms, once. The remaining time is somewhere inside the span,
    // and the read after it passes hands back exactly one expiration.
    let arm = Itimerspec {
        it_interval: Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        it_value: Timespec {
            tv_sec: 0,
            tv_nsec: 50_000_000,
        },
    };
    match timerfd_settime(&fd, TimerfdTimerFlags::empty(), &arm) {
        Ok(old) => {
            r.check("settime arming 50ms succeeds", true);
            r.check(
                "the old setting of a fresh disarm is zeros",
                old.it_value.tv_sec == 0 && old.it_value.tv_nsec == 0,
            );
        }
        Err(_) => {
            r.check("settime arming 50ms succeeds", false);
            r.check("the old setting of a fresh disarm is zeros", false);
        }
    }
    match timerfd_gettime(&fd) {
        Ok(curr) => {
            r.check("gettime on the armed timer succeeds", true);
            r.check(
                "the remaining time is inside the armed span",
                // The arm is rounded *up* to the machine's tick - 250 Hz, so
                // 50 ms is 13 ticks and reads back as 52 - which is why the
                // bound carries one tick of slack rather than the bare span.
                // (The 200ms this used to arm was exactly 50 ticks, so the
                // rounding was invisible; the remeasurement caught it.)
                curr.it_value.tv_sec == 0
                    && curr.it_value.tv_nsec > 0
                    && curr.it_value.tv_nsec <= 60_000_000,
            );
        }
        Err(_) => {
            r.check("gettime on the armed timer succeeds", false);
            r.check("the remaining time is inside the armed span", false);
        }
    }

    // A gettime on something that is not a timer: EINVAL.
    let pipes = pipe_with(PipeFlags::empty());
    match &pipes {
        Ok(p) => {
            r.check("the pipe pair is made", true);
            let e = timerfd_gettime(&p.0).err();
            r.check("gettime on a pipe answers EINVAL", e == Some(Errno::INVAL));
        }
        Err(_) => {
            r.check("the pipe pair is made", false);
            r.check("gettime on a pipe answers EINVAL", false);
        }
    }

    // A budget: the timer fires 50ms after it was armed, and this only has to
    // be after that (`docs/notes/` §15.93).
    sleep_ms(80);
    let mut eight = [0u8; 8];
    let n = read(&fd, &mut eight);
    r.check("the one-shot's read takes 8 bytes", n == Ok(8));
    r.check(
        "the count is exactly one expiration",
        n == Ok(8) && u64::from_ne_bytes(eight) == 1,
    );
    // Spent: what is left of a fired one-shot is nothing.
    match timerfd_gettime(&fd) {
        Ok(curr) => {
            r.check("gettime after the read succeeds", true);
            r.check(
                "a spent one-shot reports zeros",
                curr.it_value.tv_sec == 0 && curr.it_value.tv_nsec == 0,
            );
        }
        Err(_) => {
            r.check("gettime after the read succeeds", false);
            r.check("a spent one-shot reports zeros", false);
        }
    }

    // An interval timer: the expirations pile up while nobody reads, and
    // the read takes the whole pile in one u64.
    let arm = Itimerspec {
        it_interval: Timespec {
            tv_sec: 0,
            tv_nsec: 10_000_000,
        },
        it_value: Timespec {
            tv_sec: 0,
            tv_nsec: 10_000_000,
        },
    };
    r.check(
        "settime arming the interval succeeds",
        timerfd_settime(&fd, TimerfdTimerFlags::empty(), &arm).is_ok(),
    );
    sleep_ms(40);
    let mut eight = [0u8; 8];
    let n = read(&fd, &mut eight);
    r.check("the interval read takes 8 bytes", n == Ok(8));
    let count = u64::from_ne_bytes(eight);
    r.check("the pile is several expirations", (2..=12).contains(&count));

    // The disarm: a zero it_value is the man page's own spelling, and the
    // gettime after it agrees.
    let disarm = Itimerspec {
        it_interval: Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        it_value: Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
    };
    r.check(
        "settime with a zero value disarms",
        timerfd_settime(&fd, TimerfdTimerFlags::empty(), &disarm).is_ok(),
    );
    match timerfd_gettime(&fd) {
        Ok(curr) => {
            r.check("gettime after the disarm succeeds", true);
            r.check(
                "the disarmed timer reports zeros",
                curr.it_value.tv_sec == 0
                    && curr.it_value.tv_nsec == 0
                    && curr.it_interval.tv_sec == 0,
            );
        }
        Err(_) => {
            r.check("gettime after the disarm succeeds", false);
            r.check("the disarmed timer reports zeros", false);
        }
    }

    // ---- epoll: the expiration reaches a *park*, not a later look --------
    //
    // A timerfd's readiness is the clock's own work: no task calls a wake for
    // it, so a park that watches one must re-ask at least once a tick - the
    // one-tick floor `poll(2)` has always kept under every timeout. Before the
    // floor existed (`docs/notes/` §3.13, item 125) a 150 ms timer was
    // answered by `epoll_wait` at its own 3000 ms timeout, which is what this
    // claim is the counterfactual against: it demands the *arrival* inside a
    // second, so a wait that only notices at the timeout fails.
    {
        let t = timerfd_create(TimerfdClockId::Monotonic, TimerfdFlags::empty());
        r.check(
            "a monotonic timerfd for the epoll wake claim exists",
            t.is_ok(),
        );
        if let Ok(t) = t {
            let ep = unsafe { libc::epoll_create1(0) };
            r.check("an epoll instance watches it", ep >= 0);
            let mut armed_ok = false;
            if ep >= 0 {
                let mut ev = Ev {
                    events: libc::EPOLLIN as u32,
                    data: 0x5eed_u64,
                };
                let added = unsafe {
                    libc::epoll_ctl(
                        ep,
                        libc::EPOLL_CTL_ADD,
                        t.as_raw_fd(),
                        &mut ev as *mut Ev as *mut libc::epoll_event,
                    )
                };
                r.check("the timerfd is in the interest list", added == 0);
                let its = Itimerspec {
                    it_interval: Timespec {
                        tv_sec: 0,
                        tv_nsec: 0,
                    },
                    it_value: Timespec {
                        tv_sec: 0,
                        tv_nsec: 100_000_000,
                    },
                };
                armed_ok = timerfd_settime(&t, TimerfdTimerFlags::empty(), &its).is_ok();
            }
            r.check("it is armed for 100 ms", armed_ok);
            if ep >= 0 && armed_ok {
                let mut out = [0u8; 16];
                let started = std::time::Instant::now();
                let got = unsafe {
                    libc::epoll_wait(ep, out.as_mut_ptr() as *mut libc::epoll_event, 1, 2000)
                };
                let waited = started.elapsed();
                r.check(
                    "the expiration wakes the park inside a second",
                    got == 1 && waited < std::time::Duration::from_millis(1000),
                );
                r.check(
                    "the report is EPOLLIN",
                    got == 1
                        && u32::from_ne_bytes([out[0], out[1], out[2], out[3]])
                            & (libc::EPOLLIN as u32)
                            != 0,
                );
            }
            if ep >= 0 {
                unsafe {
                    libc::close(ep);
                }
            }
        }
    }

    // === a settled clock moves a wall-clock absolute arm =====================
    // Measured on the host with `probe_timerfd_clock_was_set.c`: a +1 h jump
    // makes a five-second one-shot read **one** expiration, a +3 s jump makes
    // a one-second periodic arm read **three** coalesced ones, a -2 s set
    // pushes an absolute arm's remaining time out by two seconds, a
    // CANCEL_ON_SET arm's first read after the jump answers ECANCELED and the
    // second EAGAIN, and a relative arm does not move at all. The moves are
    // the guest's: a host run as an ordinary user is refused the clock.
    if !mpos_user_tests::host_run() {
        let wall = timerfd_create(TimerfdClockId::Realtime, TimerfdFlags::NONBLOCK);
        r.check(
            &format!("a realtime timerfd is created for the clock-set claims ({wall:?})"),
            wall.is_ok(),
        );
        if let Ok(wall) = wall {
            let none = Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            let final_base = wall_now();

            // 1. One-shot five seconds out; the clock jumps an hour ahead and
            // passes it. The jump coalesced nothing - a one-shot owes one.
            let restore = wall_now();
            let mut at = wall_now();
            shift_ms(&mut at, 5_000);
            let armed = timerfd_settime(
                &wall,
                TimerfdTimerFlags::ABSTIME,
                &Itimerspec {
                    it_interval: none,
                    it_value: wire(&at),
                },
            );
            let mut ahead = restore;
            shift_ms(&mut ahead, 3_600_000);
            let jumped = set_wall_clock(&ahead);
            let count = take_count(&wall);
            r.check(
                &format!(
                    "a +1h set makes a five-second one-shot read once \
                     (armed {armed:?}, set {jumped}, count {count:?})"
                ),
                armed.is_ok() && jumped == 0 && count == Ok(1),
            );
            let _ = set_wall_clock(&restore);

            // 2. Backward: four seconds out, the clock two seconds back, so
            // the remaining time is six - a wall instant does not move with
            // an uptime.
            let restore = wall_now();
            let mut at = wall_now();
            shift_ms(&mut at, 4_000);
            let armed = timerfd_settime(
                &wall,
                TimerfdTimerFlags::ABSTIME,
                &Itimerspec {
                    it_interval: none,
                    it_value: wire(&at),
                },
            );
            let mut back = restore;
            shift_ms(&mut back, -2_000);
            let jumped = set_wall_clock(&back);
            let left_ms = timerfd_gettime(&wall)
                .ok()
                .map(|cur| cur.it_value.tv_sec * 1000 + cur.it_value.tv_nsec / 1_000_000);
            r.check(
                &format!(
                    "a -2s set pushes a four-second absolute arm out to six \
                     (armed {armed:?}, set {jumped}, left {left_ms:?} ms)"
                ),
                armed.is_ok()
                    && jumped == 0
                    && left_ms.is_some_and(|ms| (5_500..=6_100).contains(&ms)),
            );
            let _ = set_wall_clock(&restore);

            // 3. A periodic one-second arm across +3 s: the three expirations
            // the jump coalesced, and the next one on the grid inside a second.
            let restore = wall_now();
            let mut at = wall_now();
            shift_ms(&mut at, 1_000);
            let armed = timerfd_settime(
                &wall,
                TimerfdTimerFlags::ABSTIME,
                &Itimerspec {
                    it_interval: Timespec {
                        tv_sec: 1,
                        tv_nsec: 0,
                    },
                    it_value: wire(&at),
                },
            );
            let mut small = restore;
            shift_ms(&mut small, 3_000);
            let jumped = set_wall_clock(&small);
            // The state machine's deadline is tick-rounded up, so the grid
            // instant the jump coalesced can be one tick in the future until
            // the tick counter reaches it; a few ticks make the count stable
            // (and Linux's ns grid gave the same three immediately).
            sleep_ms(20);
            let count = take_count(&wall);
            let next_ms = timerfd_gettime(&wall)
                .ok()
                .map(|cur| cur.it_value.tv_sec * 1000 + cur.it_value.tv_nsec / 1_000_000);
            r.check(
                &format!(
                    "a +3s set coalesces a one-second periodic arm's three expirations \
                     (armed {armed:?}, set {jumped}, count {count:?}, next {next_ms:?} ms)"
                ),
                armed.is_ok()
                    && jumped == 0
                    && count == Ok(3)
                    && next_ms.is_some_and(|ms| (900..=1_100).contains(&ms)),
            );
            let _ = set_wall_clock(&restore);

            // 4. CANCEL_ON_SET: the first read after the jump is ECANCELED,
            // the second EAGAIN - the cancellation is one read's.
            let restore = wall_now();
            let mut at = wall_now();
            shift_ms(&mut at, 5_000);
            let armed = timerfd_settime(
                &wall,
                TimerfdTimerFlags::ABSTIME | TimerfdTimerFlags::CANCEL_ON_SET,
                &Itimerspec {
                    it_interval: none,
                    it_value: wire(&at),
                },
            );
            let mut ahead = restore;
            shift_ms(&mut ahead, 3_600_000);
            let jumped = set_wall_clock(&ahead);
            let first = take_count(&wall);
            let second = take_count(&wall);
            r.check(
                &format!(
                    "a CANCEL_ON_SET arm answers ECANCELED once after a set \
                     (armed {armed:?}, set {jumped}, first {first:?}, second {second:?})"
                ),
                armed.is_ok()
                    && jumped == 0
                    && first == Err(Errno::CANCELED)
                    && second == Err(Errno::AGAIN),
            );
            let _ = set_wall_clock(&restore);

            // 5. A relative arm on the same clock does not move: it runs on
            // the monotonic clock whatever clock the descriptor names.
            let restore = wall_now();
            let armed = timerfd_settime(
                &wall,
                TimerfdTimerFlags::empty(),
                &Itimerspec {
                    it_interval: none,
                    it_value: Timespec {
                        tv_sec: 2,
                        tv_nsec: 0,
                    },
                },
            );
            let mut ahead = restore;
            shift_ms(&mut ahead, 3_600_000);
            let jumped = set_wall_clock(&ahead);
            let left_ms = timerfd_gettime(&wall)
                .ok()
                .map(|cur| cur.it_value.tv_sec * 1000 + cur.it_value.tv_nsec / 1_000_000);
            r.check(
                &format!(
                    "a relative arm is untouched by a +1h set \
                     (armed {armed:?}, set {jumped}, left {left_ms:?} ms)"
                ),
                armed.is_ok()
                    && jumped == 0
                    && left_ms.is_some_and(|ms| (1_800..=2_100).contains(&ms)),
            );
            let restored = set_wall_clock(&final_base);
            let after = wall_now();
            let drift = (after.tv_sec - final_base.tv_sec).abs();
            r.check(
                &format!(
                    "the clock is left where the claims found it (set {restored}, \
                     drift {drift}s)"
                ),
                restored == 0 && drift <= 1,
            );
        }
    }

    drop((pipes, nb, fd));
    let _ = AtFlags::empty();
    let _ = CWD;
    r.finish()
}
