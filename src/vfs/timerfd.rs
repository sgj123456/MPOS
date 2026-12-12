//! `timerfd(2)`: a timer that reports its expirations through a descriptor.
//!
//! `setitimer` reports a timer through a signal; `timerfd` reports it
//! through a `read`. That is the whole of the difference and the whole of
//! the point: a program whose main loop is already a poll - a shell, a
//! daemon, `nlplug-findfs` - can wait for *time itself* in the same wait
//! that watches its pipes and its sockets, and systemd's "timer unit" is
//! built on nothing else.
//!
//! The state machine is deliberately plain: one absolute tick deadline, one
//! interval, one count of expirations no one has read yet. `read` takes
//! the count; `poll` says readable when there is one; `timerfd_gettime`
//! reports what is left of the current span and the interval between them.
//! All of it works in *ticks* - the one clock the machine keeps - and the
//! conversions from and to `struct timespec` are pure functions beside it,
//! so the whole module runs on the host under `cargo test`.
//!
//! The one exotic corner is `TFD_TIMER_CANCEL_ON_SET`: a realtime absolute
//! timer that wants to be told, by way of its read failing `ECANCELED`,
//! that somebody set the clock underneath it. Timer instances register
//! themselves here in a weak list, and the `clock_settime` handler walks
//! it; a timer nobody holds a descriptor to drops out of the list on the
//! next walk without anybody's help. The cancellation is **one read's**:
//! measured on the host (the `probe_timerfd_clock_was_set.c` probe), the
//! first read after a set answers `ECANCELED` and the next one `EAGAIN`.
//!
//! A wall-clock **absolute** arm is re-derived when the clock is set, which
//! is the other half of the same walk: the state keeps the boot anchor the
//! deadline was converted against (`wall_anchor`), so the tick it holds maps
//! to one wall instant under that anchor, and the walk re-derives it under
//! the new one - a backward set pushes the deadline out, a forward one past
//! it coalesces the expirations the state machine counts. A **relative**
//! arm keeps no anchor and is untouched, which is Linux's rule: it runs on
//! the monotonic clock whatever clock was named at creation.
//!
//! Blocking reads park the way every other wait in this kernel parks: one
//! tick of sleep between looks, the same loop `poll` runs. The timer is
//! the clock's own work, so no arrival can slip past a look - the next
//! tick is the latest an expiration is noticed by.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

use crate::sync::spin::RefLock;

use super::{Ino, Inode, Metadata, NodeKind, Ready, VfsError, VfsResult};

// ---------------------------------------------------------------------------
// The ABI: flags, clockids, and the itimerspec layout
// ---------------------------------------------------------------------------

/// `TFD_CLOEXEC`: the descriptor must not survive the next `execve`. The
/// value is `O_CLOEXEC`, as the header spells it.
pub const TFD_CLOEXEC: usize = 0o200_0000;
/// `TFD_NONBLOCK`: an empty read answers `EAGAIN` instead of parking.
/// The value is `O_NONBLOCK`, as the header spells it.
pub const TFD_NONBLOCK: usize = 0x800;
/// `TFD_TIMER_ABSTIME`: the value names a point on the clock, not a span
/// from now.
pub const TFD_TIMER_ABSTIME: usize = 0x1;
/// `TFD_TIMER_CANCEL_ON_SET`: only meaningful beside `TFD_TIMER_ABSTIME`
/// on a realtime clock - a realtime absolute timer that wants its read to
/// report `ECANCELED` after the clock was set.
pub const TFD_TIMER_CANCEL_ON_SET: usize = 0x2;

/// `struct itimerspec` of the x86_64 ABI: 32 bytes, `it_interval` first
/// and `it_value` second - the reverse of `struct itimerval`, which is
/// exactly the kind of thing a wait here would hand back wrong if the
/// order were guessed at rather than pinned.
pub const ITIMERSPEC_SIZE: usize = 32;
/// Where `it_value` sits inside a `struct itimerspec`.
pub const ITIMERSPEC_VALUE: usize = 16;

/// The clockids `timerfd_create` accepts, in Linux's numbering. The ALARM
/// pair want `CAP_WAKE_ALARM` on Linux; the create handler takes that guard
/// now (an unprivileged caller is `EPERM`, measured on the host), and the
/// alarm clocks behave as their base clocks do - there is no suspend for an
/// alarm to reach through.
pub const CLOCK_REALTIME: usize = 0;
pub const CLOCK_MONOTONIC: usize = 1;
pub const CLOCK_BOOTTIME: usize = 7;
pub const CLOCK_REALTIME_ALARM: usize = 8;
pub const CLOCK_BOOTTIME_ALARM: usize = 9;

/// Whether `clockid` is one a timerfd may keep - the man page's five, and
/// the clocks whose progress the machine can actually name. Anything else
/// is `EINVAL`.
/// The machine's tick rate, for the `timespec` conversion - and, on the host
/// build, the harness's stand-in (100 Hz, so a test's arithmetic is readable).
fn tick_hz() -> u64 {
    #[cfg(target_os = "none")]
    {
        crate::hal::TICK_HZ as u64
    }
    #[cfg(not(target_os = "none"))]
    {
        100
    }
}

pub fn clock_ok(clockid: usize) -> bool {
    matches!(
        clockid,
        CLOCK_REALTIME
            | CLOCK_MONOTONIC
            | CLOCK_BOOTTIME
            | CLOCK_REALTIME_ALARM
            | CLOCK_BOOTTIME_ALARM
    )
}

