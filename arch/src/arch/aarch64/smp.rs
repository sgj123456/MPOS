//! The processors the device tree names.
//!
//! One `cpu@<unit>` node per core, each with its MPIDR affinity in `reg`; that
//! is the firmware's whole description of the machine's processor set (there
//! is no MADT on this side). Only the list leaves this module - see
//! [`crate::smp`] for what the kernel does with it.

use alloc::vec::Vec;
use core::sync::atomic::AtomicU32;
use mpos_bootinfo::BootInfo;

/// The MPIDR affinity of the processor running this call.
///
/// `MPIDR_EL1`'s Aff0/Aff1/Aff2 bytes are the same numbering the tree's `reg`
/// values carry, narrowed to the three bytes [`processors`] keeps.
pub fn processor_id() -> u32 {
    let id: u64;
    // SAFETY: MPIDR_EL1 is a read-only identification register readable at EL1.
    unsafe { core::arch::asm!("mrs {id}, mpidr_el1", id = out(reg) id, options(nomem, nostack)) };
    (id & 0x00ff_ffff) as u32
}

/// Every processor the tree's `cpu@` nodes name, in tree order.
///
/// The id is the MPIDR affinity the node's `reg` carries, narrowed to the three
/// affinity bytes this kernel can compare - `cpu@0`, `cpu@1`, ... on the
/// machines this port runs on. A node without a `reg` is skipped: a processor
/// nothing names cannot be started or counted.
pub fn processors(info: &BootInfo) -> Vec<u32> {
    let Some(bytes) = info.dtb else {
        return Vec::new();
    };
    let Ok(tree) = mpos_fdt::Fdt::new(bytes) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    let _ = tree.each(
        |node| node.name().starts_with("cpu@"),
        |node| {
            if let Some((reg, _size)) = node.reg().next() {
                ids.push((reg & 0x00ff_ffff) as u32);
            }
            true
        },
    );
    ids
}

// ---------------------------------------------------------------------------
// PSCI `CPU_ON`: starting the cores the tree names
// ---------------------------------------------------------------------------

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// How many processors a bring-up keeps a hand-off page for.
const MAX_AP: usize = 8;

/// What each core's stub actually reached, kept past [`start`]'s report.
///
/// The hand-off pages are the firmware's frames, one per core, and the boot's
/// own report prints them read *after* a fixed wait - which is a reading of the
/// moment, not of the boot. A core that lands a millisecond later prints the
/// same zero as a core that never lands, and that is the ambiguity the silent
/// stops of this port's bring-up kept leaving (`docs/notes/` §13.16). So the
/// stage is copied here (5 = the kernel's landing code returned, written by
/// [`note_landed`]), and the boot's own check reads this word instead.
pub const STAGE_NEVER: u32 = 0;
pub const STAGE_LANDED: u32 = 5;
static REACHED: [AtomicU32; MAX_AP] = [const { AtomicU32::new(STAGE_NEVER) }; MAX_AP];
/// How many started cores have reported their landing code finished, so the
/// wait in [`start`] is on the event rather than on a host's patience.
static LANDED: AtomicU32 = AtomicU32::new(0);

/// Copy every stub's stage into the durable record. Called once, after the
/// wait, by [`start`] itself.
fn record_stages() {
    let n = HANDED.load(Ordering::Acquire);
    for slot in 0..n {
        let page = HANDOFF[slot].load(Ordering::Acquire);
        if page == 0 {
            continue;
        }
        let virt = crate::hal::phys_to_virt(page) as *const Handoff;
        // SAFETY: the page `start` allocated for this core, still ours.
        let stage = unsafe { core::ptr::read_volatile(&(*virt).stage) };
        REACHED[slot].store(stage as u32, Ordering::Release);
    }
}

/// What the stub of the core with this id reached: `1` (running), `2`
/// (translation on), `3` (jumped) or [`STAGE_LANDED`] once the kernel's own
/// landing function had run on it. Zero says the page was never written.
pub fn reached(id: u32) -> u32 {
    for slot in 0..HANDED.load(Ordering::Acquire) {
        if HANDOFF_ID[slot].load(Ordering::Acquire) == id as usize {
            return REACHED[slot].load(Ordering::Acquire);
        }
    }
    STAGE_NEVER
}

