//! The block completion mailbox: what a device interrupt answers, and the
//! door that keeps one transfer in flight per device.
//!
//! Both virtio-blk drivers — the PCI one the first machine boots from and the
//! MMIO one the second machine roots from — submit their requests
//! non-blocking and **park their task** until the device's completion
//! interrupt answers. Parking is what the whole shape is for: the scheduler
//! runs other work for the device's own latency, where every earlier shape
//! held the CPU (masked, then unmasked) and gave it nothing. It is also what
//! the block layer above had to grow into: the ext4 driver used to hold the
//! cache's `RefCell` borrow across the device call, and the first cut that
//! parked died as `RefCell already borrowed` the moment a second task walked
//! into it (measured, 2026-10-25); the cache now claims a slot, parks holding
//! nothing, and completes it — `vfs::ext4::cache`'s own header carries that
//! shape.
//!
//! **One transfer at a time per device.** The mailbox is one flag and one
//! waiter, and nothing above asks for two in flight (§10.5 dropped
//! multi-request pipelining on that measurement), so a second task that wants
//! the device while a transfer is parked waits on [`wait_for_device`] instead
//! of submitting — a submission under a parked one would clear the flag the
//! first is sleeping on and retire against the wrong token. The claim state
//! itself lives in [`super::BlkMailbox`], which serialises every transition
//! across cores under one lock and carries the holder as a packed tenant
//! identity; the interrupt handler ([`complete_irq`]) runs in interrupt
//! context and touches only atomics, never that lock.
//!
//! The handler sets the completion flag, takes the waiter, and wakes the
//! parked submitter if the recorded tenant is still the living holder — the
//! wait re-checks its condition inside `schedule`'s critical section, so a
//! wake that arrives before the sleep cannot be lost.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::sched::TaskId;

use super::BlkMailbox;

/// The device answered. Cleared by the next submitter under the claim lock,
/// set by the handler and by the polling path; kept here as the module's
/// mailbox instance carries both.
static MAILBOX: BlkMailbox = BlkMailbox::new();

/// Whether a completion interrupt is wired at all. A machine whose transport
/// carries no line (the first machine's PCI device before its MSI-X was
/// armed, a tree that names no line for the second's window) keeps the
/// synchronous call, which is the shape this kernel shipped with and the
/// honest one for a device that cannot interrupt.
static ARMED: AtomicBool = AtomicBool::new(false);

/// When the last completion interrupt was taken, for the abandoned-claim grace
/// period in [`BlkMailbox::holder_gone`]'s diagnostic mirror.
static IRQ_AT_NS: AtomicU64 = AtomicU64::new(0);

/// How many completion interrupts this boot has taken. The pin
/// (`drivers::kunit`'s case) reads it across a device call: a read that moved
/// `count` and left it unmoved was completed by polling, not by the wire.
static IRQ_COUNT: AtomicU64 = AtomicU64::new(0);

/// The line's gate: whether the machine's transports carry a completion
/// interrupt. Driven by each driver's bring-up after its wiring succeeds.
pub fn arm() {
    ARMED.store(true, Ordering::Release);
}

/// Whether the completion interrupt is wired.
pub fn armed() -> bool {
    ARMED.load(Ordering::Acquire)
}

/// How many completion interrupts this boot has taken.
pub fn irq_count() -> u64 {
    IRQ_COUNT.load(Ordering::Relaxed)
}

/// Whether a transfer is in flight **with a living holder**.
pub fn busy() -> bool {
    MAILBOX.busy()
}

/// The task holding the device, or 0 when free - for the stall report and the
/// heartbeat, which need the holder and the wake address as separate facts.
pub fn holder_slot() -> usize {
    MAILBOX.holder_slot()
}

/// Claim the device for one transfer and clear the mailbox for it, or report
/// it taken. `me` is recorded as the waiter **before** the caller's first
/// look at [`completed`]: the lost-wakeup rule's own order, and the reason a
/// completion that lands between claim and park still answers.
pub fn begin_request(me: TaskId) -> bool {
    if !MAILBOX.begin_request(me) {
        return false;
    }
    crate::sched::note_blk_mailbox(true, Some(me.0));
    true
}

/// Register `me` as waiting for the device to go free. The caller re-checks
/// [`busy`] after this in its own wait condition, which is what makes a
/// release between registration and sleep visible.
///
/// `false` answers "already free, or its holder is gone — retry the claim
/// now": the caller re-runs its claim instead of waiting for a wake that
/// would never come.
pub fn wait_for_device(me: TaskId) -> bool {
    MAILBOX.wait_for_device(me)
}

/// The retirer's half: the request is retired, the device is free. Wakes the
/// queued tasks outside the critical section, the way every wake is handed.
pub fn finish_request() {
    crate::sched::note_blk_mailbox(false, None);
    MAILBOX.finish_request();
}

/// Mark the request complete and wake the parked submitter.
///
/// Interrupt context: no locks beyond the scheduler's own, no allocation, no
/// device access. The waiter it wakes recorded itself inside the same
/// critical section that cleared the flag, so by the time this runs the
/// parked task is either in the sleep queue (the wake finds it) or still
/// before its first condition check (which the flag answers).
pub fn complete_irq() {
    IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
    IRQ_AT_NS.store(crate::hal::since_boot_nanos(), Ordering::Relaxed);
    // The claim is still in flight (the owner retires it), but no slot holds
    // it any more - mirrored so the heartbeat does not report a stale owner.
    crate::sched::note_blk_mailbox(true, None);
    if let Some(waiter) = MAILBOX.complete_irq() {
        let _ = crate::sched::wake(waiter);
    }
}

/// Mark a polled completion from the transfer's own task, without the
/// interrupt path's wake: the task is awake and holds the device lock, and a
/// wake would take the scheduler's table lock from the wrong side of it.
pub fn note_polled_completion() {
    MAILBOX.note_completed();
}

/// Read the completion flag.
pub fn completed() -> bool {
    MAILBOX.completed()
}