// ---------------------------------------------------------------------------
// The tick <-> timespec conversions, pure over the clock's frequency
// ---------------------------------------------------------------------------

/// The tick span a `struct timespec` names. A timeout is a lower bound on
/// the wait, so the sub-tick remainder rounds *up* - one nanosecond asked
/// for is one tick owed - and the nanosecond field is validated the way
/// every timespec-carrying call validates it.
pub fn ticks_of_timespec(sec: u64, nsec: u64, hz: u64) -> Result<u64, isize> {
    if nsec >= 1_000_000_000 {
        return Err(crate::err::EINVAL);
    }
    // Saturation is the shape of an honest timer: a caller that named more
    // nanoseconds than a tick count can hold asked for a very long wait,
    // and clamping to "the longest this machine can mean" beats wrapping
    // into the past. The sub-second field rounds up - a timeout is a
    // lower bound on the wait.
    Ok(sec
        .saturating_mul(hz)
        .saturating_add(nsec.saturating_mul(hz).div_ceil(1_000_000_000)))
}

/// The `struct timespec` a tick span names, for `timerfd_gettime`'s answer
/// and for the old-value report `timerfd_settime` owes. Whole ticks are
/// seconds; the remainder is nanoseconds, truncating - the caller's
/// question is "how long is left", not "how long until the next whole
/// second".
pub fn timespec_of_ticks(ticks: u64, hz: u64) -> (u64, u64) {
    (ticks / hz, ticks % hz * 1_000_000_000 / hz)
}

// ---------------------------------------------------------------------------
// The timer itself
// ---------------------------------------------------------------------------

/// What a timer is holding: the deadline of its next expiration, the span
/// between expirations, and the expirations no read has taken yet.
#[derive(Clone, Copy)]
struct TimerState {
    /// The absolute tick of the next expiration, or `None` when disarmed.
    deadline: Option<u64>,
    /// Ticks between expirations; zero is the one-shot spelling.
    interval: u64,
    /// Expirations since the last arm or the last read, saturating as
    /// Linux's counter does.
    expirations: u64,
    /// A `TFD_TIMER_CANCEL_ON_SET` arm was cleared by a clock set: the next read
    /// reports `ECANCELED`, and that read consumes the cancellation.
    canceled: bool,
    /// The last arm asked to be told about clock sets.
    cancel_on_set: bool,
    /// The boot epoch in **nanoseconds** `deadline` was converted against, when
    /// the arm was **absolute on a wall clock**; `None` for a relative arm, a
    /// monotonic clock, or a disarm. The tick deadline is a reading under
    /// this anchor, so a settled clock re-derives it from the same instant
    /// (`clock_was_set`) - and because periodic expirations advance the tick
    /// by whole intervals, the anchor mapping survives them without
    /// per-expiry bookkeeping.
    wall_anchor: Option<u64>,
    /// The *word* the last arm was asked with - `TFD_TIMER_ABSTIME` and
    /// `TFD_TIMER_CANCEL_ON_SET` as the caller spelled them, which is what
    /// `/proc/<pid>/fdinfo`'s `settime flags:` line reports. Kept as the word
    /// rather than as booleans because the field is a word: a reader compares
    /// the printed number against the flags it passed and against the header's
    /// constants, and two round-trips through `bool` would be a second spelling
    /// of it. Measured on Linux 7.2.14 (the pertype.c probe): a
    /// plain arm answers `settime flags: 00`, an `ABSTIME` one `01`.
    settime_flags: usize,
}

/// One timerfd: an anonymous inode holding one timer.
pub struct TimerFd {
    ino: Ino,
    clockid: usize,
    /// `TFD_NONBLOCK`, as recorded at creation. Kept here because the
    /// empty-read refusal belongs to the timer's own contract; the
    /// descriptor's status word is set to match, so a `fcntl` caller reads
    /// back what it does.
    nonblock: core::sync::atomic::AtomicBool,
    state: RefLock<TimerState>,
}

impl TimerFd {
    /// A disarmed timer on `clockid`. The clock is checked by the caller -
    /// the syscall layer answers `EINVAL` before a descriptor exists.
    pub fn new(ino: Ino, clockid: usize, nonblock: bool) -> Arc<TimerFd> {
        let timer = Arc::new(TimerFd {
            ino,
            clockid,
            nonblock: core::sync::atomic::AtomicBool::new(nonblock),
            state: RefLock::new(TimerState {
                deadline: None,
                interval: 0,
                expirations: 0,
                canceled: false,
                cancel_on_set: false,
                wall_anchor: None,
                settime_flags: 0,
            }),
        });
        register(timer.clone());
        timer
    }

    /// The clock this timer keeps, as the caller named it at creation.
    pub fn clockid(&self) -> usize {
        self.clockid
    }

    /// Whether the empty read is an `EAGAIN` rather than a park.
    pub fn nonblocking(&self) -> bool {
        self.nonblock.load(core::sync::atomic::Ordering::Relaxed)
    }

    /// Count the expirations `now` has brought. Idempotent and safe to
    /// call from a readiness look: the count is a fact about the clock,
    /// and computing it twice counts it once.
    pub fn advance(&self, now: u64) {
        crate::sync::irq::with(|cs| {
            expire_up_to(&mut self.state.borrow(cs).borrow_mut(), now);
        });
    }

