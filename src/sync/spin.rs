//! A spinning mutual-exclusion lock, for the surface two cores share.
//!
//! The implementation lives in the `mpos-spin` leaf crate, because the machine
//! layer's console queue needs the same primitive and may not depend on the
//! kernel. This module re-exports it so kernel code keeps naming
//! `crate::sync::spin::SpinLock`, and keeps the tests that pin its contract
//! inside the host-tested kernel library.
//!
//! It is not `spin::Mutex`: busy-waiting on a lock a preempted task on the same
//! core holds is still a deadlock. Its contract is unchanged — it may guard only
//! state no preempted task can hold, and a holder masks interrupts first.

pub use mpos_spin::{Guard, SpinLock};

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::sync::Arc;

    #[test]
    fn a_lock_is_free_until_it_is_taken_and_free_again_after() {
        let lock = SpinLock::new(7u32);
        assert!(!lock.is_locked());
        {
            let mut guard = lock.lock();
            assert!(lock.is_locked());
            *guard = 9;
        }
        assert!(!lock.is_locked());
        assert_eq!(*lock.lock(), 9);
    }

    #[test]
    fn a_second_taker_is_told_the_lock_is_busy() {
        let lock = SpinLock::new(0u32);
        let first = lock.lock();
        assert!(lock.try_lock().is_none());
        drop(first);
        assert!(lock.try_lock().is_some());
    }

    #[test]
    fn the_guard_is_the_only_way_in_and_it_releases_on_drop() {
        let lock = SpinLock::new(alloc::vec![1u8, 2, 3]);
        {
            let mut guard = lock.lock();
            guard.push(4);
            assert!(lock.try_lock().is_none(), "the guard still holds it");
        }
        assert_eq!(*lock.lock(), alloc::vec![1, 2, 3, 4]);
        assert!(!lock.is_locked());
    }
}
