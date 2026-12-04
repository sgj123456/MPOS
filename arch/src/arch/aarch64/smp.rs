//! The processors the device tree names.
//!
//! One `cpu@<unit>` node per core, each with its MPIDR affinity in `reg`; that
//! is the firmware's whole description of the machine's processor set (there
//! is no MADT on this side). Only the list leaves this module - see
//! [`crate::smp`] for what the kernel does with it.

use alloc::vec::Vec;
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

use core::sync::atomic::{AtomicUsize, Ordering};

/// Words in one processor's hand-off page, as the stub writes them.
///
/// `[0]` is the stage (`1` = the stub ran), `[1]` the exception level it
/// arrived at (`CurrentEL` >> 2) and `[2]` the `MPIDR_EL1` it read for itself -
/// the last one is the proof that the core is this core and not another's
/// record being read back.
const HANDOFF_WORDS: usize = 3;

/// How many processors a bring-up keeps a hand-off page for.
const MAX_AP: usize = 8;

/// Where each processor's hand-off page lives (physical), for the report.
static HANDOFF: [AtomicUsize; MAX_AP] = [const { AtomicUsize::new(0) }; MAX_AP];
/// The processor's affinity, so the report names the core rather than a slot.
static HANDOFF_ID: [AtomicUsize; MAX_AP] = [const { AtomicUsize::new(0) }; MAX_AP];
/// How many pages were handed out.
static HANDED: AtomicUsize = AtomicUsize::new(0);

// The stub runs with the MMU **off**, at the exception level PSCI starts a
// core at - which is EL2 when the firmware was entered at EL2 and EL1
// otherwise, and this code cannot know which. So it does the one thing that is
// safe either way and then parks: record `CurrentEL`, record `MPIDR_EL1`, and
// say it got there. Turning the MMU on and entering the kernel is the next
// rung, and it needs this measurement first (the previous attempt stopped dead
// at `msr sctlr_el1` with no record of which level it was running at).
core::arch::global_asm!(
    ".section .text.mpos_ap_stub, \"ax\"",
    ".global mpos_ap_stub",
    ".p2align 2",
    "mpos_ap_stub:",
    // x0 is the hand-off page's physical address, in PSCI's `x3`.
    "mrs x1, CurrentEL",
    "lsr x1, x1, #2",
    "str x1, [x0, #8]",
    "mrs x2, mpidr_el1",
    "str x2, [x0, #16]",
    "mov x3, #1",
    "str x3, [x0]",
    "dsb sy",
    "isb",
    "1:",
    "wfe",
    "b 1b",
);

unsafe extern "C" {
    fn mpos_ap_stub();
}

/// Start every processor the tree named, then report what each stub recorded.
///
/// This rung stops at the stub on purpose: it answers "does the firmware start
/// the core, and at which exception level does it arrive", which is the fact
/// the next rung (installing the MMU and calling `entry`) has to be written
/// against.
pub fn start(processors: &[u32], boot: u32, entry: usize) -> usize {
    let _ = entry;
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
        let virt = crate::hal::phys_to_virt(page) as *mut u64;
        // SAFETY: a frame of our own, just allocated, one page long.
        unsafe { core::ptr::write_bytes(virt as *mut u8, 0, mpos_vm::PAGE_SIZE) };
        HANDOFF[slot].store(page, Ordering::Release);
        HANDOFF_ID[slot].store(id as usize, Ordering::Release);
        HANDED.store(slot + 1, Ordering::Release);
        if super::psci::cpu_on(id as u64, stub_phys as u64, page as u64) {
            accepted += 1;
        }
    }
    // The stubs write to memory with the MMU off; a short wait past the call is
    // enough for a core QEMU starts in microseconds, and a core that never
    // arrives simply leaves its page zeroed.
    for _ in 0..20_000_000u32 {
        core::hint::spin_loop();
    }
    let n = HANDED.load(Ordering::Acquire);
    for slot in 0..n {
        let page = HANDOFF[slot].load(Ordering::Acquire);
        let id = HANDOFF_ID[slot].load(Ordering::Acquire);
        let virt = crate::hal::phys_to_virt(page) as *const u64;
        let (stage, el, self_id) = unsafe {
            (
                core::ptr::read_volatile(virt),
                core::ptr::read_volatile(virt.add(1)),
                core::ptr::read_volatile(virt.add(2)),
            )
        };
        crate::hal::kernel::kprintln!(
            "smp: core {id:x} accepted={} stub stage {} el {} self {:x}",
            if accepted > 0 { "yes" } else { "no" },
            stage,
            el,
            self_id
        );
    }
    let _ = HANDOFF_WORDS;
    accepted
}
