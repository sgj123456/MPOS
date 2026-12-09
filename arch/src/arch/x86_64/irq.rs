//! The interrupt mask for x86_64, as an `mpos_irq` body.
//!
//! Two symbols, no state: `mpos_irq_mask` reads RFLAGS *before* `cli` - a
//! nested mask must record "interrupts were off", or the outermost one would
//! never re-enable them - and `mpos_irq_unmask` restores only what the outermost
//! mask found. `mpos_irq::IrqGuard` owns the pairing.
//!
//! The mask is per-core (`cli` touches this CPU's IF only), which is exactly
//! what `mpos_irq` promises: per-core atomicity, not cross-core exclusion.

/// Mask interrupts; returns whether they were enabled.
///
/// `nomem`/`preserves_flags` because the sequence only moves RFLAGS: it reads
/// no memory and restores no flag the caller can observe here (`pushfq` writes
/// the stack, which `nostack` would be wrong to claim, so it is not claimed).
#[unsafe(no_mangle)]
pub extern "Rust" fn mpos_irq_mask() -> bool {
    let rflags: u64;
    // SAFETY: `cli` is permitted at CPL0, which is the only place this crate
    // runs; `pushfq`/`pop` leave the stack balanced.
    unsafe {
        core::arch::asm!("pushfq", "pop {0}", "cli", out(reg) rflags);
    }
    rflags & (1 << 9) != 0
}

/// Restore the interrupt state `mpos_irq_mask` reported.
#[unsafe(no_mangle)]
pub extern "Rust" fn mpos_irq_unmask(was_enabled: bool) {
    if was_enabled {
        // SAFETY: `sti` is permitted at CPL0; this is the one unmask owed by the
        // matching `mpos_irq_mask`.
        unsafe {
            core::arch::asm!("sti", options(nomem, nostack));
        }
    }
}