/// The kernel's landing code ran to its end on this core: the one statement a
/// started core can make about itself that the boot cannot make for it.
pub fn note_landed() {
    let me = processor_id();
    for slot in 0..HANDED.load(Ordering::Acquire) {
        if HANDOFF_ID[slot].load(Ordering::Acquire) == me as usize {
            REACHED[slot].store(STAGE_LANDED, Ordering::Release);
            LANDED.fetch_add(1, Ordering::Release);
            return;
        }
    }
}

/// Where each processor's hand-off page lives (physical), for the report.
static HANDOFF: [AtomicUsize; MAX_AP] = [const { AtomicUsize::new(0) }; MAX_AP];
/// The processor's affinity, so the report names the core rather than a slot.
static HANDOFF_ID: [AtomicUsize; MAX_AP] = [const { AtomicUsize::new(0) }; MAX_AP];
/// How many pages were handed out.
static HANDED: AtomicUsize = AtomicUsize::new(0);

/// The record a started core reads, in the order the stub expects it.
///
/// The stub runs with the MMU off, so every field is a physical address except
/// the three that name the kernel's own virtual addresses (`sp`, `entry` and
/// `resume`): the core installs the boot processor's translation, then jumps.
#[repr(C)]
#[derive(Default)]
struct Handoff {
    /// `1` once the stub runs, `2` once the translation is on, `3` once the
    /// kernel's own code has been entered. The report reads it back.
    stage: u64,
    /// The exception level the firmware started this core at.
    el: u64,
    /// `MPIDR_EL1` as the core itself reads it.
    self_id: u64,
    ttbr0: u64,
    ttbr1: u64,
    tcr: u64,
    mair: u64,
    sctlr: u64,
    vbar: u64,
    /// This core's kernel stack, top, in the higher-half mapping.
    sp: u64,
    /// `smp::ap_entry_address()`, the kernel's landing function.
    entry: u64,
    /// The record's own higher-half address: the first word written once
    /// translation is on, which separates "the mapping is wrong" from "the
    /// landing address is wrong" when a core does not arrive.
    record: u64,
    /// The landing address the stub actually loaded, written while translation
    /// is off: a zero there says the record was read wrong, not that the jump
    /// was refused.
    jumped_to: u64,
    /// `CPACR_EL1` as the boot processor has it. A core that starts at EL2 with
    /// the reset value traps its first FP/SIMD instruction to EL2 - `movi v0.2d`
    /// in the kernel's own `Task` initialiser, which is the EC 0x07 that stopped
    /// this machine's AP loop (`ELR_EL1` one instruction past a `bl`).
    cpacr: u64,
}

// The stub reads these by number, so the numbers are checked here rather than
// remembered: a missing field moves every later one, and the failure reads as a
// core that never arrives.
const _: () = assert!(core::mem::offset_of!(Handoff, ttbr0) == 24);
const _: () = assert!(core::mem::offset_of!(Handoff, sctlr) == 56);
const _: () = assert!(core::mem::offset_of!(Handoff, sp) == 72);
const _: () = assert!(core::mem::offset_of!(Handoff, entry) == 80);
const _: () = assert!(core::mem::offset_of!(Handoff, record) == 88);
const _: () = assert!(core::mem::offset_of!(Handoff, cpacr) == 104);
const _: () = assert!(core::mem::offset_of!(Handoff, jumped_to) == 96);