    /// Arm the timer: `deadline` is the absolute tick of the first
    /// expiration and `interval` the tick span between the ones after it -
    /// or `None` for the disarm a zero `it_value` asks for. Answers the
    /// setting in force before the call, as `(remaining, interval)`, for
    /// `timerfd_settime`'s `old_value` report; `None` is a timer that was
    /// disarmed. An expiration that came due and was never read reports
    /// zero remaining - the timer has fired, and there is nothing left to
    /// wait for.
    ///
    /// The expiration count starts over: the man page is explicit that the
    /// count a read returns is "since the settings were last modified ...
    /// or since the last successful read", and an arm is that
    /// modification.
    pub fn set(
        &self,
        now: u64,
        deadline: Option<u64>,
        wall_anchor: Option<u64>,
        interval: u64,
        cancel_on_set: bool,
        settime_flags: usize,
    ) -> Option<(u64, u64)> {
        crate::sync::irq::with(|cs| {
            let mut state = self.state.borrow(cs).borrow_mut();
            // The old setting is reported as `timerfd_gettime` would have
            // answered at the same instant, fired deadlines included.
            expire_up_to(&mut state, now);
            let old = match state.deadline {
                Some(at) => Some((at.saturating_sub(now), state.interval)),
                None if state.expirations > 0 => Some((0, state.interval)),
                None => None,
            };
            state.deadline = deadline;
            // Only an armed **absolute wall** arm carries the anchor its
            // deadline is a reading under; a disarm clears it, so the
            // clock-set walk has nothing to re-derive.
            state.wall_anchor = deadline.and(wall_anchor);
            state.interval = interval;
            state.expirations = 0;
            state.canceled = false;
            state.cancel_on_set = cancel_on_set;
            state.settime_flags = settime_flags;
            old
        })
    }

    /// `timerfd_gettime`'s answer: what is left of the span to the next
    /// expiration and the interval between them, or `None` for a disarmed
    /// timer. A one-shot that has fired and not been read is *expired*,
    /// not disarmed: its remaining time is zero, which is what the caller
    /// is asking about.
    pub fn snapshot(&self, now: u64) -> Option<(u64, u64)> {
        crate::sync::irq::with(|cs| {
            let mut state = self.state.borrow(cs).borrow_mut();
            expire_up_to(&mut state, now);
            match state.deadline {
                Some(at) => Some((at.saturating_sub(now), state.interval)),
                None if state.expirations > 0 => Some((0, state.interval)),
                None => None,
            }
        })
    }

    /// The read: the expirations since the last one, taken away with the
    /// taking. `Err(VfsError::Again)` is "none yet"; a canceled
    /// `CANCEL_ON_SET` timer reports the cancellation **once** - measured on
    /// the host (the `probe_timerfd_clock_was_set.c` probe): the first read
    /// answers `ECANCELED`, the second `EAGAIN`, because the cancellation
    /// read leaves the timer disarmed and `timerfd_canceled` consumes the
    /// flag.
    pub fn take_expirations(&self, now: u64) -> Result<u64, VfsError> {
        crate::sync::irq::with(|cs| {
            let mut state = self.state.borrow(cs).borrow_mut();
            if core::mem::take(&mut state.canceled) {
                return Err(VfsError::Canceled);
            }
            expire_up_to(&mut state, now);
            if state.expirations == 0 {
                return Err(VfsError::Again);
            }
            Ok(core::mem::take(&mut state.expirations))
        })
    }

    /// The expirations a read would report right now, without taking them -
    /// what `/proc/<pid>/fdinfo`'s `ticks:` line shows.
    ///
    /// Linux's `ticks` is `ctx->ticks`, the count a `read(2)` will hand over
    /// and zero, so reading the line does not consume anything: this counts the
    /// due expirations into a scratch copy of the state rather than calling
    /// [`Self::take_expirations`], which would eat the very number it reported.
    fn expiration_count(&self, now: u64) -> u64 {
        crate::sync::irq::with(|cs| {
            let mut state = *self.state.borrow(cs).borrow();
            expire_up_to(&mut state, now);
            state.expirations
        })
    }

    /// Whether a read would answer something right now - `poll`'s
    /// question, and a cancellation counts as an answer.
    pub fn pending(&self, now: u64) -> bool {
        crate::sync::irq::with(|cs| {
            let mut state = self.state.borrow(cs).borrow_mut();
            expire_up_to(&mut state, now);
            state.expirations > 0 || state.canceled
        })
    }
}

/// Count the expirations `now` has brought past a state's deadline, moving
/// the deadline along as they are counted. A one-shot leaves the deadline
/// unset after firing - the expirations it counted are waiting for a read,
/// and the timer itself is spent.
fn expire_up_to(state: &mut TimerState, now: u64) {
    let Some(deadline) = state.deadline else {
        return;
    };
    if now < deadline {
        return;
    }
    if state.interval == 0 {
        state.expirations = state.expirations.saturating_add(1);
        state.deadline = None;
        return;
    }
    // A span timer: the expiration at the deadline, plus one for every
    // whole interval since. The count is a division rather than a loop
    // because an interval of one tick with a caller asleep for a day is
    // 8.64 million iterations of nothing; every term saturates so a clock
    // far past the wrap of the count still leaves a future deadline.
    let due = now - deadline;
    let periods = due / state.interval;
    state.expirations = state.expirations.saturating_add(periods).saturating_add(1);
    let next = deadline.saturating_add(periods.saturating_add(1).saturating_mul(state.interval));
    state.deadline = Some(next);
}

