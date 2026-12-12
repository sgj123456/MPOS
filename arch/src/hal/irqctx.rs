//! A trap entry's presence on the running context, as the console's park rule
//! sees it.
//!
//! The count itself is the kernel's (`sched::irqctx`), keyed by the slot the
//! core published, because a preempting handler can switch to a task and that
//! task must not inherit the trap - one number per core would say it did. This
//! module is only the guard a machine's trap entries hold: it enters through
//! the [`crate::hal::kernel`] rows on the way in and leaves on drop, so the
//! arch crate names no kernel module and every return path (including a fault
//! that ends the task) gives the depth back.
//!
//! Not every trap entry wants it: a **syscall** is not a trap for this
//! question. It runs with interrupts masked and can still block inside the
//! gate, so marking it would send the console's masked writers down the
//! non-parking path the four-core corruption and its single-CPU regression both
//! came from (`docs/notes/` §17, 2026-12-12).

/// A trap entry, released when the handler returns.
pub struct IrqContext;

impl IrqContext {
    /// Record that the running context has entered a trap.
    #[inline]
    pub fn enter() -> IrqContext {
        crate::hal::kernel::note_irq_enter();
        IrqContext
    }
}

impl Drop for IrqContext {
    #[inline]
    fn drop(&mut self) {
        crate::hal::kernel::note_irq_exit();
    }
}