// The stub: record where we are, demote to EL1 if the firmware handed us the
// core at EL2, install the boot processor's translation, and jump into the
// kernel.
//
// Two things are load-bearing and both were measured the hard way. The first
// is the demotion: at EL2 with `HCR_EL2.E2H` clear, `SCTLR_EL1` does not
// control the address translation the core is executing under (that is
// `TTBR0_EL2`), so a stub that writes `SCTLR_EL1` and then jumps to a virtual
// address faults into a vector table the core has not installed - measured as
// a core that reports stage 1 and never stage 2 (`build/a64-ap2.log`). The
// second is `resume`: the instruction after the `SCTLR_EL1` write is fetched
// through the *new* translation, so it has to be an address that mapping
// contains - the direct map of the stub's own bytes, which `start` computes.
core::arch::global_asm!(
    ".section .text.mpos_ap_stub, \"ax\"",
    ".global mpos_ap_stub",
    ".p2align 2",
    "mpos_ap_stub:",
    // x0 is the record's physical address, handed over in PSCI's `x3`.
    "mov x19, x0",
    "mrs x1, CurrentEL",
    "lsr x1, x1, #2",
    "str x1, [x19, #8]",
    "mrs x2, mpidr_el1",
    // The id the rest of the kernel speaks: the three affinity bytes the tree's
    // `cpu@` nodes and `SGI1R` name, without MPIDR's U/MT bits.
    "and x2, x2, #0xffffff",
    "str x2, [x19, #16]",
    "mov x3, #1",
    "str x3, [x19]",
    "cmp x1, #2",
    "b.ne 2f",
    // EL2: make EL1 AArch64, leave the counter and the FP unit to it, and
    // return to EL1h with interrupts masked.
    "mov x3, #0x80000000",
    "msr hcr_el2, x3",
    "mov x3, #3",
    "msr cnthctl_el2, x3",
    "msr cptr_el2, xzr",
    "msr hstr_el2, xzr",
    "mov x3, #0x3c5",
    "msr spsr_el2, x3",
    "adr x3, 2f",
    "msr elr_el2, x3",
    "isb",
    "eret",
    "2:",
    // EL1, MMU off, executing at a physical address.
    "ldr x3, [x19, #24]",
    "msr ttbr0_el1, x3",
    "ldr x3, [x19, #32]",
    "msr ttbr1_el1, x3",
    "ldr x3, [x19, #40]",
    "msr tcr_el1, x3",
    "ldr x3, [x19, #48]",
    "msr mair_el1, x3",
    "ldr x3, [x19, #64]",
    "msr vbar_el1, x3",
    "dsb sy",
    "tlbi vmalle1",
    "ic iallu",
    "dsb sy",
    "isb",
    // Everything still read from the record is read *before* translation goes
    // on: the record is addressed by its physical address, and the mapping this
    // core is about to install has no identity map - a read after the `SCTLR`
    // write faults, which is what stage 1 with no stage 2 measured.
    // Everything the jump needs is read *before* translation goes on: the
    // record is addressed by its physical address and the mapping has no
    // identity map, so a read after the `SCTLR` write faults - which is what
    // stage 1 with no stage 2 measured.
    "ldr x4, [x19, #72]",
    "ldr x5, [x19, #80]",
    "ldr x8, [x19, #16]",
    "ldr x9, [x19, #88]", // `record`, see the const assertions below.
    "ldr x7, [x19, #56]",
    "ldr x10, [x19, #80]",
    "str x10, [x19, #96]",
    "ldr x6, [x19, #104]",
    "msr cpacr_el1, x6",
    "isb",
    "mov x6, #2",
    "str x6, [x19]",
    "mov sp, x4",
    "mov x0, x8",
    "msr sctlr_el1, x7",
    "isb",
    "mov x6, #3",
    "str x6, [x9]",
    // Straight into the kernel's own landing function, at its own address in
    // its own `.text`: the stub has no code that executes after this point,
    // which removes a label whose address the image would have to map
    // executable twice.
    "br x5",
    // The stub's end, so the boot can map every page it *spans* rather than the
    // one page its first instruction sits on. The stub is a few hundred bytes
    // and its start is wherever the linker put it: `map_exec_identity` maps one
    // frame, and a start near the end of a page leaves the fetch after `msr
    // sctlr_el1` in the next frame, which no identity mapping answers. Measured
    // as an application processor that reports stage 2 and never stage 3
    // (`docs/notes/` §13.34).
    ".global mpos_ap_stub_end",
    "mpos_ap_stub_end:",
);

