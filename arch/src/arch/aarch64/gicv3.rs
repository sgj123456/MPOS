//! GICv3, as a real board wires it: a distributor plus **per-CPU
//! redistributors**, and a CPU interface that is *system registers* rather than
//! a second MMIO frame.
//!
//! This is the same controller family as [`super::gic`]'s GICv2 and a different
//! mechanism, which is why it is a second file and not a second `if`. Three
//! differences decide the shape of everything below:
//!
//! * **The CPU interface is not memory.** `ICC_*_EL1` system registers replace
//!   the 64 KiB frame at `0x0801_0000`: the acknowledge, the end-of-interrupt,
//!   the priority mask and the group enable are all `mrs`/`msr`. The interface
//!   itself is switched on by `ICC_SRE_EL1.SRE`, and until that bit reads back
//!   set no `ICC_*` access means anything.
//! * **Private interrupts live per CPU.** SGIs and PPIs (INTID 0..32) are
//!   enabled, grouped and prioritised in the *redistributor*, one 128 KiB
//!   region per core (a 64 KiB RD frame and a 64 KiB SGI frame). The timer's
//!   lines are PPIs - 30 and 27 - so on this machine they are redistributor
//!   bits, not distributor bits, and a driver that wrote them to `GICD_ISENABLER`
//!   the way the GICv2 code does would arm nothing and see no error.
//! * **Routing is affinity based.** An SPI is delivered to the core its
//!   `GICD_IROUTER` names; the reset value is affinity 0.0.0.0, which is this
//!   uniprocessor's own, so nothing is written here. A multiprocessor port
//!   writes it, and this comment is where that is named rather than assumed.
//!
//! What is measured and what is not. The addresses come from the device tree
//! (`discovery`): `arm,gic-v3`'s first window is the distributor and its second
//! is the redistributor region, one `0x2_0000` stride per core. The register
//! offsets and the `ICC_*` names are the architecture's (GICv3/v4 ARM IHI 0069).
//! The gate's machine is `-machine virt,gic-version=2` because that is what this
//! port has always booted; a `gic-version=3` run is the experiment that measures
//! this file, and `docs/notes/` §15.46 records what it showed.

use core::arch::asm;
use core::hint::spin_loop;

use super::{discovery, gic, paging};

/// The redistributor region's physical address on the machine this file was
/// written for: QEMU's `virt` `gic-version=3`, where the tree's `arm,gic-v3`
/// node names `gicr@80a0000`. [`discovery`] supplies the tree's answer; this is
/// the fallback for a record without one.
pub const REDIST_PHYS: usize = 0x080a_0000;

/// The SGI frame's offset inside a core's redistributor stride of `0x2_0000`
/// (a 64 KiB RD frame, then a 64 KiB SGI frame); a multiprocessor port adds one
/// stride per core.
const SGI_OFFSET: usize = 0x0001_0000;

/// Distributor control: affinity routing, and group 1 (an IRQ) enabled.
///
/// `ARE_NS` (bit 4) is what makes the distributor use affinity routing at all;
/// without it the distributor is in the GICv2 compatibility mode this kernel's
/// other file drives, and the redistributors are unreachable. `EnableGrp1NS`
/// (bit 1) is the group an IRQ is delivered in.
const GICD_CTLR_ARE_NS: u32 = 1 << 4;
const GICD_CTLR_ENABLE_G1NS: u32 = 1 << 1;

/// Distributor registers this file writes.
const GICD_CTLR: usize = 0x0000;
const GICD_IGROUPR: usize = 0x0080;
const GICD_ISENABLER: usize = 0x0100;
const GICD_ICENABLER: usize = 0x0180;
const GICD_IPRIORITYR: usize = 0x0400;
const GICD_IGRPMODR: usize = 0x0d00;

/// Redistributor registers.
const GICR_CTLR: usize = 0x0000;
const GICR_WAKER: usize = 0x0014;
/// `GICR_WAKER.ProcessorSleep`: set while this core's redistributor is asleep.
const GICR_WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
/// `GICR_WAKER.ChildrenAsleep`: the hardware clears it when awake.
const GICR_WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;

