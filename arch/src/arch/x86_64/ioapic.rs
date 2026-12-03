//! The I/O APIC: where a *wired* interrupt is told which vector to raise.
//!
//! Message-signalled interrupts bypass this controller - a device writes to
//! the local APIC's address window and the vector is raised, which is how
//! every virtio device and the block completions arrive. What is left on
//! wires is the other half of the machine: the PS/2 keyboard, the RTC's
//! alarm, serial ports beyond COM1, an HPET routed as an ISA line - and the
//! controller that delivers them is described by the MADT, the same table
//! that names the local APIC.
//!
//! [`crates/acpi`] reads that table (`parse_madt`, and its `isa_route` /
//! `ioapic_for` questions, host-tested); this module is the machine's half.
//! [`discover`] walks the firmware's tables once at boot - reads only, through
//! the direct map - and stores what it found; the register files are mapped
//! lazily at the first route, because `hal::map_mmio_window` needs the
//! kernel's page tables, which do not exist until after `init_interrupts` (the
//! same order `lapic::init` defers for).
//!
//! What does **not** change: the tick and COM1 stay on the remapped 8259.
//! The PIT's line is the scheduler's clock and the serial line is the
//! console's input, both working on every machine the kernel boots today;
//! moving them to the I/O APIC buys nothing on one core and risks both on a
//! machine whose firmware left the PIC as the only path that works. The I/O
//! APIC is therefore for the lines after these: a driver routes its own
//! device's line with [`route_isa`] and opens it with [`set_masked_isa`], and
//! its handler ends the interrupt with `lapic::eoi`, exactly like a
//! message-signalled one.
//!
//! What stays out on purpose: PCI pin interrupts. Their routing lives in the
//! firmware's `_PRT` package - AML - and every PCI device this kernel drives
//! uses MSI/MSI-X, so a wired PCI line has no consumer. The boundary is named
//! rather than half-implemented: a device that must be driven by pin
//! interrupt needs a `_PRT` reader first.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use mpos_bootinfo::BootInfo;

/// The register select: the low byte names which register `IOWIN` reads and
/// writes, which is how a handful of ports reach every register the
/// controller has.
const IOREGSEL: usize = 0x00;
const IOWIN: usize = 0x10;

/// The first redirection entry: the table starts at `0x10` and strides by
/// two registers per input, low dword then high.
const REG_ENTRY_BASE: u32 = 0x10;

/// A redirection entry's fields, in its low dword: the polarity, the trigger
/// and the mask. The vector lives in the low byte and the destination APIC ID
/// in the high dword's byte 24 - written by the caller as the destination
/// first, so a delivery the low dword's write allows already knows where to
/// go.
const ENTRY_POLARITY_LOW: u32 = 1 << 13;
const ENTRY_TRIGGER_LEVEL: u32 = 1 << 15;
const ENTRY_MASKED: u32 = 1 << 16;

/// The largest root table, the largest single table, and the largest count of
/// controllers this walk will carry - the same caps `src/drivers/pci.rs`'s
/// walker keeps, for the same reason: the lengths came from the firmware.
const MAX_IOAPICS: usize = 4;

static DISCOVERED: AtomicBool = AtomicBool::new(false);
static CONTROLLER_COUNT: AtomicUsize = AtomicUsize::new(0);
static CONTROLLER_PHYS: [AtomicU64; MAX_IOAPICS] = [const { AtomicU64::new(0) }; MAX_IOAPICS];
static CONTROLLER_GSI_BASE: [AtomicU32; MAX_IOAPICS] = [const { AtomicU32::new(0) }; MAX_IOAPICS];
static CONTROLLER_MAPPED: [AtomicUsize; MAX_IOAPICS] = [const { AtomicUsize::new(0) }; MAX_IOAPICS];

/// ISA line `irq`'s route, packed `gsi | level << 32 | active_low << 33`.
///
/// One atomic per line rather than a lock, because the writers all ran at
/// boot and the readers are a driver's unmask on a line that driver owns -
/// and because a route read in interrupt context must never wait.
static ISA_ROUTE: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];