unsafe extern "C" {
    fn mpos_ap_stub();
    /// One past the stub's last instruction; only its address is used.
    fn mpos_ap_stub_end();
}

macro_rules! read_el1 {
    ($reg:literal) => {{
        let value: u64;
        // SAFETY: an EL1 system register this core is allowed to read.
        unsafe {
            core::arch::asm!(concat!("mrs {}, ", $reg), out(reg) value, options(nomem, nostack))
        };
        value
    }};
}

/// Start every processor the tree named, then report what each stub recorded.
///
/// This rung stops at the stub on purpose: it answers "does the firmware start
/// the core, and at which exception level does it arrive", which is the fact
/// the next rung (installing the MMU and calling `entry`) has to be written
/// against.
pub fn start(processors: &[u32], boot: u32, entry: usize) -> usize {
    if !super::psci::available() {
        crate::hal::kernel::kprintln!(
            "smp: no PSCI conduit in the tree; no processor can be started"
        );
        return 0;
    }
    let Some((stub_phys, _, _)) = super::paging::translate(mpos_ap_stub as *const () as usize)
    else {
        crate::hal::kernel::kprintln!("smp: the bring-up stub has no physical address");
        return 0;
    };
    // The stub's own resume label, in the frame it will execute in: the boot
    // processor's direct map of the stub's bytes.
    // Everything the translation needs, read off the core that has one.
    let (ttbr0, ttbr1, tcr, mair, sctlr, vbar, cpacr) = (
        read_el1!("ttbr0_el1"),
        read_el1!("ttbr1_el1"),
        read_el1!("tcr_el1"),
        read_el1!("mair_el1"),
        read_el1!("sctlr_el1"),
        read_el1!("vbar_el1"),
        read_el1!("cpacr_el1"),
    );
    // The stub runs at its physical address until the `SCTLR` write, so every
    // page it *spans* must be executable under the tables it is about to switch
    // to - not just the one its entry point sits on. The stub is a few hundred
    // bytes and the linker places it wherever the section lands, so a start near
    // the end of a frame leaves the fetch after `msr sctlr_el1` in a frame no
    // identity mapping answers: the core stops at stage 2 and the boot reports
    // `0 of 3 ran the kernel's landing code`, which is a placement accident, not
    // a machine that cannot start cores (`docs/notes/` §13.34).
    let stub_len = mpos_ap_stub_end as *const () as usize - mpos_ap_stub as *const () as usize;
    let last_phys = stub_phys + stub_len.saturating_sub(1);
    let mut phys = stub_phys & !(mpos_vm::PAGE_SIZE - 1);
    loop {
        super::paging::map_exec_identity(phys);
        if phys >= last_phys {
            break;
        }
        phys += mpos_vm::PAGE_SIZE;
    }
    let mut accepted = 0;
    for &id in processors.iter().filter(|&&id| id != boot) {
        let slot = HANDED.load(Ordering::Acquire);
        if slot >= MAX_AP {
            break;
        }
        let Some(page) = crate::hal::kernel::alloc_frames(0) else {
            crate::hal::kernel::kprintln!("smp: no frame for a processor's hand-off page");
            break;
        };
        // The same depth the first machine gives an AP (`AP_STACK_ORDER`): the
        // scheduler loop's first turn is deep enough that an 8 KiB stack is
        // the wrong instrument to test for a fault with.
        let Some(stack) = crate::hal::kernel::alloc_frames(2) else {
            crate::hal::kernel::kprintln!("smp: no stack for a processor");
            break;
        };
        let virt = crate::hal::phys_to_virt(page) as *mut Handoff;
        // SAFETY: a frame of our own, just allocated, one page long and aligned.
        let record = Handoff {
            stage: 0,
            el: 0,
            self_id: 0,
            ttbr0,
            ttbr1,
            tcr,
            mair,
            sctlr,
            vbar,
            sp: crate::hal::phys_to_virt(stack + 4 * mpos_vm::PAGE_SIZE) as u64,
            entry: entry as u64,
            record: crate::hal::phys_to_virt(page) as u64,
            jumped_to: 0,
            cpacr,
        };
        unsafe { core::ptr::write(virt, record) };
        // The stub reads this with the MMU off: write it through so the core
        // sees it, and keep it out of the cache the stub is not using.
        unsafe {
            let line = virt as usize & !63;
            for offset in (0..core::mem::size_of::<Handoff>()).step_by(64) {
                core::arch::asm!("dc civac, {}", in(reg) (line + offset));
            }
        }
        HANDOFF[slot].store(page, Ordering::Release);
        HANDOFF_ID[slot].store(id as usize, Ordering::Release);
        HANDED.store(slot + 1, Ordering::Release);
        let ret = super::psci::cpu_on_raw(id as u64, stub_phys as u64, page as u64);
        CPU_ON_RET[slot].store(ret, Ordering::Release);
        if ret == 0 {
            accepted += 1;
        }
    }
    // The stubs write to memory with the MMU off; a short wait past the call is
    // enough for a core QEMU starts in microseconds, and a core that never
    // arrives simply leaves its page zeroed.
    //
    // Bounded on the *event*, not on a count. A count is a deadline in units of
    // the host's willingness to run this core, and the reading it produced was
    // measured on 2026-12-07: under a busy host (`MPOS_CPUS=4`, three guests'
    // worth of TCG on one core) every AP was still `stage 2` when the count ran
    // out, so the boot reported `0 of 3 ran the kernel's landing code` and then
    // ran a whole sweep on one processor - the same build booting three of
    // three on a calm host. A core QEMU starts takes microseconds; a machine
    // whose core never arrives leaves its stage at 1 and the bound still ends.
    // AGBENTS.md's rule for a claim about an event applies to a wait inside the
    // kernel too: wait for the event, and let the count only bound it.
    for _ in 0..20_000_000u32 {
        if LANDED.load(Ordering::Acquire) >= HANDED.load(Ordering::Acquire) as u32 {
            break;
        }
        core::hint::spin_loop();
    }
    record_stages();
    let n = HANDED.load(Ordering::Acquire);
    for slot in 0..n {
        let page = HANDOFF[slot].load(Ordering::Acquire);
        let id = HANDOFF_ID[slot].load(Ordering::Acquire);
        let virt = crate::hal::phys_to_virt(page) as *const Handoff;
        let (stage, el, self_id, jumped) = unsafe {
            (
                core::ptr::read_volatile(&(*virt).stage),
                core::ptr::read_volatile(&(*virt).el),
                core::ptr::read_volatile(&(*virt).self_id),
                core::ptr::read_volatile(&(*virt).jumped_to),
            )
        };
        let _ = jumped;
        let ret = CPU_ON_RET[slot].load(Ordering::Acquire);
        crate::hal::kernel::kprintln!(
            "smp: core {id:x} cpu_on={ret:#x} accepted={} stub stage {} el {} self {:x} entry={:x}",
            if ret == 0 { "yes" } else { "no" },
            stage,
            el,
            self_id,
            jumped
        );
    }
    accepted
}

/// PSCI's own return word for each core's start: a refused core leaves `0`
/// here, which is what a "never arrived" core reads as.
static CPU_ON_RET: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Wake-ups this core has answered, by core id.
static WORK: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];

/// Account one wake-up on the core that took it. The second machine's door for
/// the same question `x86_64/smp.rs` answers under the same name.
pub fn note_interrupt() {
    let me = (processor_id() & 0xff) as usize;
    WORK[me].fetch_add(1, Ordering::Release);
}

/// Wake-ups the core with this id has answered.
pub fn work_count(id: u32) -> u32 {
    WORK[(id & 0xff) as usize].load(Ordering::Acquire)
}

/// Wake one core with the posted-work SGI.
pub fn wake_core(id: u32) -> bool {
    super::gic::send_sgi(id, super::gic::IPI_INTID)
}

/// Wake every core in `processors` but `boot`; the count that was sent.
pub fn wake_all(processors: &[u32], boot: u32) -> usize {
    let mut sent = 0;
    for &id in processors {
        if id != boot && wake_core(id) {
            sent += 1;
        }
    }
    sent
}