/// The SGI frame's registers, at `SGI_OFFSET` into the redistributor.
const GICR_IGROUPR0: usize = 0x0080;
const GICR_ISENABLER0: usize = 0x0100;
const GICR_ICENABLER0: usize = 0x0180;
const GICR_IPRIORITYR: usize = 0x0400;
const GICR_IGRPMODR0: usize = 0x0d00;

/// The physical address of the redistributor region: the tree's answer, or the
/// constant above for a record that carried no tree.
fn redist_phys() -> usize {
    discovery::gic_redist().unwrap_or(REDIST_PHYS)
}

/// One core's stride through the redistributor region: its 64 KiB RD frame and
/// the 64 KiB SGI frame after it.
const REDIST_STRIDE: usize = 0x0002_0000;

/// `GICR_TYPER`: the frame's affinity in the high word, `Last` in bit 4 of the
/// low one. With one core the first frame *was* this core; with several, the
/// frame that names it is the one whose hot lines a wake-up must go through.
const GICR_TYPER: usize = 0x0008;

/// This core's redistributor RD frame, found by the affinity it names.
///
/// The scan stops at the frame whose `Last` bit is set, so a machine whose
/// region does not name this core falls back to the first frame rather than
/// reading past the region.
fn own_rd() -> usize {
    let base = redist_phys();
    let me = super::smp::processor_id();
    let mut frame = base;
    for _ in 0..16 {
        let low = read(frame, GICR_TYPER);
        let high = read(frame, GICR_TYPER + 4);
        if (high & 0x00ff_ffff) == me {
            return frame;
        }
        if low & (1 << 4) != 0 {
            break;
        }
        frame += REDIST_STRIDE;
    }
    base
}

/// This core's SGI frame, the one that owns INTID 0..32.
fn own_sgi() -> usize {
    own_rd() + SGI_OFFSET
}

/// This core's SGI frame: the frame that owns INTID 0..32.
fn sgi() -> usize {
    own_sgi()
}

fn at(phys: usize, offset: usize) -> *mut u32 {
    (paging::DEVICE_VIRT + (phys - paging::DEVICE_PHYS) + offset) as *mut u32
}

fn read(phys: usize, offset: usize) -> u32 {
    // SAFETY: every address handed to this function is a register of a device
    // inside the window `paging` maps as device memory before this file runs.
    unsafe { core::ptr::read_volatile(at(phys, offset)) }
}

fn write(phys: usize, offset: usize, value: u32) {
    // SAFETY: as `read`.
    unsafe { core::ptr::write_volatile(at(phys, offset), value) };
}

/// Read a system register by its architectural name.
macro_rules! read_sys {
    ($name:literal) => {{
        let value: u64;
        // SAFETY: the register is named by the architecture and this machine is
        // at EL1 with the system register interface enabled by `init`.
        unsafe { asm!(concat!("mrs {}, ", $name), out(reg) value, options(nomem, nostack, preserves_flags)) };
        value
    }};
}

/// Write a system register by its architectural name.
macro_rules! write_sys {
    ($name:literal, $value:expr) => {{
        let value: u64 = $value;
        // SAFETY: as `read_sys`.
        unsafe { asm!(concat!("msr ", $name, ", {}"), in(reg) value, options(nomem, nostack, preserves_flags)) };
    }};
}

fn isb() {
    // SAFETY: a barrier; it has no operands and touches no memory.
    unsafe { asm!("isb", options(nomem, nostack, preserves_flags)) };
}

/// One interrupt's priority byte, in whichever frame owns it: the SGI frame for
/// INTID below 32, the distributor for the shared ones.
fn set_priority(intid: u32, priority: u8) {
    let (frame, base) = if intid < 32 {
        (sgi(), GICR_IPRIORITYR)
    } else {
        (dist(), GICD_IPRIORITYR)
    };
    let word = base + (intid as usize & !3);
    let shift = (intid % 4) * 8;
    let old = read(frame, word);
    let new = (old & !(0xff << shift)) | ((priority as u32) << shift);
    write(frame, word, new);
}

