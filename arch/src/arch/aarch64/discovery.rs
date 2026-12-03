//! The machine reading its own description, one step past checking it.
//!
//! Stage 5a walked the firmware's device tree and held it up against the
//! constants this module is compiled with (`checks::check_devices`): a tree is
//! not trusted to be right, it is used to ask whether the kernel's idea of the
//! machine is. What that check could not do was make the tree *lead anywhere* -
//! the addresses the drivers used were still literals, and a board whose tree
//! put its serial port somewhere else was a board this kernel refused rather
//! than one it served.
//!
//! This module closes that: the tree is read once, before anything is
//! configured, and the four addresses the machine needs to reach its
//! peripherals - the console, the interrupt controller's distributor and CPU
//! interface, and the real-time clock - become what the drivers use. The
//! literals stay, one per driver module, as the answer for a machine whose
//! record carries no tree at all (`-kernel` boots, and a firmware that never
//! passed one through).
//!
//! What stays a constant on purpose: the device *window* (`paging::DEVICE_PHYS`)
//! and the generic timer's two lines (`gic::TIMER_INTID`/`VTIMER_INTID`). The
//! window is this kernel's own mapping choice, not a device address; and an
//! interrupt line is the architecture's numbering, which the tree carries but
//! cannot change - a tree naming a different line would mean a timer this
//! kernel does not drive, which is a check's business and not a discovery's.
//!
//! Why not read the tree lazily, per driver: the tree lives in the loader's
//! direct map, which stops being the address space the kernel runs in once
//! `paging::install` returns. Reading it at that one moment is the only time it
//! is guaranteed reachable, and four addresses are cheaper to keep than the
//! blob is to keep alive.

use core::sync::atomic::{AtomicUsize, Ordering};

use mpos_bootinfo::BootInfo;
use mpos_fdt as fdt;

use super::gic;
use super::pl011;
use super::pl031;

/// The console's physical address, or 0 while the tree has not been read.
static UART: AtomicUsize = AtomicUsize::new(0);
/// The interrupt controller's redistributor region (GICv3), likewise.
static GIC_REDIST: AtomicUsize = AtomicUsize::new(0);
/// The interrupt controller's distributor, likewise.
static GIC_DIST: AtomicUsize = AtomicUsize::new(0);
/// The interrupt controller's CPU interface, likewise.
static GIC_CPU: AtomicUsize = AtomicUsize::new(0);
/// The real-time clock, likewise.
static RTC: AtomicUsize = AtomicUsize::new(0);
/// The interrupt controller's version: 0 unread, 2 GICv2, 3 GICv3.
static GIC_VERSION: AtomicUsize = AtomicUsize::new(0);

/// What the tree said, as it was read. Kept out of the statics until
/// [`install`] so the caller can print the line - discovery happens before the
/// console is configured at the address discovery chose, so the answer has to
/// travel a little before it can be said.
#[derive(Clone, Copy)]
pub(super) struct Found {
    pub uart: Option<usize>,
    pub gic_dist: Option<usize>,
    pub gic_cpu: Option<usize>,
    /// The redistributor region, when the tree named a GICv3 (`None` for a
    /// GICv2, whose per-CPU interface is a memory frame instead).
    pub gic_redist: Option<usize>,
    /// The controller's version as the tree named it: 2 or 3.
    pub gic_version: u8,
    pub rtc: Option<usize>,
    /// Whether there was a tree at all: the difference between "the firmware
    /// did not describe this machine" and "it did, and left a device out".
    pub tree: bool,
}

/// Read the record's device tree for the four addresses this machine drives.
///
/// Never fails: an absent tree, an unreadable one, or one missing a node all
/// answer `None` for the devices they do not name, and the drivers keep their
/// compiled-in answers.
pub(super) fn read(info: &BootInfo) -> Found {
    let Some(bytes) = info.dtb else {
        return Found {
            uart: None,
            gic_dist: None,
            gic_cpu: None,
            gic_redist: None,
            gic_version: 2,
            rtc: None,
            tree: false,
        };
    };
    let Ok(tree) = fdt::Fdt::new(bytes) else {
        return Found {
            uart: None,
            gic_dist: None,
            gic_cpu: None,
            gic_redist: None,
            gic_version: 2,
            rtc: None,
            tree: true,
        };
    };

    /// The `nth` window of `compatible`, as a physical address. The size is
    /// dropped: every one of these devices is reached by its base alone, and
    /// the device window maps whichever 64 KiB frame the address falls in.
    fn address(tree: &fdt::Fdt<'_>, compatible: &str, nth: usize) -> Option<usize> {
        match tree.reg_of(compatible, nth) {
            Ok(Some((base, _))) if base != 0 => Some(base as usize),
            _ => None,
        }
    }

    // Two controllers are possible and the tree says which: `arm,gic-v3` has a
    // distributor and a *redistributor region* (per-CPU frames, one stride
    // each); `arm,cortex-a15-gic` has a distributor and a CPU interface frame.
    // The compatible string is the machine's fact, so it is read here rather
    // than guessed from what a register happens to contain.
    let (dist, cpu, redist, version) =
        if tree.find_compatible("arm,gic-v3").ok().flatten().is_some() {
            (
                address(&tree, "arm,gic-v3", 0),
                None,
                address(&tree, "arm,gic-v3", 1),
                3u8,
            )
        } else {
            (
                address(&tree, "arm,cortex-a15-gic", 0),
                address(&tree, "arm,cortex-a15-gic", 1),
                None,
                2u8,
            )
        };

    Found {
        uart: address(&tree, "arm,pl011", 0),
        gic_dist: dist,
        gic_cpu: cpu,
        gic_redist: redist,
        gic_version: version,
        rtc: address(&tree, "arm,pl031", 0),
        tree: true,
    }
}