// ---------------------------------------------------------------------------
// The clock-set registry: CANCEL_ON_SET's audience
// ---------------------------------------------------------------------------

/// Every timer that exists, weakly: a timer drops out when its last
/// descriptor goes, and the walk prunes the tombstones.
static TIMERS: RefLock<Vec<Weak<TimerFd>>> = RefLock::new(Vec::new());

fn register(timer: Arc<TimerFd>) {
    crate::sync::irq::with(|cs| {
        let mut timers = TIMERS.borrow(cs).borrow_mut();
        if timers.len() >= 1024 {
            // A bound, not a policy: pruning the dead first keeps a
            // long-lived machine's list from growing without end, and a
            // thousand live timers is a machine doing something else.
            timers.retain(|weak| weak.strong_count() > 0);
        }
        timers.push(Arc::downgrade(&timer));
    });
}

/// The boot epoch in **nanoseconds** a wall reading is measured against - the
/// anchor an absolute wall arm converted its deadline under.
#[cfg(target_os = "none")]
fn wall_anchor() -> u64 {
    crate::hal::boot_epoch_nanos()
}

/// The host has no boot epoch: a host test that moves this clock would name
/// both anchors itself, and zero is the same stand-in [`now_ticks`] uses.
#[cfg(not(target_os = "none"))]
fn wall_anchor() -> u64 {
    0
}

/// The `clock_settime` hook: a discontinuous change to the real-time clock
/// moves every **absolute wall-clock** timer's deadline to the instant it
/// named under the new anchor, and cancels every realtime absolute timer
/// that asked to be told.
///
/// The first half is Linux's realtime hrtimer base, measured on the host
/// (the `probe_timerfd_clock_was_set.c` probe): a 10 s absolute arm read
/// ~15 s after a -5 s set, a 1 s periodic arm read 3 coalesced expirations
/// after a +3 s set, and a one-shot read 1 after a +1 h set. The walk
/// re-derives from the **anchor the deadline was converted against**
/// (`wall_anchor`), not from a stored instant, so a period the state
/// machine advanced keeps its grid position across a later set. Relative
/// arms carry no anchor and are untouched (they run on the monotonic clock),
/// and the monotonic and boottime clocks are untouched outright, which is
/// the point of their names.
///
/// The cancellation is the second half and the same walk: a realtime
/// absolute timer holding `TFD_TIMER_CANCEL_ON_SET` drops its deadline and
/// the count, and its **next** read answers `ECANCELED` (measured: the
/// read after that is `EAGAIN`).
pub fn clock_was_set() {
    clock_was_set_to(wall_anchor());
}

/// The walk above with the **new anchor named by the caller**: the machine
/// passes the nanosecond anchor `hal::boot_epoch_nanos()` now reads, and a
/// host test passes the two anchors directly (the host has no boot epoch to
/// read).
fn clock_was_set_to(anchor: u64) {
    let hz = tick_hz();
    let nanos_per_tick = 1_000_000_000 / hz.max(1);
    crate::sync::irq::with(|cs| {
        let mut timers = TIMERS.borrow(cs).borrow_mut();
        // The dead go first: a timer nobody holds a descriptor to cannot
        // be told anything, and its tombstone is only in the way.
        timers.retain(|weak| weak.strong_count() > 0);
        for weak in timers.iter() {
            let Some(timer) = weak.upgrade() else {
                continue;
            };
            let is_realtime = matches!(timer.clockid(), CLOCK_REALTIME | CLOCK_REALTIME_ALARM);
            let mut state = timer.state.borrow(cs).borrow_mut();
            if is_realtime && state.cancel_on_set && state.deadline.is_some() {
                state.deadline = None;
                state.wall_anchor = None;
                state.expirations = 0;
                state.canceled = true;
                continue;
            }
            if let (Some(deadline), Some(old_anchor_ns)) = (state.deadline, state.wall_anchor) {
                // The wall instant the tick names under the anchor it was
                // armed against, then the tick under the new anchor: the
                // deadline stays the same reading of a moved clock.
                let instant_ns =
                    old_anchor_ns.saturating_add(deadline.saturating_mul(nanos_per_tick));
                state.deadline = Some(mpos_abi::wall_instant_ticks(instant_ns, anchor, hz));
                state.wall_anchor = Some(anchor);
            }
        }
    });
}

// ---------------------------------------------------------------------------
// The Inode: what descriptors see
// ---------------------------------------------------------------------------

/// Where "now" comes from. On the machine it is the tick counter - the one
/// clock there is; on the host there is no clock, and the tests that need
/// time to pass say which `now` they mean instead.
#[cfg(target_os = "none")]
fn now_ticks() -> u64 {
    crate::hal::ticks()
}

#[cfg(not(target_os = "none"))]
fn now_ticks() -> u64 {
    0
}

