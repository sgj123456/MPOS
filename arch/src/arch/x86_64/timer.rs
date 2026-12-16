//! 8253/8254 PIT channel 0 as the scheduler clock.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use x86_64::instructions::port::Port;

const PIT_CHANNEL0: u16 = 0x40;
const PIT_CMD: u16 = 0x43;
const PIT_BASE_HZ: u32 = 1_193_182;

/// Channel 0, lo/hi byte access, mode 2 (rate generator).
const CMD_CHANNEL0_MODE2: u8 = 0x34;

/// PIT ticks per second - the scheduling and poll-granularity clock.
///
/// Time *reading* no longer depends on this (the TSC fills sub-tick detail in
/// `since_boot_nanos`), so it can be raised purely to cut scheduling latency:
/// a wake of a same-or-higher-priority task is honored at the next tick, so the
/// tick period is the worst-case hand-off wait. 250 Hz (Linux's usual `HZ`)
/// makes that 4 ms instead of the old 10 ms, at 2.5× the timer-interrupt load.
pub const TICK_HZ: u32 = 250;

static TICKS: AtomicU64 = AtomicU64::new(0);

/// The core whose cycle this PIT is: written once by [`init`], which only the
/// boot processor runs. The local-APIC timer is a *second* interrupt source on
/// this core - the sub-tick one-shot `lapic::arm_one_shot` programs to wake a
/// sleeper between two PIT ticks - and `apic_timer` must not charge CPU time
/// for it here, because the PIT already bills every periodic tick on this core.
/// On an application processor the APIC timer is the only clock, and it does.
static PIT_CORE: AtomicU32 = AtomicU32::new(u32::MAX);

/// The time-stamp counter as of the most recent tick, and the counter delta
/// that one tick took. Reading `rdtsc` here is what lets `clock_gettime` report
/// a fraction of the current 10 ms tick instead of snapping to its start.
///
/// `cycles_per_tick` is self-calibrating from the PIT: the gap between two
/// consecutive ticks *is* one tick's worth of counter increments, sampled with
/// no boot-time stall. It is zero until the second tick lands, and every reader
/// degrades to the old whole-tick answer until then.
static LAST_TICK_TSC: AtomicU64 = AtomicU64::new(0);
static CYCLES_PER_TICK: AtomicU64 = AtomicU64::new(0);

/// The x86_64 time-stamp counter: free-running, monotonic, at the CPU's TSC
/// rate. `lfence` serialises the read so it cannot slip past a later memory
/// access.
pub fn rdtsc() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        core::arch::asm!(
            "lfence",
            "rdtsc",
            lateout("eax") lo,
            lateout("edx") hi,
            options(nomem, nostack)
        );
    }
    ((hi as u64) << 32) | lo as u64
}

pub fn init() {
    PIT_CORE.store(super::core_index(), Ordering::Relaxed);
    let divisor = (PIT_BASE_HZ / TICK_HZ) as u16;
    unsafe {
        let mut cmd: Port<u8> = Port::new(PIT_CMD);
        let mut ch0: Port<u8> = Port::new(PIT_CHANNEL0);
        cmd.write(CMD_CHANNEL0_MODE2);
        ch0.write((divisor & 0xff) as u8);
        ch0.write((divisor >> 8) as u8);
    }
    super::pic::set_masked(0, false);
}

