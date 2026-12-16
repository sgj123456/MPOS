//! The firmware's High Precision Event Timer, as the machine's fine clock.
//!
//! The scheduler tick is the 8254 (see [`super::timer`]): slow, one interrupt
//! per period, and the only thing that can *move* a wait. Reading time off it
//! alone would snap every reading to a 4 ms boundary. That was fixed once with
//! the time-stamp counter, which is fine on a machine whose TSC is invariant and
//! a liability on one whose is not - and a TSC that drifts does not announce
//! itself; the clock just slowly becomes wrong.
//!
//! The HPET is the firmware's own answer to that question. It is a memory-mapped
//! counter at a fixed, published frequency: the capability register states the
//! period in femtoseconds, so the clock needs no calibration and no
//! crystal-frequency assumption. Where the HPET table exists, its counter is
//! what this machine reads for `since_boot_nanos`; where it does not, the TSC
//! path in [`super::timer`] answers exactly as before.
//!
//! **The counter is read once per tick, not once per call.** A register read of
//! the counter is two memory-mapped loads, and on a virtualised machine each
//! one is a trap out of the guest: measured 11.5 us per read under KVM, where
//! the syscall path reads the clock several times, which made a trivial system
//! call cost 85 us (a `getpid` is 0.25 us on the same hardware natively). The
//! tick handler therefore samples the counter once per period and publishes it
//! with the TSC of the same instant; a reading in between is that anchor plus
//! the TSC's own delta scaled by the ratio the two anchors measured. The HPET
//! stays the referee - it is re-read every tick, so no rate assumption outlives
//! one period - and no call pays a trap for the time of day.
//!
//! What this module deliberately does not do: route anything through the HPET's
//! comparators. The PIT stays the scheduling clock, so a machine with an HPET
//! loses nothing when its timer blocks are unused, and a machine without one
//! loses only the sub-tick fraction of a clock reading.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use mpos_bootinfo::BootInfo;

/// The general-capability register: bits 63:32 are the counter's period in
/// femtoseconds, bit 13 says whether the main counter is 64-bit.
const GCAP: usize = 0x00;
/// The general-configuration register: bit 0 enables the main counter.
const GCONF: usize = 0x10;
/// The main counter, whose width [`GCAP`]'s bit 13 names.
const MAIN_COUNTER: usize = 0xF0;
/// How much of the register file to map. The counter sits at 0xF0 and no
/// register this module reads is past it; a page is the smallest mapping.
const WINDOW: usize = 0x400;

/// Where the register file is mapped, or zero before [`discover`] found it.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// The counter's period in femtoseconds, from [`GCAP`].
static PERIOD_FS: AtomicU64 = AtomicU64::new(0);
/// The counter's reading when this module took the clock over.
static START: AtomicU64 = AtomicU64::new(0);
/// Nanoseconds the tick clock had already reported when the counter was taken
/// over. Added to every reading so the hand-over cannot step the clock back.
static OFFSET_NS: AtomicU64 = AtomicU64::new(0);
/// Nanoseconds per counter tick, which is the resolution this clock advertises.
static TICK_NS: AtomicU64 = AtomicU64::new(1);

/// The anchor the readings between ticks are taken from: the counter's own
/// nanoseconds and the TSC of that same instant, both published by
/// [`sample_at_tick`] once per scheduler tick.
static ANCHOR_NS: AtomicU64 = AtomicU64::new(0);
static ANCHOR_TSC: AtomicU64 = AtomicU64::new(0);
/// Nanoseconds per million TSC cycles, measured between two consecutive
/// anchors. Zero until two of them have been seen.
static NS_PER_MCYC: AtomicU64 = AtomicU64::new(0);
/// A seqlock over the three words above: odd while a sample is being published,
/// even when they are one reading. The writer is the tick's core alone; the
/// readers are every call that asks the time, including one the tick itself
/// interrupts.
static SEQ: AtomicU64 = AtomicU64::new(0);

fn read32(base: usize, off: usize) -> u32 {
    // SAFETY: `base` is a page-aligned window this module mapped for device
    // registers, `off` is a constant inside it, and a volatile read is the only
    // way to reach a register the device changes under us.
    unsafe { core::ptr::read_volatile((base + off) as *const u32) }
}

fn write32(base: usize, off: usize, value: u32) {
    // SAFETY: as `read32`.
    unsafe { core::ptr::write_volatile((base + off) as *mut u32, value) }
}

fn read64(base: usize, off: usize) -> u64 {
    let lo = read32(base, off) as u64;
    let hi = read32(base, off + 4) as u64;
    (hi << 32) | lo
}