impl Inode for TimerFd {
    /// A timer has no position: `lseek(2)` on one is `ESPIPE`.
    fn seekable(&self) -> bool {
        false
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: 0x8000_0000 + self.ino,
            kind: NodeKind::Anon { mode: 0o600 },
            size: 0,
        }
    }

    /// Linux's name for the descriptor in `/proc/<pid>/fd` (measured,
    /// `docs/notes/probes/probe_anon_fd_stat.c`).
    fn fd_name(&self) -> Option<alloc::string::String> {
        Some(alloc::string::String::from("anon_inode:[timerfd]"))
    }

    /// The `timerfd` block Linux's `show_fdinfo` adds: the clock, the ticks
    /// waiting to be read, the last arm's flag word, and the two `timespec`s.
    ///
    /// Measured whole on Linux 7.2.14 (the pertype.c probe):
    ///
    /// ```text
    /// clockid: 1
    /// ticks: 0
    /// settime flags: 00
    /// it_value: (9, 999987917)
    /// it_interval: (0, 0)
    /// ```
    ///
    /// Four things that shape the code below. `clockid` and `ticks` are
    /// **decimal** and the flags word is **two hex digits** - the radixes are
    /// per line, and a `{:x}` where Linux has `{}` prints `a` for ten where the
    /// caller expects `10`. `it_value` is the time **remaining**, not the
    /// absolute deadline (measured: a 10-second arm answers `(9, 999987917)`
    /// moments later, not the clock's reading), which is the same number
    /// `timerfd_gettime` reports - so it is [`TimerFd::snapshot`] and not the
    /// stored deadline, and a signal or a read that moves the remaining span
    /// moves this line with it. And a disarmed timer answers `(0, 0)` for both
    /// timespecs, so the `None` from `snapshot` becomes zeros here.
    ///
    /// The tick-to-timespec conversion is
    /// [`timespec_of_ticks`] - the same one `timerfd_gettime` writes its struct
    /// with, so the two doors cannot disagree about a timer's clock.
    ///
    /// On the host build there is no tick counter to ask, so `now` is zero
    /// there and the *remaining* span is the whole stored deadline. That is a
    /// property of the host harness (it has no clock and no tasks) rather than
    /// of the file, and no host test reads this line's `it_value` as a duration;
    /// the machine's own pin (`t-fdinfo`) checks it against `timerfd_gettime`
    /// instead.
    fn fdinfo_lines(&self) -> Option<alloc::string::String> {
        let hz = tick_hz();
        let now = now_ticks();
        let (remaining, interval) = self.snapshot(now).unwrap_or((0, 0));
        let (rsec, rnsec) = timespec_of_ticks(remaining, hz);
        let (isec, insec) = timespec_of_ticks(interval, hz);
        let flags = crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().settime_flags);
        Some(alloc::format!(
            "clockid: {}\nticks: {}\nsettime flags: {:02x}\nit_value: ({}, {})\nit_interval: ({}, {})\n",
            self.clockid,
            self.expiration_count(now),
            flags,
            rsec,
            rnsec,
            isec,
            insec
        ))
    }

    /// `poll`'s answer: readable when expirations are waiting or a
    /// cancellation is, never writable - nothing writes to a timer, and a
    /// writable answer would invite a caller to try.
    fn poll_ready(&self) -> Ready {
        Ready {
            read: self.pending(now_ticks()),
            write: false,
        }
    }

    /// The read: the number of expirations since the last one, as a
    /// little-endian `u64`. Fewer than 8 bytes is `EINVAL`, the man page's
    /// own refusal; none yet is a park - or `EAGAIN` when the caller made
    /// the descriptor nonblocking; a canceled `CANCEL_ON_SET` timer
    /// answers its cancellation.
    fn read_at(&self, _offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        if buf.len() < 8 {
            return Err(VfsError::Invalid);
        }
        loop {
            match self.take_expirations(now_ticks()) {
                Ok(count) => {
                    buf[..8].copy_from_slice(&count.to_ne_bytes());
                    return Ok(8);
                }
                Err(VfsError::Canceled) => return Err(VfsError::Canceled),
                Err(VfsError::Again) => {
                    if self.nonblocking() {
                        return Err(VfsError::Again);
                    }
                    self.wait_for_expiry();
                }
                Err(_) => return Err(VfsError::Invalid),
            }
        }
    }

    fn write_at(&self, _offset: u64, _buf: &[u8]) -> VfsResult<usize> {
        // Nobody writes to a timer: the arm is `timerfd_settime`, and a
        // write that pretended to land would make a caller believe it had
        // changed something. Linux refuses with EINVAL; so does this.
        Err(VfsError::Invalid)
    }

    fn as_timerfd(&self) -> Option<&TimerFd> {
        Some(self)
    }

    /// The clock brings this readiness; no other task calls a wake for it.
    fn ready_without_waker(&self) -> bool {
        true
    }
}

impl TimerFd {
    /// Park until the clock brings the next expiration. One tick of sleep
    /// per look, the same wait `poll` runs - the timer's arrival is the
    /// clock's own work, so the next look is at most a tick too late.
    #[cfg(target_os = "none")]
    fn wait_for_expiry(&self) {
        crate::sched::sleep_ticks(1);
    }

    #[cfg(not(target_os = "none"))]
    fn wait_for_expiry(&self) {
        panic!("blocking on a timerfd needs the kernel scheduler; call advance() in tests");
    }
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::{
        CLOCK_BOOTTIME, CLOCK_BOOTTIME_ALARM, CLOCK_MONOTONIC, CLOCK_REALTIME,
        CLOCK_REALTIME_ALARM, ITIMERSPEC_SIZE, ITIMERSPEC_VALUE, TFD_CLOEXEC, TFD_NONBLOCK,
        TFD_TIMER_ABSTIME, TFD_TIMER_CANCEL_ON_SET, TimerFd, clock_ok, clock_was_set_to,
        ticks_of_timespec, timespec_of_ticks,
    };
    use crate::err;
    use crate::vfs::{Inode, VfsError};