pub fn tick() {
    let now = rdtsc();
    let last = LAST_TICK_TSC.swap(now, Ordering::Relaxed);
    // A tick that follows another measured the length of one tick.
    if last != 0 {
        CYCLES_PER_TICK.store(now.wrapping_sub(last), Ordering::Relaxed);
    }
    TICKS.fetch_add(1, Ordering::Relaxed);
    // The clock's one register read for this period. Everything that asks the
    // time between ticks interpolates from this anchor instead of reading the
    // counter itself - a counter read is two memory-mapped loads and a trap out
    // of a virtualised guest, which is what made a system call cost 85 us
    // (`hpet`'s header carries the measurement).
    super::hpet::sample_at_tick(now);
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// The instant the next periodic tick is due, on `since_boot_nanos`'s timeline.
///
/// The tick's phase is not the clock's zero - the PIT was programmed at some
/// offset from it - so `now / period` names a boundary that can be most of a
/// period away from the real one. A wait whose deadline falls in that gap is
/// handed to the PIT by mistake, and waits up to a whole extra period: measured,
/// a 2 ms `nanosleep` came back in 3.6-4.0 ms for 86 of 100 calls
/// (`docs/notes/` §10.17). The anchor the clock already publishes at each tick
/// is the boundary's own instant.
pub fn next_tick_ns() -> Option<u64> {
    let period = 1_000_000_000 / TICK_HZ as u64;
    if let Some(anchor) = super::hpet::tick_anchor_ns() {
        return Some(anchor.saturating_add(period));
    }
    // No HPET: this clock's own timeline is the tick counter plus a fraction
    // below one period, so the next boundary is exact arithmetic.
    let ticks = TICKS.load(Ordering::Relaxed);
    (ticks != 0).then(|| ticks.saturating_add(1).saturating_mul(period))
}

/// The core the PIT reaches. `u32::MAX` before [`init`].
pub fn pit_core() -> u32 {
    PIT_CORE.load(Ordering::Relaxed)
}

/// Nanoseconds since boot, to the resolution the TSC gives - well under the
/// 10 ms tick the counter alone would allow. The whole ticks are exact; the
/// partway-into-the-current-tick fraction is the elapsed cycles since the last
/// tick, scaled by the calibrated cycles-per-tick. Returns whole ticks only
/// (fraction zero) until two ticks have been seen.
///
/// The three words and the counter sample are read with interrupts off, and
/// that is not an optimisation but the fix for a real backwards step. `tick`
/// writes `LAST_TICK_TSC`, then `CYCLES_PER_TICK`, then `TICKS`, and a reader
/// that loaded them one at a time could be interrupted between any two - taking
/// a `last` from one tick beside a `ticks` from the next (or a counter sample
/// from behind `last`). The subtraction then runs against a sample that is
/// *before* `last`, wrapping to a huge number whose `% cpt` lands anywhere in a
/// tick, so the clock could read *earlier* than it had a microsecond before.
/// `t-clock-gettime`'s "two reads never go backwards" is what caught it, and it
/// flaked rather than failed because it needs the tick to land inside the read.
/// Interrupts off is this kernel's mutual exclusion - one core, one writer - so
/// the snapshot is one reading; the section's `cli`/`sti` are compiler barriers
/// besides, so no load escapes it.
pub fn since_boot_nanos() -> u64 {
    if let Some(ns) = super::hpet::now_nanos() {
        return ns;
    }
    let tick_ns = 1_000_000_000 / TICK_HZ as u64;
    let (ticks, last, cpt, now) = mpos_irq::with(|_| {
        (
            TICKS.load(Ordering::Relaxed),
            LAST_TICK_TSC.load(Ordering::Relaxed),
            CYCLES_PER_TICK.load(Ordering::Relaxed),
            rdtsc(),
        )
    });
    // Before calibration there is no fraction to add and the divisor below
    // would be zero: the whole ticks are all the clock has.
    if cpt == 0 {
        return ticks * tick_ns;
    }
    // The tick that would move `last` cannot have fired inside the section, so
    // `since` is the part of tick `ticks` that has run. The clamp is for a
    // `cpt` that under-measures the tick it scales: holding the fraction at the
    // top keeps the reading still there, where resetting it to zero would let
    // it step back by up to a tick.
    let since = now.wrapping_sub(last);
    let frac = if since >= cpt { cpt - 1 } else { since };
    ticks * tick_ns + frac * tick_ns / cpt
}

/// Nanoseconds in one step of [`since_boot_nanos`] - the resolution a caller is
/// told.
///
/// The reading is `ticks * tick_ns + frac * tick_ns / cpt`, so one unit of
/// `frac` is `tick_ns / cpt` nanoseconds: with a TSC in the gigahertz range and
/// a 4 ms tick that quotient is below one, and the ABI's own unit rounds it up
/// to `1 ns` - the number Linux answers for its fine clocks. Before the second
/// tick has calibrated `cpt` there is no fraction to add and the reading steps
/// at the tick, so that is what it answers then.
pub fn resolution_nanos() -> u64 {
    if let Some(ns) = super::hpet::resolution_nanos() {
        return ns;
    }
    let tick_ns = 1_000_000_000 / TICK_HZ as u64;
    let cpt = CYCLES_PER_TICK.load(Ordering::Relaxed);
    if cpt == 0 {
        return tick_ns;
    }
    (tick_ns / cpt).max(1)
}

/// Busy-wait for roughly `ms` milliseconds. Only for boot-time tests and
/// driver bring-up; the real sleep path arrives with the scheduler in M4.
pub fn busy_wait_ms(ms: u64) {
    let deadline = ticks() + ms * (TICK_HZ as u64) / 1000;
    while ticks() < deadline {
        core::hint::spin_loop();
    }
}
