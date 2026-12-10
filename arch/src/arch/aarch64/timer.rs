//! The ARM generic timer, as this machine's clock.
//!
//! The same role the 8254 PIT plays on x86_64 and the same `TICK_HZ`, so the
//! two machines' notion of a tick is the same number rather than merely both
//! present - which is what lets the scheduler's policy code be shared when
//! stage 3 un-gates it.
//!
//! What differs is where the time comes from. The PIT is a divisor counted down
//! by a fixed input clock, and x86_64 has to calibrate the TSC against it to
//! say anything finer than a tick. Here `CNTFRQ_EL0` states the counter's rate
//! and `CNTPCT_EL0` *is* a free-running count of it, so a nanosecond answer is
//! a division rather than an estimate - `since_boot_nanos` is exact to the
//! counter, and there is no calibration state to be zero until the second tick.
//!
//! The interrupt is the EL1 *physical* timer (`CNTP_*`), whose PPI the machine
//! wires to INTID 30 ([`super::gic::TIMER_INTID`]). Reading and writing those
//! registers requires EL1 and no EL2 in the way, which is why
//! [`super::init_interrupts`] checks the exception level first rather than
//! letting a timer that never fires look like a broken vector table.

use core::sync::atomic::{AtomicU64, Ordering};

/// Ticks per second: the scheduler's and the poll layer's granularity, the same
/// 250 Hz the x86_64 PIT is programmed for (4 ms per tick).
pub const TICK_HZ: u32 = 250;

static TICKS: AtomicU64 = AtomicU64::new(0);
/// `CNTFRQ_EL0`: the counter's rate in Hz, as the machine states it.
static FREQ: AtomicU64 = AtomicU64::new(0);
/// How many counts one tick lasts, from [`FREQ`].
static PERIOD: AtomicU64 = AtomicU64::new(0);
/// `CNTPCT_EL0` at bring-up, so elapsed counts can be turned into elapsed time.
static BOOT_COUNT: AtomicU64 = AtomicU64::new(0);
/// The next absolute deadline in counter counts, which is what
/// `CNTP_CVAL_EL0` holds.
static NEXT: AtomicU64 = AtomicU64::new(0);

fn read_cntfrq() -> u64 {
    let value: u64;
    // SAFETY: `CNTFRQ_EL0` and `CNTPCT_EL0` are read-only system registers,
    // readable at EL1 with no side effects.
    unsafe {
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) value, options(nomem, nostack));
    }
    value
}

fn read_cntpct() -> u64 {
    let value: u64;
    // SAFETY: as above.
    unsafe {
        core::arch::asm!("mrs {}, cntpct_el0", out(reg) value, options(nomem, nostack));
    }
    value
}

/// Set the *absolute* deadline the counter has to reach.
///
/// Absolute rather than the relative `CNTP_TVAL_EL0` form, and that is the
/// difference between a clock and a clock that slowly stops agreeing with
/// itself. A relative re-arm in the interrupt handler schedules the next tick
/// from the moment the handler *ran*, so every tick's interrupt latency is added
/// to the period and the error accumulates: measured, the relative form gave 24
/// ticks in the 100 ms this machine's check waits for, against the 25 the
/// counter says should fit. With the deadline computed from the previous
/// deadline, the handler being late costs a late tick and nothing more, and the
/// count stays at 250 Hz for as long as the machine runs.
fn set_deadline(counts: u64) {
    // SAFETY: `CNTP_CVAL_EL0` is the EL1 physical timer's compare value; the
    // write is the documented way to arm it with an absolute deadline.
    unsafe {
        core::arch::asm!("msr cntp_cval_el0, {}", in(reg) counts, options(nomem, nostack));
    }
}