    /// The flags, clockids and layout are the ABI, pinned against the
    /// headers: `TFD_NONBLOCK`/`TFD_CLOEXEC` are the O_ flags under other
    /// names, and `struct itimerspec` is interval-first - the reverse of
    /// `struct itimerval`, and the one thing a guess would get wrong.
    #[test]
    fn tfd_flags_clocks_and_layout_match_the_headers() {
        assert_eq!(TFD_NONBLOCK, 0x800);
        assert_eq!(TFD_CLOEXEC, 0o200_0000);
        assert_eq!(TFD_TIMER_ABSTIME, 0x1);
        assert_eq!(TFD_TIMER_CANCEL_ON_SET, 0x2);
        assert_eq!(CLOCK_REALTIME, 0);
        assert_eq!(CLOCK_MONOTONIC, 1);
        assert_eq!(CLOCK_BOOTTIME, 7);
        assert_eq!(CLOCK_REALTIME_ALARM, 8);
        assert_eq!(CLOCK_BOOTTIME_ALARM, 9);
        assert_eq!(ITIMERSPEC_SIZE, 32);
        assert_eq!(ITIMERSPEC_VALUE, 16);
        // The man page's five clocks, and nothing else.
        for clockid in [
            CLOCK_REALTIME,
            CLOCK_MONOTONIC,
            CLOCK_BOOTTIME,
            CLOCK_REALTIME_ALARM,
            CLOCK_BOOTTIME_ALARM,
        ] {
            assert!(clock_ok(clockid));
        }
        assert!(!clock_ok(2)); // CLOCK_PROCESS_CPUTIME_ID: no CPU accounting
        assert!(!clock_ok(10));
        assert!(!clock_ok(usize::MAX));
    }

    /// The timespec<->tick conversions: validation as every timespec
    /// carrier validates, sub-tick timeouts rounded up, and a back
    /// conversion that truncates rather than rounding into a later answer.
    #[test]
    fn timespec_conversions_validate_and_round_up() {
        const HZ: u64 = 100;
        // A nanosecond is a whole tick: a timeout is a lower bound.
        assert_eq!(ticks_of_timespec(0, 1, HZ), Ok(1));
        assert_eq!(ticks_of_timespec(0, 0, HZ), Ok(0));
        assert_eq!(ticks_of_timespec(1, 0, HZ), Ok(100));
        // 1.5 seconds at 100Hz: 150 ticks exactly.
        assert_eq!(ticks_of_timespec(1, 500_000_000, HZ), Ok(150));
        assert_eq!(ticks_of_timespec(0, 999_999_999, HZ), Ok(100));
        // The one field every carrier validates.
        assert_eq!(ticks_of_timespec(0, 1_000_000_000, HZ), Err(err::EINVAL));
        // Saturation, never wrap: more seconds than ticks exist.
        assert_eq!(ticks_of_timespec(u64::MAX, 0, HZ), Ok(u64::MAX));

        // Back the other way: whole ticks are seconds, the rest is
        // nanoseconds, truncating.
        assert_eq!(timespec_of_ticks(0, HZ), (0, 0));
        assert_eq!(timespec_of_ticks(150, HZ), (1, 500_000_000));
        assert_eq!(timespec_of_ticks(99, HZ), (0, 990_000_000));
    }

    /// The `timerfd` block is Linux's measured lines, in Linux's radixes.
    ///
    /// Measured on Linux 7.2.14 (the pertype.c probe): a disarmed
    /// timer on `CLOCK_MONOTONIC` answered `clockid: 1`, `ticks: 0`,
    /// `settime flags: 00`, `it_value: (0, 0)`, `it_interval: (0, 0)`; an armed
    /// one read back the time **remaining** in `it_value` (a 100 s arm answered
    /// `(99, 999987917)` moments later) and the span in `it_interval`; and an
    /// `ABSTIME` arm answered `settime flags: 01`.
    ///
    /// The host build's clock is a 100 Hz stand-in with `now` pinned to zero
    /// ([`now_ticks`]), so the numbers below are the harness's own - which is
    /// what makes this a test of the *rendering*. The machine pins the values
    /// against `timerfd_gettime` in `t-fdinfo`.
    #[test]
    fn the_timerfd_block_is_linuxs_measured_lines() {
        let disarmed = TimerFd::new(1, CLOCK_MONOTONIC, false);
        assert_eq!(
            disarmed.fdinfo_lines().unwrap(),
            "clockid: 1\nticks: 0\nsettime flags: 00\nit_value: (0, 0)\nit_interval: (0, 0)\n"
        );

        // 100 s and a 5.5 s interval at the harness's 100 Hz.
        let armed = TimerFd::new(2, CLOCK_MONOTONIC, false);
        armed.set(0, Some(100 * 100), None, 550, false, 0);
        assert_eq!(
            armed.fdinfo_lines().unwrap(),
            "clockid: 1\nticks: 0\nsettime flags: 00\nit_value: (100, 0)\nit_interval: (5, 500000000)\n"
        );

        // An ABSTIME arm reports the word it was asked with: the field is the
        // caller's flags, not a boolean this renderer reassembles.
        let absolute = TimerFd::new(3, CLOCK_MONOTONIC, false);
        absolute.set(0, Some(50 * 100), None, 0, false, TFD_TIMER_ABSTIME);
        assert!(
            absolute
                .fdinfo_lines()
                .unwrap()
                .contains("settime flags: 01\n"),
            "an ABSTIME arm reports 01"
        );
    }

