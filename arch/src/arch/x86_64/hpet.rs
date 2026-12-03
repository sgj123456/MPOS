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

/// Nanoseconds since the boot, read from the HPET, or `None` when this machine
/// has no usable HPET and the TSC path should answer instead.
pub fn now_nanos() -> Option<u64> {
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    let counter = read64(base, MAIN_COUNTER);
    let elapsed = counter.wrapping_sub(START.load(Ordering::Relaxed));
    let period = PERIOD_FS.load(Ordering::Relaxed);
    Some(OFFSET_NS.load(Ordering::Relaxed) + elapsed.saturating_mul(period) / 1_000_000)
}

/// The resolution the counter supports, or `None` when it is not the clock.
pub fn resolution_nanos() -> Option<u64> {
    if BASE.load(Ordering::Relaxed) == 0 {
        None
    } else {
        Some(TICK_NS.load(Ordering::Relaxed))
    }
}