/// Use what [`read`] answered. Called once, before the console is brought up.
pub(super) fn install(found: &Found) {
    for (slot, value) in [
        (&UART, found.uart),
        (&GIC_DIST, found.gic_dist),
        (&GIC_CPU, found.gic_cpu),
        (&RTC, found.rtc),
        (&GIC_REDIST, found.gic_redist),
        (&GIC_VERSION, Some(found.gic_version as usize)),
    ] {
        if let Some(value) = value {
            slot.store(value, Ordering::Relaxed);
        }
    }
}

/// The console's address: the tree's, or the compiled-in one for a machine
/// whose record carries no tree.
pub fn uart() -> Option<usize> {
    match UART.load(Ordering::Relaxed) {
        0 => None,
        value => Some(value),
    }
}

/// The interrupt controller's distributor.
pub fn gic_dist() -> Option<usize> {
    match GIC_DIST.load(Ordering::Relaxed) {
        0 => None,
        value => Some(value),
    }
}

/// The interrupt controller's CPU interface.
pub fn gic_cpu() -> Option<usize> {
    match GIC_CPU.load(Ordering::Relaxed) {
        0 => None,
        value => Some(value),
    }
}

/// The interrupt controller's version: 3 when the tree named a GICv3, 2
/// otherwise (and 2 when there was no tree - the constant this port shipped
/// with before the tree was read at all).
pub fn gic_version() -> u8 {
    match GIC_VERSION.load(Ordering::Relaxed) {
        0 => 2,
        value => value as u8,
    }
}

/// The redistributor region, when the controller is a GICv3.
pub fn gic_redist() -> Option<usize> {
    match GIC_REDIST.load(Ordering::Relaxed) {
        0 => None,
        value => Some(value),
    }
}

/// The real-time clock.
pub fn rtc() -> Option<usize> {
    match RTC.load(Ordering::Relaxed) {
        0 => None,
        value => Some(value),
    }
}

/// Say what the tree answered, and where that leaves each driver - the
/// evidence line for this stage, on the wire where the rest of the boot's are.
///
/// The comparison against the compiled-in constants is printed rather than
/// asserted: on the machine this kernel was developed on the two agree, and on
/// a board they need not - which is the whole point of reading the tree. A
/// *disagreement* is not a failure, it is the stage working.
pub(super) fn report(found: &Found) {
    use core::fmt::Write;

    let mut out = pl011::Writer;
    if !found.tree {
        let _ = writeln!(
            out,
            "discovery: no device tree in the record; the compiled-in addresses \
             are what this machine is (console {:#x}, GIC {:#x}/{:#x}, clock {:#x})",
            pl011::PHYS,
            gic::DIST_PHYS,
            gic::CPU_PHYS,
            pl031::PHYS,
        );
        return;
    }

    /// How one answer stands against the compiled-in constant: what the driver
    /// is using, and where it came from.
    fn described(value: Option<usize>, fallback: usize) -> (usize, &'static str) {
        match value {
            Some(address) if address == fallback => {
                (address, "the tree's, and it agrees with the constant")
            }
            Some(address) => (address, "the tree's, which is not the compiled-in constant"),
            None => (
                fallback,
                "not in the tree; the compiled-in constant is used",
            ),
        }
    }

    let (uart, uart_note) = described(found.uart, pl011::PHYS);
    let (dist, dist_note) = described(found.gic_dist, gic::DIST_PHYS);
    let (rtc, rtc_note) = described(found.rtc, pl031::PHYS);
    let _ = writeln!(out, "discovery: console {uart:#x} ({uart_note})");
    if found.gic_version == 3 {
        let (redist, redist_note) = described(found.gic_redist, super::gicv3::REDIST_PHYS);
        let _ = writeln!(
            out,
            "discovery: GICv3 distributor {dist:#x} ({dist_note}), redistributors at {redist:#x} ({redist_note})",
        );
    } else {
        let (cpu, cpu_note) = described(found.gic_cpu, gic::CPU_PHYS);
        let _ = writeln!(
            out,
            "discovery: GICv2 distributor {dist:#x} ({dist_note}), CPU interface {cpu:#x} ({cpu_note})",
        );
    }
    let _ = writeln!(out, "discovery: clock {rtc:#x} ({rtc_note})");
}