/// Enable the EL1 physical timer and unmask its interrupt.
fn enable() {
    // SAFETY: `CNTP_CTL_EL0` bit 0 is ENABLE, bit 1 is IMASK.
    unsafe {
        core::arch::asm!("msr cntp_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
    }
}

/// The counter's rate in Hz, as the machine reports it. Zero before [`init`].
pub fn frequency() -> u64 {
    FREQ.load(Ordering::Relaxed)
}

/// Counts per tick, as [`init`] computed them. Zero before [`init`].
pub fn period() -> u64 {
    PERIOD.load(Ordering::Relaxed)
}

/// Start the machine's clock on the boot processor: read the rate, latch the
/// time origin, arm this core's first period and unmask its interrupt.
///
/// **Only the boot processor calls this.** The rate, `BOOT_COUNT` and `VBOOT`
/// are the machine's one clock base (`since_boot_nanos` measures every core
/// against them), so re-running this on a started core would move the origin
/// backwards. A started core's own half is [`arm_periodic_here`], called by the
/// scheduler's `arm_ap_timer_once` when that core first dispatches or idles:
/// it moves only this core's comparator and leaves `NEXT`/`TICKS`/`BOOT_COUNT`
/// to the boot processor.
pub fn init() {
    let freq = read_cntfrq();
    assert!(freq > 0, "CNTFRQ_EL0 is zero: there is no timer to read");
    let period = freq / TICK_HZ as u64;
    assert!(period > 0, "the counter runs slower than the tick rate");
    FREQ.store(freq, Ordering::Relaxed);
    PERIOD.store(period, Ordering::Relaxed);
    let now = read_cntpct();
    BOOT_COUNT.store(now, Ordering::Relaxed);
    VBOOT.store(read_cntvct(), Ordering::Relaxed);
    NEXT.store(now.wrapping_add(period), Ordering::Relaxed);
    set_deadline(now.wrapping_add(period));
    enable();
    // The one-shot is born disarmed; the scheduler arms it at its first turn
    // with a wait that needs it (`hal::arm_wake_ns`).
    vtimer_disarm();
}

/// Re-arm the timer to fire one period from now, leaving the tick count alone.
///
/// A check that needs a *guaranteed pending interrupt* without disturbing the
/// count already taken - the idle path, which must be woken by something. The
/// compare is a level source, so moving the deadline into the near future asserts
/// the line once more exactly one tick later.
pub fn arm_next_period() {
    let now = read_cntpct();
    let deadline = now.wrapping_add(PERIOD.load(Ordering::Relaxed));
    NEXT.store(deadline, Ordering::Relaxed);
    set_deadline(deadline);
    enable();
}

/// Arm this core's own comparator one period out, without touching the boot
/// processor's `NEXT` or the machine's tick count: this is the second
/// comparator's job (a slice boundary that belongs to the core it interrupts).
pub fn arm_periodic_here() {
    let deadline = read_cntpct().wrapping_add(PERIOD.load(Ordering::Relaxed));
    set_deadline(deadline);
    enable();
}

/// The counter's raw value, for callers that need the machine's own units.
pub fn counter() -> u64 {
    read_cntpct()
}

// ---------------------------------------------------------------------------
// The *virtual* timer: the one-shot a sub-tick wake is armed with.
//
// The physical timer above is this machine's periodic clock - its compare is
// the tick's own arithmetic (`NEXT` + one period, catch-up included), and a
// one-shot that borrowed it would have to negotiate every deadline with that
// arithmetic. The architecture gives the machine a second, independent
// comparator instead: the *virtual* timer (`CNTV_*`), whose PPI the GIC wires
// to a different INTID, counting the same counter through the same rate. It
// holds no clock of its own - it is disarmed the moment it fires, and the
// scheduler arms it again at the earliest wait the next tick would be too
// late for (`hal::arm_wake_ns`'s contract, `docs/notes/` §10.7) - which is
// what makes the two timers one clock and one one-shot rather than two
// clocks that can disagree (the two-clocks rule the 2026-10-24 freeze paid
// for, §6.24).
//
// The compare is anchored on `CNTVCT_EL0`, the *virtual* count, read here
// rather than derived from `BOOT_COUNT`: `CNTVOFF` is whoever booted us to
// set, and deriving a virtual compare from a physical base would arm the
// wake at an instant offset by whatever that difference is. Reading the
// virtual count once, at [`init`], and comparing the caller's
// nanoseconds-since-boot against the same base keeps the arithmetic inside
// one clock whichever way the offset went.
// ---------------------------------------------------------------------------

/// `CNTVCT_EL0` at [`init`], the base the one-shot's deadlines are converted
/// against. Zero before [`init`].
static VBOOT: AtomicU64 = AtomicU64::new(0);

fn read_cntvct() -> u64 {
    let value: u64;
    // SAFETY: `CNTVCT_EL0` is a read-only system register, readable at EL1
    // with no side effects.
    unsafe {
        core::arch::asm!("mrs {}, cntvct_el0", out(reg) value, options(nomem, nostack));
    }
    value
}

/// The virtual timer's control register: bit 0 ENABLE, bit 1 IMASK - the same
/// shape `CNTP_CTL_EL0` has.
fn vtimer_enable() {
    // SAFETY: arming the EL1 virtual timer is the documented way to let its
    // compare assert the line.
    unsafe {
        core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
    }
}

/// `CNTV_CTL_EL0`, read fresh: bit 0 ENABLE, bit 1 IMASK, and bit 2 ISTATUS -
/// the condition reached. A failed bring-up reads this first: ISTATUS set
/// means the comparator *did* fire and the interrupt is missing above it,
/// clear means the compare never came due and the arithmetic is what to
/// suspect.
pub fn vtimer_control() -> u64 {
    let value: u64;
    // SAFETY: `CNTV_CTL_EL0` is readable at EL1 with no side effects.
    unsafe {
        core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) value, options(nomem, nostack));
    }
    value
}