/// One interrupt's group: 1 (Group 1, an IRQ). Written with a bit set, so an
/// adjacent interrupt's byte is not disturbed.
fn set_group(intid: u32) {
    let (frame, group, modr) = if intid < 32 {
        (sgi(), GICR_IGROUPR0, GICR_IGRPMODR0)
    } else {
        (dist(), GICD_IGROUPR, GICD_IGRPMODR)
    };
    let word = group + 4 * (intid / 32) as usize;
    let bit = 1 << (intid % 32);
    write(frame, word, read(frame, word) | bit);
    // Group 1 *secure* is the other half of the pair; a Group 1 non-secure line
    // must have this bit clear. Written rather than assumed, because a boot
    // loader is allowed to leave it set.
    let mode = modr + 4 * (intid / 32) as usize;
    write(frame, mode, read(frame, mode) & !bit);
}

fn dist() -> usize {
    gic::dist_phys()
}

pub fn init() {
    // (2) The distributor: affinity routing on, group 1 enabled. Written in one
    // store because the two bits are the controller's mode, not two states.
    write(dist(), GICD_CTLR, 0);
    write(dist(), GICD_CTLR, GICD_CTLR_ARE_NS | GICD_CTLR_ENABLE_G1NS);
    init_core();
}

/// The half of the interface that belongs to **this** core: the redistributor's
/// wake, its private lines, and the CPU interface. A started processor calls
/// this before it enables interrupts; the boot processor's `init` calls it
/// after the distributor's one-time programming.
pub fn init_core() {
    // (1) The system register interface. SRE is the bit that makes every
    // `ICC_*` access below legal; DIB/DFB are allowed but not required.
    let sre = read_sys!("ICC_SRE_EL1");
    write_sys!("ICC_SRE_EL1", sre | 0b111);
    isb();
    if read_sys!("ICC_SRE_EL1") & 1 == 0 {
        // Without SRE the CPU interface is memory this machine does not have,
        // and every write below goes nowhere. Say so and stop rather than run a
        // machine whose interrupts silently never arrive.
        gic::report_failure(
            "GICv3: ICC_SRE_EL1.SRE did not stay set; no system register interface",
        );
    }

    // (3) This core's redistributor awake. `ProcessorSleep` clear is the
    // request; `ChildrenAsleep` clear is the hardware saying it has happened.
    // `own_rd()`, not the region's first frame: the boot processor's `init`
    // calls this function too, but a started core reaches it on its own
    // affinity, and waking core 0's frame from core 1 leaves core 1's asleep -
    // a redistributor that accepts configuration and delivers nothing. This is
    // the same frame `own_sgi()` already uses for this core's SGIs, so the
    // affinity scan itself is measured by every posted job an AP answers.
    let rd = own_rd();
    let waker = read(rd, GICR_WAKER) & !GICR_WAKER_PROCESSOR_SLEEP;
    write(rd, GICR_WAKER, waker);
    let mut spins = 0u32;
    while read(rd, GICR_WAKER) & GICR_WAKER_CHILDREN_ASLEEP != 0 {
        spin_loop();
        spins += 1;
        if spins == 1_000_000 {
            gic::report_failure(
                "GICv3: the redistributor never woke (GICR_WAKER.ChildrenAsleep stayed set)",
            );
        }
    }
    // Its control frame is not used (no LPIs), but a zeroed CTLR is the awake
    // state on this model rather than whatever a loader left.
    write(rd, GICR_CTLR, 0);

    // (4) The private lines: all of INTID 0..32 are Group 1, and the two this
    // kernel drives are configured now and enabled where the driver wants them
    // - the timer immediately (nothing runs without a clock), the serial later
    // (its handler hands bytes to a console tty that does not exist yet).
    write(sgi(), GICR_IGROUPR0, u32::MAX);
    write(sgi(), GICR_IGRPMODR0, 0);
    set_priority(gic::TIMER_INTID, 0x80);
    set_priority(gic::VTIMER_INTID, 0x80);
    enable(gic::VTIMER_INTID);
    enable(gic::TIMER_INTID);
    // The wake-up a posted job rides: an SGI, so it costs a private frame's
    // enable bit and nothing in the distributor.
    enable(gic::IPI_INTID);

    // The console's line is an SPI, so its group and priority live in the
    // distributor even though it is the same wire.
    set_group(gic::SERIAL_INTID);
    set_priority(gic::SERIAL_INTID, 0x80);

    // (5) The CPU interface. `PMR` accepts every priority (a lower mask would
    // swallow the timer's 0x80 as well), `BPR1` 0 leaves the binary point at
    // the bottom, `CTLR` 0 is EOI mode 0 (one write retires an interrupt), and
    // `IGRPEN1` is the door an IRQ comes through. The barrier is what makes the
    // enable visible to the interrupt logic before the next instruction.
    write_sys!("ICC_PMR_EL1", 0xff);
    write_sys!("ICC_BPR1_EL1", 0);
    write_sys!("ICC_CTLR_EL1", 0);
    write_sys!("ICC_IGRPEN1_EL1", 1);
    isb();
}

