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