/// Find the firmware's HPET, map its register file and start reading it.
///
/// Called once, after the kernel's own page tables are installed (the mapping
/// needs them) and before any program runs. Every failure is a missing device
/// rather than a broken machine: the TSC path keeps answering, so this prints
/// what it found and returns.
pub fn discover(info: &BootInfo) {
    let Some(table) = super::acpi::find_table(info, mpos_acpi::HPET_SIGNATURE) else {
        super::print_args(format_args!(
            "hpet: no table on the machine, the TSC keeps the clock\n"
        ));
        return;
    };
    let Some(hpet) = mpos_acpi::parse_hpet(table) else {
        super::print_args(format_args!(
            "hpet: the table could not be read, the TSC keeps the clock\n"
        ));
        return;
    };
    if !hpet.base.is_memory() {
        super::print_args(format_args!("hpet: no memory-mapped register file\n"));
        return;
    }
    let Some(base) = crate::hal::map_mmio_window(hpet.base.address as usize, WINDOW) else {
        super::print_args(format_args!("hpet: cannot map the register file\n"));
        return;
    };
    let gcap = read64(base, GCAP);
    let period_fs = gcap >> 32;
    let counter_64 = gcap & (1 << 13) != 0;
    if period_fs == 0 || !counter_64 {
        super::print_args(format_args!(
            "hpet: period {period_fs} fs, 64-bit counter {counter_64} - not usable, the TSC keeps the clock\n"
        ));
        return;
    }
    // The firmware normally leaves the counter running; enabling it is
    // idempotent and makes a machine whose firmware did not still work.
    let conf = read32(base, GCONF);
    write32(base, GCONF, conf | 1);

    let tick_ns = (period_fs / 1_000_000).max(1);
    // The tick clock has already answered readings up to `(ticks + 1) * tick`
    // (its fraction is clamped below one whole tick), so starting the counter
    // at exactly one tick past that keeps every later reading larger than any
    // earlier one: a hand-over may jump forward, never back.
    let offset = (super::timer::ticks() + 1) * (1_000_000_000 / super::timer::TICK_HZ as u64);
    START.store(read64(base, MAIN_COUNTER), Ordering::Relaxed);
    OFFSET_NS.store(offset, Ordering::Relaxed);
    TICK_NS.store(tick_ns, Ordering::Relaxed);
    PERIOD_FS.store(period_fs, Ordering::Relaxed);
    BASE.store(base, Ordering::Relaxed);

    super::print_args(format_args!(
        "hpet: counter at {:#x}, {period_fs} fs per tick, {} ns resolution, 64-bit\n",
        hpet.base.address, tick_ns
    ));
}

/// The counter read straight from the register file - two memory-mapped loads,
/// so two traps on a virtualised machine. Called once per tick by
/// [`sample_at_tick`], and only before the first sample has been published.
fn read_counter_nanos() -> Option<u64> {
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    let counter = read64(base, MAIN_COUNTER);
    let elapsed = counter.wrapping_sub(START.load(Ordering::Relaxed));
    let period = PERIOD_FS.load(Ordering::Relaxed);
    Some(OFFSET_NS.load(Ordering::Relaxed) + elapsed.saturating_mul(period) / 1_000_000)
}

/// Publish this tick's anchor: the counter's reading and the TSC of the same
/// instant, plus the ratio the two make with the previous anchor.
///
/// Called from the scheduler's tick, once per period, on the core the PIT
/// reaches. The ratio is re-measured every time, so the interpolation between
/// ticks never rests on a frequency assumption that outlives one period - which
/// is the whole reason the HPET was preferred over the TSC alone.
pub fn sample_at_tick(tsc: u64) {
    let Some(ns) = read_counter_nanos() else {
        return;
    };
    let prev_ns = ANCHOR_NS.load(Ordering::Relaxed);
    let prev_tsc = ANCHOR_TSC.load(Ordering::Relaxed);
    let scale = if prev_tsc != 0 && tsc > prev_tsc && ns > prev_ns {
        ((ns - prev_ns).saturating_mul(1_000_000) / (tsc - prev_tsc)).max(1)
    } else {
        NS_PER_MCYC.load(Ordering::Relaxed)
    };
    let seq = SEQ.load(Ordering::Relaxed);
    SEQ.store(seq.wrapping_add(1), Ordering::Release);
    ANCHOR_NS.store(ns, Ordering::Relaxed);
    ANCHOR_TSC.store(tsc, Ordering::Relaxed);
    NS_PER_MCYC.store(scale, Ordering::Relaxed);
    SEQ.store(seq.wrapping_add(2), Ordering::Release);
}

/// The counter's own reading at the moment the last tick was served, on the
/// same timeline [`now_nanos`] answers - which is what makes "the next tick"
/// computable without dividing the clock by its period (`super::timer::next_tick_ns`).
pub fn tick_anchor_ns() -> Option<u64> {
    if BASE.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let ns = ANCHOR_NS.load(Ordering::Acquire);
    (ns != 0).then_some(ns)
}

/// Nanoseconds since the boot: the tick's anchor plus the TSC's delta since it,
/// or `None` when this machine has no usable HPET and the TSC path in
/// [`super::timer`] should answer instead.
///
/// Until the first tick publishes an anchor, and on a machine whose TSC ratio is
/// not yet known, the counter is read directly - a handful of calls during the
/// boot, never the steady state.
pub fn now_nanos() -> Option<u64> {
    if BASE.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let (ns, tsc, scale) = loop {
        let seq = SEQ.load(Ordering::Acquire);
        if seq & 1 != 0 {
            continue;
        }
        let ns = ANCHOR_NS.load(Ordering::Relaxed);
        let tsc = ANCHOR_TSC.load(Ordering::Relaxed);
        let scale = NS_PER_MCYC.load(Ordering::Relaxed);
        if SEQ.load(Ordering::Acquire) == seq {
            break (ns, tsc, scale);
        }
    };
    if ns == 0 || scale == 0 {
        return read_counter_nanos();
    }
    // The fraction is clamped below one tick: an anchor that has not been
    // refreshed yet must not report a reading past the tick that will replace
    // it, or the clock would step forward and back across the boundary.
    let tick_ns = 1_000_000_000 / super::timer::TICK_HZ as u64;
    let delta = super::timer::rdtsc().saturating_sub(tsc);
    let frac = (delta.saturating_mul(scale) / 1_000_000).min(tick_ns - 1);
    Some(ns + frac)
}

/// The resolution the counter supports, or `None` when it is not the clock.
pub fn resolution_nanos() -> Option<u64> {
    if BASE.load(Ordering::Relaxed) == 0 {
        None
    } else {
        Some(TICK_NS.load(Ordering::Relaxed))
    }
}