/// Configure `intid` for delivery: Group 1 and priority, the same pair the two
/// known lines get at bring-up.
pub fn configure_line(intid: u32) {
    set_group(intid);
    set_priority(intid, 0x80);
}

/// Let `intid` be delivered.
pub fn enable(intid: u32) {
    if intid < 32 {
        write(sgi(), GICR_ISENABLER0, 1 << intid);
    } else {
        let word = GICD_ISENABLER + 4 * (intid / 32) as usize;
        write(dist(), word, 1 << (intid % 32));
    }
}

/// Stop `intid` being delivered.
pub fn disable(intid: u32) {
    if intid < 32 {
        write(sgi(), GICR_ICENABLER0, 1 << intid);
    } else {
        let word = GICD_ICENABLER + 4 * (intid / 32) as usize;
        write(dist(), word, 1 << (intid % 32));
    }
}

/// Whether `intid` is enabled, read back from the frame that owns it.
pub fn is_enabled(intid: u32) -> bool {
    let (frame, offset, word) = if intid < 32 {
        (sgi(), GICR_ISENABLER0, 0usize)
    } else {
        (dist(), GICD_ISENABLER, 4 * (intid / 32) as usize)
    };
    read(frame, offset + word) & (1 << (intid % 32)) != 0
}

/// Which interrupt was taken, or [`gic::SPURIOUS`].
pub fn acknowledge() -> u32 {
    // IAR1 reports the group 1 interrupt; the INTID is the low 24 bits and 1023
    // is the spurious answer when there is nothing to take.
    read_sys!("ICC_IAR1_EL1") as u32 & 0x00ff_ffff
}

/// Retire an acknowledged interrupt so the controller may deliver the next.
pub fn end_of_interrupt(intid: u32) {
    write_sys!("ICC_EOIR1_EL1", intid as u64);
}

/// The registers a failed bring-up needs, in [`gic::State`]'s field meanings.
pub fn state() -> gic::State {
    gic::State {
        dist_control: read(dist(), GICD_CTLR),
        // The per-CPU enable word: on this controller INTID 0..32 live in the
        // redistributor, and that is the word a stuck timer sits in.
        enabled0: read(sgi(), GICR_ISENABLER0),
        cpu_control: read_sys!("ICC_CTLR_EL1") as u32,
        priority_mask: read_sys!("ICC_PMR_EL1") as u32,
        highest_pending: read_sys!("ICC_HPPIR1_EL1") as u32 & 0x00ff_ffff,
    }
}

/// Send `intid` to the core whose MPIDR affinity is `id`.
///
/// `ICC_SGI1R_EL1` carries the target list for one Aff0 value plus the Aff1..3
/// of the target's cluster, so a core is named by its affinity and not by an
/// index. Returns `false` for an affinity this encoding cannot name (Aff3 is
/// zero on every machine this port has run on, and a non-zero one would need
/// `ICC_SGI1R_EL1`'s 1-of-N form).
pub fn send_sgi(id: u32, intid: u32) -> bool {
    let aff0 = id & 0xff;
    let aff1 = (id >> 8) & 0xff;
    let aff2 = (id >> 16) & 0xff;
    if (id >> 24) & 0xff != 0 {
        return false;
    }
    // [15:0] target list (bit N = Aff0 N), [23:16] IntID, [39:32] Aff1,
    // [47:40] Aff2.
    let value =
        (1u64 << aff0) | ((intid as u64) << 24) | ((aff1 as u64) << 32) | ((aff2 as u64) << 40);
    write_sys!("ICC_SGI1R_EL1", value);
    isb();
    true
}
