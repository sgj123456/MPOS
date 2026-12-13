//! The lessee book a DRM master keeps: the id a lease was handed out under,
//! and a weak handle to the lease itself.
//!
//! Linux's book lives in the lessor's file (`drm_master.leases`), so an entry
//! disappears when the lease's own file does - whether that file was closed or
//! revoked. This kernel's card has one global book instead of a per-file list,
//! because it has exactly one master at a time; the book has to reclaim an
//! entry whose lease has died, or a `MODE_CREATE_LEASE` / `close` loop grows it
//! for the rest of the boot. A weak handle is what makes "died" answerable: the
//! lease's descriptor (its `DrmCard`) owns the `Arc`, and the book owns only the
//! name.
//!
//! The counting is pure, so a host test drives it with its own `Arc`s; the
//! card's ioctls are pinned by `t-drm-lease` on the machine.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

/// One id-to-lease book, pruned of dead entries on every read and insert.
///
/// Not a `Mutex`: the kernel keeps it behind its own cross-core `Locked`, the
/// same as every other card table, and a plain value is what lets a host test
/// own one.
pub struct LeaseBook<T> {
    rows: Vec<(u32, Weak<T>)>,
}

impl<T> Default for LeaseBook<T> {
    fn default() -> LeaseBook<T> {
        LeaseBook::new()
    }
}

impl<T> LeaseBook<T> {
    pub const fn new() -> LeaseBook<T> {
        LeaseBook { rows: Vec::new() }
    }

    /// Drop every row whose lease has no owner left.
    fn prune(&mut self) {
        self.rows.retain(|(_, lease)| lease.strong_count() > 0);
    }

    /// Record `id` against `lease`, after retiring entries whose lease has
    /// gone. A create/close loop therefore holds at most the live leases: the
    /// entry for the previous one is dropped here, before the new one is
    /// pushed.
    pub fn insert(&mut self, id: u32, lease: &Arc<T>) {
        self.prune();
        self.rows.push((id, Arc::downgrade(lease)));
    }

    /// Every live lessee id, oldest first - what `MODE_LIST_LESSES` reports.
    pub fn ids(&mut self) -> Vec<u32> {
        self.prune();
        self.rows.iter().map(|(id, _)| *id).collect()
    }

    /// Take the lease named by `id` out of the book. `None` when the id never
    /// named one, or named one whose descriptor has closed - Linux's `EINVAL`
    /// for a lease that no longer exists.
    pub fn take(&mut self, id: u32) -> Option<Arc<T>> {
        self.prune();
        let at = self.rows.iter().position(|(held, _)| *held == id)?;
        self.rows.remove(at).1.upgrade()
    }
}

#[cfg(test)]
mod tests {
    use super::LeaseBook;
    use alloc::sync::Arc;

    #[test]
    fn a_closed_lease_leaves_the_book() {
        let mut book = LeaseBook::new();
        let held = Arc::new(7u32);
        book.insert(1, &held);
        assert_eq!(book.ids(), [1], "a live lease is listed");

        let gone = Arc::new(8u32);
        book.insert(2, &gone);
        drop(gone);
        assert_eq!(book.ids(), [1], "a lease whose owner closed is not listed");

        // The dead row is not just hidden from `ids`: the next insert prunes it,
        // which is what keeps a create/close loop from growing the book.
        let next = Arc::new(9u32);
        book.insert(3, &next);
        assert_eq!(book.ids(), [1, 3]);
        assert_eq!(book.take(2), None, "a closed lease cannot be revoked");
        assert_eq!(
            book.take(3).as_deref().copied(),
            Some(9),
            "a live lease can"
        );
        assert_eq!(book.ids(), [1]);
    }
}