    /// A one-shot: nothing before the deadline, one expiration after it,
    /// the read takes it, and the read after that finds none.
    #[test]
    fn a_one_shot_counts_once_and_the_read_takes_it() {
        let fd = TimerFd::new(1, CLOCK_MONOTONIC, false);
        fd.set(0, Some(10), None, 0, false, 0);

        assert_eq!(fd.take_expirations(9), Err(VfsError::Again));
        assert!(!fd.pending(9));
        // Fired and not yet read: expired, not disarmed - the difference
        // `timerfd_gettime`'s zero remaining is answering.
        fd.advance(20);
        assert_eq!(fd.snapshot(20), Some((0, 0)));
        assert_eq!(fd.take_expirations(10), Ok(1), "the deadline is inclusive");
        assert_eq!(
            fd.take_expirations(10),
            Err(VfsError::Again),
            "taken is taken"
        );

        // The read spent it: what is left of a spent one-shot is nothing,
        // and `timerfd_gettime` answers a disarmed timer with zeros.
        assert_eq!(fd.snapshot(10), None);
    }

    /// An interval timer: expirations accumulate while nobody reads, the
    /// deadline walks forward, and a read takes the whole pile.
    #[test]
    fn an_interval_timer_counts_while_nobody_reads() {
        let fd = TimerFd::new(2, CLOCK_MONOTONIC, false);
        fd.set(0, Some(10), None, 5, false, 0);

        assert_eq!(fd.take_expirations(10), Ok(1));
        // Asleep for a while: 10, 15, 20 and 25 have all passed by 27.
        assert_eq!(fd.take_expirations(27), Ok(3));
        // And the next expiration is the interval away from the last one.
        assert_eq!(fd.snapshot(27), Some((3, 5)));
    }

    /// The man page's saturation: a clock carried to the very top of the
    /// tick count with a one-tick interval owes "the most there can be",
    /// and the answer stops there rather than wrapping into a small
    /// number.
    #[test]
    fn an_expiry_count_saturates_rather_than_wrapping() {
        let fd = TimerFd::new(3, CLOCK_MONOTONIC, false);
        fd.set(0, Some(0), None, 1, false, 0);
        fd.advance(u64::MAX);
        assert_eq!(fd.take_expirations(u64::MAX), Ok(u64::MAX));
    }

    /// A zero `it_value` disarms - the man page's spelling - and
    /// `timerfd_settime` reports the old setting on the way out, rounded
    /// up to the tick that is still owed.
    #[test]
    fn a_zero_value_disarms_and_reports_the_old_setting() {
        let fd = TimerFd::new(4, CLOCK_MONOTONIC, false);
        fd.set(0, Some(100), None, 10, false, 0);
        assert_eq!(fd.set(50, None, None, 0, false, 0), Some((50, 10)));
        assert_eq!(fd.snapshot(50), None, "disarmed is nothing left");
        assert_eq!(fd.take_expirations(1000), Err(VfsError::Again));

        // Disarming also clears what had expired unread, matching the
        // "since the settings were last modified" wording; the old
        // setting reports the fired one-shot as spent - zero left.
        fd.set(0, Some(10), None, 0, false, 0);
        fd.advance(20);
        let old = fd.set(20, None, None, 0, false, 0);
        assert_eq!(old, Some((0, 0)));
        assert_eq!(fd.take_expirations(20), Err(VfsError::Again));
    }

    /// `TFD_TIMER_CANCEL_ON_SET`: setting the clock cancels a realtime
    /// absolute timer that asked to know, and only those - monotonic
    /// timers are not on the clock that changed, and a realtime timer
    /// without the flag has nothing to be told.
    #[test]
    fn a_clock_set_cancels_only_the_timers_that_asked() {
        // The registry this walks is the machine's one list, so a test that
        // moves the clock takes the scheduler's test lock: a second test's
        // walk must not see this one's timers mid-expectation.
        let _held = crate::sched::test_lock::take();
        let canceled = TimerFd::new(5, CLOCK_REALTIME, false);
        canceled.set(0, Some(100), None, 0, true, 0);

        let uncanceled = TimerFd::new(6, CLOCK_REALTIME, false);
        uncanceled.set(0, Some(100), None, 0, false, 0);

        let monotonic = TimerFd::new(7, CLOCK_MONOTONIC, false);
        monotonic.set(0, Some(100), None, 0, true, 0);

        // And a CANCEL_ON_SET timer that already fired: its expirations
        // are waiting to be read, and a clock set does not reach in and
        // erase news that has already happened.
        let fired = TimerFd::new(8, CLOCK_REALTIME, false);
        fired.set(0, Some(10), None, 0, true, 0);
        fired.advance(20);
        assert_eq!(fired.take_expirations(20), Ok(1));

        clock_was_set_to(0);

        // The canceled one answers ECANCELED **once** - measured on the host
        // (the `probe_timerfd_clock_was_set.c` probe: the second read is
        // EAGAIN), because the cancellation read consumes the flag and
        // leaves the timer disarmed. Readable until that read, not after.
        assert!(canceled.pending(100), "a cancellation is an answer");
        assert_eq!(canceled.take_expirations(100), Err(VfsError::Canceled));
        assert_eq!(
            canceled.take_expirations(100),
            Err(VfsError::Again),
            "the cancellation is one read's"
        );
        assert!(!canceled.pending(100));
        // The others carry on as though nothing happened.
        assert_eq!(uncanceled.take_expirations(100), Ok(1));
        assert_eq!(monotonic.take_expirations(100), Ok(1));
        // And re-arming clears the cancellation.
        canceled.set(100, Some(200), None, 0, false, 0);
        assert_eq!(canceled.take_expirations(200), Ok(1));
    }

