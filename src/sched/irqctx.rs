//! Whether the running context on this core is inside a trap, keyed by the task
//! slot the core published.
//!
//! The console's wire claim may park a task and must not park an interrupt
//! handler. The interrupt mask is **not** that question: every syscall runs with
//! interrupts masked in this kernel and is still a task the scheduler can switch
//! out - a tty write blocks inside the gate - while a trap runs on the
//! interrupted task's own stack with that task's frame below it, and parking
//! there waits on the very task this core interrupted. Asking the mask bit sent
//! masked syscall writers down the console's non-parking retry; on one CPU the
//! spinning writer then kept the parked owner of the wire from running, so the
//! claim never freed and the writer dropped its line
//! (`docs/notes/` §17, 2026-12-12: three x86 lanes silent, an aarch64 verdict
//! lost, and the ordered-path fix withdrawn).
//!
//! The count is keyed by **slot**, not by core: [`crate::percpu::Cpu::irq_depth`]
//! is one number per core, and a preempting handler that switches to another
//! task would leave it set while that task ran - that task could not park for a
//! reason about a different context. The slot the core publishes in
//! `percpu::here().task` names the context instead: a trap on task A counts for
//! A, and task B running in the same window reads its own zero. A trap entry
//! cannot take the task table's lock (a task this core preempted may hold it),
//! so the array is plain atomics indexed by the published slot.
//!
//! A trap that **ends** its task (`die_of_fatal_signal` from a fault) never
//! returns through the guard's `Drop`, so the slot's count is reset when the
//! slot is handed to a new tenant ([`reset`], called from `alloc_slot`): a
//! recycled slot must not start life believing it is inside a trap.

use core::sync::atomic::{AtomicU32, Ordering};

use crate::sched::MAX_TASKS;

/// One entry per task-table slot, indexed by the slot the core is running.
static DEPTH: [AtomicU32; MAX_TASKS] = [const { AtomicU32::new(0) }; MAX_TASKS];

fn slot() -> usize {
    // The published slot is a task's or a scheduler slot's (`MAX_TASKS - 1 -
    // core`); both are in range. A trap that arrives before any context exists
    // publishes its starting value, and clamping keeps that write harmless.
    let published = crate::percpu::here().task.load(Ordering::Acquire) as usize;
    published.min(MAX_TASKS - 1)
}

/// Record that the running context has entered a trap.
pub(crate) fn enter() {
    DEPTH[slot()].fetch_add(1, Ordering::Relaxed);
}

/// Leave the trap the matching [`enter`] recorded.
pub(crate) fn leave() {
    DEPTH[slot()].fetch_sub(1, Ordering::Relaxed);
}

/// Is the running context a trap on this core?
pub(crate) fn in_interrupt() -> bool {
    DEPTH[slot()].load(Ordering::Relaxed) > 0
}

/// Clear a slot's count before a new tenant runs in it.
///
/// The only value that can survive here is the trap a previous tenant died
/// in - the guard's `Drop` is not reached on that path - and the new tenant
/// must not inherit it (`docs/notes/` §17).
pub(crate) fn reset(slot: usize) {
    if let Some(depth) = DEPTH.get(slot) {
        depth.store(0, Ordering::Relaxed);
    }
}