/// The virtual timer's own count, for a failed bring-up: the compare is
/// checked against this counter, so the base it was armed from and the count
/// now are the two numbers its arithmetic ran between.
pub fn vtimer_count() -> u64 {
    read_cntvct()
}

/// The base the one-shot's deadlines convert against, for the same report.
pub fn vtimer_base() -> u64 {
    VBOOT.load(Ordering::Relaxed)
}

/// The compare the one-shot was last armed with, for the same report.
pub fn vtimer_compare() -> u64 {
    let value: u64;
    // SAFETY: readable at EL1, no side effects.
    unsafe {
        core::arch::asm!("mrs {}, cntv_cval_el0", out(reg) value, options(nomem, nostack));
    }
    value
}

/// The one-shot's own disarm: clear ENABLE, which deasserts the compare's
/// level line before the interrupt it raised is acknowledged. The handler
/// calls this before its EOI - a one-shot left enabled with its compare in
/// the past is a line that never deasserts, which is a storm, not a wake.
pub fn vtimer_disarm() {
    // SAFETY: disabling the timer is the documented way to deassert the line.
    unsafe {
        core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 0u64, options(nomem, nostack));
    }
}

/// [`hal::Clock::arm_wake_ns`] for this machine: the earliest wait's deadline,
/// in nanoseconds since boot, on the virtual timer's own comparator.
///
/// The nanosecond deadline converts through the rate the machine states
/// (`CNTFRQ_EL0`) against the virtual base taken at [`init`] - the same
/// conversion `since_boot_nanos` runs in the other direction, so an instant
/// the clock reports is an instant this compare fires at. A deadline already
/// reached arms the compare at the current count, which fires at once: the
/// scheduler's next turn is what the caller wanted, and a zero would stop the
/// timer instead of raising it.
pub fn arm_wake_ns(deadline_ns: Option<u64>) {
    let Some(deadline_ns) = deadline_ns else {
        vtimer_disarm();
        return;
    };
    let freq = FREQ.load(Ordering::Relaxed);
    if freq == 0 {
        // Before `init` there is no rate to convert through; the periodic
        // clock is the only wake and the caller's wait rounds to it, which is
        // the same honesty a machine without the capability states.
        return;
    }
    let base = VBOOT.load(Ordering::Relaxed);
    let counts = (u128::from(deadline_ns) * u128::from(freq) / 1_000_000_000) as u64;
    // SAFETY: `CNTV_CVAL_EL0` is the virtual timer's compare; arming it with
    // an absolute deadline and enabling the timer is the documented sequence.
    unsafe {
        core::arch::asm!(
            "msr cntv_cval_el0, {}",
            in(reg) base.wrapping_add(counts),
            options(nomem, nostack)
        );
    }
    vtimer_enable();
}