    /// A settled clock moves a wall-clock **absolute** deadline: the state
    /// keeps the anchor its tick was converted against, so the tick maps to
    /// the same wall instant under the new anchor - a backward set pushes it
    /// out, a forward one past it leaves it due and the state machine
    /// coalesces what it skipped. Relative arms and monotonic clocks carry
    /// no anchor and do not move.
    #[test]
    fn a_clock_set_moves_a_wall_absolute_deadline_and_nothing_else() {
        let _held = crate::sched::test_lock::take();
        // The harness's 100 Hz: one tick is 10 ms. `A` is the wall second
        // the arm was converted against and uptime 1000 ticks is 10 s, so
        // the wall reading there is `A + 10 s`.
        // The harness's 100 Hz: one tick is 10 ms. `A` is the boot epoch in
        // nanoseconds the arm was converted against, and uptime 1000 ticks is
        // 10 s, so the wall reading there is `A + 10 s`.
        const A: u64 = 1_000_000 * 1_000_000_000;
        let fd = TimerFd::new(11, CLOCK_REALTIME, false);
        // Armed at uptime 10 s for wall 10 s later: the instant is A + 20 s,
        // so the deadline is 20 s / 10 ms = 2000 ticks.
        fd.set(1_000, Some(2_000), Some(A), 0, false, TFD_TIMER_ABSTIME);
        assert_eq!(fd.snapshot(1_000), Some((1_000, 0)), "ten seconds out");
        // The clock steps five seconds back: the same instant is fifteen out.
        clock_was_set_to(A - 5_000_000_000);
        assert_eq!(fd.snapshot(1_000), Some((1_500, 0)));
        // A forward set past the instant leaves it due; a one-shot counts once.
        clock_was_set_to(A + 20_000_000_000);
        assert_eq!(fd.snapshot(1_000), Some((0, 0)));
        assert_eq!(fd.take_expirations(1_000), Ok(1));
        assert_eq!(fd.take_expirations(1_000), Err(VfsError::Again));

        // A periodic timer's advanced deadline keeps its grid: after one
        // period has fired and been consumed, a -5 s set moves the **next**
        // instant out by five seconds, not the arm's original one.
        let grid = TimerFd::new(12, CLOCK_REALTIME, false);
        grid.set(1_000, Some(2_000), Some(A), 100, false, TFD_TIMER_ABSTIME);
        assert_eq!(
            grid.take_expirations(2_100),
            Ok(2),
            "the 2000 and 2100 ticks"
        );
        assert_eq!(grid.snapshot(2_100), Some((100, 100)));
        clock_was_set_to(A - 5_000_000_000);
        assert_eq!(
            grid.snapshot(2_100),
            Some((600, 100)),
            "the grid instant (A + 22 s) is now 27 s past the anchor"
        );

        // A relative arm and a monotonic absolute arm carry no anchor: a set
        // is not an event on the clock they run on.
        let relative = TimerFd::new(13, CLOCK_REALTIME, false);
        relative.set(1_000, Some(1_100), None, 0, false, 0);
        let monotonic = TimerFd::new(14, CLOCK_MONOTONIC, false);
        monotonic.set(1_000, Some(2_000), None, 0, false, TFD_TIMER_ABSTIME);
        clock_was_set_to(A - 50_000_000_000);
        assert_eq!(relative.snapshot(1_000), Some((100, 0)));
        assert_eq!(monotonic.snapshot(1_000), Some((1_000, 0)));
    }

    /// The descriptor's contract: reads shorter than eight bytes are
    /// EINVAL, a nonblocking empty read is EAGAIN, and the eight bytes
    /// that come back are the count.
    #[test]
    fn the_read_answers_the_count_and_validates_its_buffer() {
        let fd = TimerFd::new(9, CLOCK_MONOTONIC, true);
        assert!(fd.nonblocking());
        assert_eq!(
            fd.read_at(0, &mut [0u8; 4]).err(),
            Some(VfsError::Invalid),
            "the man page's own refusal for a short buffer"
        );

        assert_eq!(fd.read_at(0, &mut [0u8; 8]).err(), Some(VfsError::Again));
        fd.set(0, Some(10), None, 2, false, 0);
        fd.advance(35);
        let mut buf = [0u8; 8];
        assert_eq!(fd.read_at(0, &mut buf), Ok(8));
        assert_eq!(
            u64::from_ne_bytes(buf),
            13,
            "10, 12, ... 34: thirteen ticks"
        );
        // Writing to a timer is not a thing: the arm has its own call.
        assert_eq!(fd.write_at(0, b"x").err(), Some(VfsError::Invalid));
    }

    /// `poll`'s question: a timer with expirations waiting is readable,
    /// one without them is not, and neither is ever writable.
    #[test]
    fn poll_reports_readability_and_never_writability() {
        let fd = TimerFd::new(10, CLOCK_MONOTONIC, false);
        assert!(!fd.poll_ready().read);
        assert!(!fd.poll_ready().write);
        fd.set(0, Some(10), None, 0, false, 0);
        fd.advance(10);
        assert!(fd.poll_ready().read);
        assert!(!fd.poll_ready().write);
    }
}
