//! The interrupt mask for aarch64, as an `mpos_irq` body.
//!
//! The same two symbols as x86_64 and for the same reason: this kernel is
//! uniprocessor per core, so masking IRQ **is** mutual exclusion on the core,
//! and the value that has to survive a nested mask is "were IRQ enabled on
//! entry". What differs is the instruction - `msr daifset, #2` masks IRQ where
//! `cli` does.
//!
//! The bit positions matter and are easy to get wrong: in the `DAIF` *system
//! register* the interrupt mask is bit 7, but in the `daifset`/`daifclr`
//! immediate a 4-bit field is used where I is bit 1, so the immediate is `#2`
//! and the read-back test is against `1 << 7`. Both are spelled out rather than
//! derived from one another.

/// Mask IRQ; returns whether they were enabled.
#[unsafe(no_mangle)]
pub extern "Rust" fn mpos_irq_mask() -> bool {
    let daif: u64;
    // SAFETY: `DAIF` must be read *before* the mask is set, or a nested mask
    // would record "interrupts were off" and the outermost one would never
    // unmask them.
    unsafe {
        core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack));
        core::arch::asm!("msr daifset, #2", options(nomem, nostack));
    }
    // I (bit 7) clear on entry means IRQ were enabled.
    daif & (1 << 7) == 0
}

/// Restore the IRQ state `mpos_irq_mask` reported.
#[unsafe(no_mangle)]
pub extern "Rust" fn mpos_irq_unmask(was_enabled: bool) {
    if was_enabled {
        // SAFETY: this is the one unmask owed by the matching `mpos_irq_mask`.
        unsafe {
            core::arch::asm!("msr daifclr, #2", options(nomem, nostack));
        }
    }
}
