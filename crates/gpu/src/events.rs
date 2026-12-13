//! The ceiling on a DRM card's queued completion events.
//!
//! One `drm_event_vblank` is 32 bytes and a card queues one per event-bearing
//! commit until a reader drains it. The queue is kernel heap, so the number
//! needs a bound: a client that commits with `PAGE_FLIP_EVENT` and never reads
//! could otherwise grow it for as long as it is allowed to commit. This type
//! counts the queue plus the slots a commit is holding between its request and
//! the completion that fills them; a slot is reserved before the commit and
//! released by the reader when the event is consumed (or by the request when
//! the commit fails), so the bound is exact across cores and across the park a
//! flush takes.
//!
//! The host suite tests the counting here; the card's queue and its syscall
//! doors are pinned by `t-drm-events` on the machine.

use core::sync::atomic::{AtomicUsize, Ordering};

/// Events a card may have queued or reserved. sixty-four frames is a second
/// of output at 60 Hz - far longer than any compositor's read interval - and
/// 2 KiB of heap, which is why the first refusal is a clear `ENOMEM` rather
/// than a machine that stopped.
pub const DEFAULT_MAX_PENDING: usize = 64;

/// Live slots: queued events plus reservations a commit has not filled yet.
pub struct EventBudget {
    pending: AtomicUsize,
    max: AtomicUsize,
}

impl EventBudget {
    pub const fn new(max: usize) -> EventBudget {
        EventBudget {
            pending: AtomicUsize::new(0),
            max: AtomicUsize::new(max),
        }
    }

    /// Reserve one slot for an event a commit is about to queue.
    pub fn try_reserve(&self) -> bool {
        let mut current = self.pending.load(Ordering::Relaxed);
        loop {
            if current >= self.max() {
                return false;
            }
            match self.pending.compare_exchange_weak(
                current,
                current + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(now) => current = now,
            }
        }
    }

    /// A reserved slot that will not be filled: the commit was refused after
    /// the reservation, before the event could be queued.
    pub fn cancel(&self) {
        self.release(1);
    }

    /// Give back `count` slots a reader consumed, or a commit cancelled.
    pub fn release(&self, count: usize) {
        if count != 0 {
            self.pending.fetch_sub(count, Ordering::Relaxed);
        }
    }

    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::Relaxed)
    }

    pub fn max(&self) -> usize {
        self.max.load(Ordering::Relaxed)
    }

    pub fn set_max(&self, max: usize) {
        self.max.store(max, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::EventBudget;

    #[test]
    fn an_event_budget_refuses_past_its_ceiling_and_forgives_a_release() {
        let budget = EventBudget::new(2);
        assert!(budget.try_reserve());
        assert!(budget.try_reserve());
        assert_eq!(budget.pending(), 2);
        assert!(
            !budget.try_reserve(),
            "the third slot is past a ceiling of two"
        );
        budget.cancel();
        assert_eq!(budget.pending(), 1, "a refused commit gives its slot back");
        assert!(budget.try_reserve(), "and the next commit may take it");
        budget.release(2);
        assert_eq!(
            budget.pending(),
            0,
            "a reader returns the slots it consumed"
        );
        budget.set_max(0);
        assert!(
            !budget.try_reserve(),
            "the ceiling is a value the card can lower"
        );
    }
}