/// Walk the firmware's ACPI tables for the MADT and record what it names.
///
/// Idempotent: the first call wins and the rest return. Reads only - nothing
/// is programmed here, because the register files cannot be mapped yet (the
/// kernel's tables are not installed) and because nothing needs them until a
/// driver asks for its line.
///
/// Two side effects beside the controllers themselves: the ISA routes stand
/// filled in (the identity route under every line, the table's answer over
/// it), and the MADT's LAPIC base, when it names one, is handed to
/// `lapic::note_base` - the MSR's base field is only meaningful while the
/// APIC's global enable is set, and this is the one place the firmware's own
/// word about the address exists before anything has enabled anything.
pub fn discover(info: &BootInfo) {
    if DISCOVERED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(madt) = find_madt(info) else {
        super::print_args(format_args!(
            "ioapic: the MADT is absent; wired lines stay on the 8259\n"
        ));
        return;
    };
    let count = madt.ioapics.len().min(MAX_IOAPICS);
    CONTROLLER_COUNT.store(count, Ordering::Relaxed);
    for (index, io) in madt.ioapics.iter().enumerate().take(MAX_IOAPICS) {
        CONTROLLER_PHYS[index].store(io.address, Ordering::Relaxed);
        CONTROLLER_GSI_BASE[index].store(io.gsi_base, Ordering::Relaxed);
    }
    if madt.ioapics.len() > MAX_IOAPICS {
        super::print_args(format_args!(
            "ioapic: {} controllers named, the first {} carried\n",
            madt.ioapics.len(),
            MAX_IOAPICS
        ));
    }
    for irq in 0..16u8 {
        ISA_ROUTE[irq as usize].store(pack(madt.isa_route(irq)), Ordering::Relaxed);
    }
    if madt.local_interrupt_address != 0 {
        super::lapic::note_base(madt.local_interrupt_address as usize);
    }
    if count == 0 {
        super::print_args(format_args!(
            "ioapic: the MADT names no controller; wired lines stay on the 8259\n"
        ));
        return;
    }
    let first = CONTROLLER_GSI_BASE[0].load(Ordering::Relaxed);
    let last = first + mpos_acpi::ENTRIES_PER_IOAPIC - 1;
    super::print_args(format_args!(
        "ioapic: {count} controller(s), gsi {first}..={last}; isa:",
    ));
    let mut named = 0usize;
    for override_entry in madt
        .overrides
        .iter()
        .filter(|o| o.bus == 0 && o.source < 16)
    {
        let route = madt.isa_route(override_entry.source);
        if route.gsi == override_entry.source as u32 && !route.level && !route.active_low {
            continue;
        }
        if named == 4 {
            super::print_args(format_args!(" …"));
            break;
        }
        super::print_args(format_args!(
            " {}->{} {}-{}",
            override_entry.source,
            route.gsi,
            if route.level { "level" } else { "edge" },
            if route.active_low { "low" } else { "high" },
        ));
        named += 1;
    }
    super::print_args(format_args!("\n"));
}

/// Whether the MADT named any controller at all.
pub fn present() -> bool {
    CONTROLLER_COUNT.load(Ordering::Relaxed) != 0
}

/// Route ISA line `irq` to `vector`, through the controller the MADT named,
/// entering masked.
///
/// `true` is the route taken; `false` means this machine has no controller
/// that owns the line's global interrupt, and the caller's fallback is the
/// 8259. The destination is written first and the entry enters masked, so
/// nothing is delivered until [`set_masked_isa`] opens it - and the handler
/// that serves the vector ends the interrupt with `lapic::eoi`, because a
/// wired delivery through the I/O APIC is in service in the *local* APIC.
pub fn route_isa(irq: u8, vector: u8) -> bool {
    let route = unpack(ISA_ROUTE[(irq & 0x0f) as usize].load(Ordering::Relaxed));
    let Some(index) = controller_for(route.gsi) else {
        return false;
    };
    let Some(base) = mapped(index) else {
        return false;
    };
    let gsi_base = CONTROLLER_GSI_BASE[index].load(Ordering::Relaxed);
    let entry = REG_ENTRY_BASE + (route.gsi - gsi_base) * 2;
    // Destination first: an entry that could deliver before it had a place to
    // go would be a race, and the masked low dword never delivers early.
    write_reg(base, entry + 1, (super::lapic::hardware_id() as u32) << 24);
    let low = vector as u32
        | if route.active_low {
            ENTRY_POLARITY_LOW
        } else {
            0
        }
        | if route.level { ENTRY_TRIGGER_LEVEL } else { 0 }
        | ENTRY_MASKED;
    write_reg(base, entry, low);
    true
}