/// `CNTP_CTL_EL0`: bit 0 enabled, bit 1 masked, bit 2 the condition reached.
///
/// Read by a failed bring-up check: bit 2 set means the timer *did* fire and
/// the interrupt is missing somewhere above it, and clear means the timer
/// itself is the thing that is not working.
pub fn control() -> u64 {
    let value: u64;
    // SAFETY: `CNTP_CTL_EL0` is readable at EL1 with no side effects.
    unsafe {
        core::arch::asm!("mrs {}, cntp_ctl_el0", out(reg) value, options(nomem, nostack));
    }
    value
}

/// One clock interrupt: count it and move the deadline on by one period.
///
/// Called from the IRQ vector, so it takes no lock and allocates nothing - two
/// atomics and one system register are the whole of its work. A deadline already
/// in the past (because this ran late) fires again immediately, so the count
/// catches up rather than drifting.
pub fn tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
    let next = NEXT
        .load(Ordering::Relaxed)
        .wrapping_add(PERIOD.load(Ordering::Relaxed));
    NEXT.store(next, Ordering::Relaxed);
    set_deadline(next);
}

/// Monotonic ticks since the clock started.
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Nanoseconds since [`init`], from the free-running counter.
///
/// Exact rather than estimated: the elapsed count divided by the rate the
/// machine states. The multiply is done in 128 bits because the count of a
/// multi-hour boot scaled by 10^9 does not fit in 64.
pub fn since_boot_nanos() -> u64 {
    let freq = FREQ.load(Ordering::Relaxed);
    if freq == 0 {
        // Before `init` the tick counter is all there is, and it says zero.
        return ticks().saturating_mul(1_000_000_000 / TICK_HZ as u64);
    }
    let elapsed = read_cntpct().wrapping_sub(BOOT_COUNT.load(Ordering::Relaxed));
    (u128::from(elapsed) * 1_000_000_000 / u128::from(freq)) as u64
}

/// Nanoseconds in one step of [`since_boot_nanos`] - the resolution a caller is
/// told.
///
/// The reading is `elapsed * 10^9 / freq`, so one count of `CNTPCT_EL0` is
/// `ceil(10^9 / freq)` nanoseconds - the machine's own quantum, not the tick's.
/// Answered from [`FREQ`] rather than as a constant because `CNTFRQ_EL0` is the
/// machine's statement of its rate. Before [`init`] there is no rate and the
/// counter is not the clock yet, so the tick is what the reading steps at.
pub fn resolution_nanos() -> u64 {
    let freq = FREQ.load(Ordering::Relaxed);
    if freq == 0 {
        return 1_000_000_000 / TICK_HZ as u64;
    }
    (1_000_000_000 + freq - 1) / freq
}

/// Spin for approximately `ms` with interrupts as they are.
///
/// Derived from the counter rather than from ticks, so it is usable before the
/// clock is armed and does not depend on interrupts arriving at all - which is
/// what the bring-up check needs to distinguish "no ticks yet" from "no
/// interrupts".
pub fn busy_wait_ms(ms: u64) {
    let freq = FREQ.load(Ordering::Relaxed);
    if freq == 0 {
        return;
    }
    let deadline = read_cntpct().wrapping_add(freq / 1000 * ms);
    while read_cntpct() < deadline {
        core::hint::spin_loop();
    }
}