/// Open or close the routed line.
///
/// The complement of [`route_isa`], asked by the same caller: a driver masks
/// its own line around quiescing its device and unmasks it after, and the
/// entry is read back and rewritten so the polarity and trigger the route
/// carried are never restated by a second writer that could drift.
pub fn set_masked_isa(irq: u8, masked: bool) -> bool {
    let route = unpack(ISA_ROUTE[(irq & 0x0f) as usize].load(Ordering::Relaxed));
    let Some(index) = controller_for(route.gsi) else {
        return false;
    };
    let Some(base) = mapped(index) else {
        return false;
    };
    let gsi_base = CONTROLLER_GSI_BASE[index].load(Ordering::Relaxed);
    let entry = REG_ENTRY_BASE + (route.gsi - gsi_base) * 2;
    let low = read_reg(base, entry);
    let next = if masked {
        low | ENTRY_MASKED
    } else {
        low & !ENTRY_MASKED
    };
    write_reg(base, entry, next);
    true
}

/// The controller whose inputs cover `gsi`.
fn controller_for(gsi: u32) -> Option<usize> {
    let count = CONTROLLER_COUNT.load(Ordering::Relaxed);
    (0..count).find(|index| {
        let base = CONTROLLER_GSI_BASE[*index].load(Ordering::Relaxed);
        gsi >= base && gsi < base + mpos_acpi::ENTRIES_PER_IOAPIC
    })
}

/// The controller's register file, mapped once and remembered.
fn mapped(index: usize) -> Option<usize> {
    let known = CONTROLLER_MAPPED[index].load(Ordering::Relaxed);
    if known != 0 {
        return Some(known);
    }
    let phys = CONTROLLER_PHYS[index].load(Ordering::Relaxed);
    if phys == 0 {
        return None;
    }
    let base = crate::hal::map_mmio_window(phys as usize, 0x1000)?;
    CONTROLLER_MAPPED[index].store(base, Ordering::Relaxed);
    Some(base)
}

fn write_reg(base: usize, register: u32, value: u32) {
    // SAFETY: `base` is the controller's own register file, mapped by
    // `map_mmio_window` as device memory, and `register` is one of its
    // registers; nothing here can fault that the mapping did not already
    // prove impossible.
    unsafe { ((base + IOREGSEL) as *mut u32).write_volatile(register) };
    // SAFETY: as above - `IOWIN` is the register the select names.
    unsafe { ((base + IOWIN) as *mut u32).write_volatile(value) };
}

fn read_reg(base: usize, register: u32) -> u32 {
    // SAFETY: as `write_reg` - the select names the register, the window
    // reads it.
    unsafe { ((base + IOREGSEL) as *mut u32).write_volatile(register) };
    unsafe { ((base + IOWIN) as *const u32).read_volatile() }
}

fn pack(route: mpos_acpi::IsaRoute) -> u64 {
    route.gsi as u64 | (route.level as u64) << 32 | (route.active_low as u64) << 33
}

fn unpack(packed: u64) -> mpos_acpi::IsaRoute {
    mpos_acpi::IsaRoute {
        gsi: packed as u32,
        level: packed >> 32 & 1 != 0,
        active_low: packed >> 33 & 1 != 0,
    }
}

/// Whether the keyboard's line was routed through the I/O APIC rather than
/// left on the 8259 - set once, at the first unmask, and read by the
/// handler's EOI, which must land on the controller that delivered.
static KEYBOARD_ROUTED: AtomicBool = AtomicBool::new(false);

/// Record that the keyboard's line took the I/O APIC route.
pub fn note_keyboard_routed() {
    KEYBOARD_ROUTED.store(true, Ordering::Relaxed);
}

/// Whether the keyboard's line is on the I/O APIC. Read from the interrupt
/// handler, which is why it is an atomic and not a lock.
pub fn keyboard_routed() -> bool {
    KEYBOARD_ROUTED.load(Ordering::Relaxed)
}

/// The MADT, walked from the root pointer the loader handed over.
fn find_madt(info: &BootInfo) -> Option<mpos_acpi::Madt> {
    mpos_acpi::parse_madt(super::acpi::find_table(info, mpos_acpi::MADT_SIGNATURE)?)
}
