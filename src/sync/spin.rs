//! A spinning mutual-exclusion lock, for the surface two cores share.
//!
//! The implementation lives in the `mpos-spin` leaf crate, because the pure
//! crates (`term` paints the screen) and the machine layer name the same
//! primitive and may not depend on the kernel. This module re-exports it so
//! kernel code keeps naming `crate::sync::spin::RefLock`, and keeps the tests
//! that pin its contract inside the host-tested kernel library.
//!
//! It is not `spin::Mutex`: busy-waiting on a lock a preempted task on the same
//! core holds is still a deadlock. Its contract is unchanged - it may guard
//! only state no preempted task can hold, and a holder masks interrupts first.

pub use mpos_spin::{
    ClassGuard, Guard, Locked, MAX_HELD_AT_SWITCH, Reentrant, ReentrantGuard, RefBorrow, RefLock,
    RefRead, RefWrite, SpinLock, enter_class, held_on_this_core, note_switch_held,
};

/// Install the machine's "which core is this" answer into the leaf lock.
///
/// The lock is a leaf crate (the terminal's screen grid names it too), so it
/// cannot read `hal`; the kernel hands it the hook once, before the first
/// application processor runs. Until then every context is the boot core's.
#[cfg(target_os = "none")]
pub fn install_core_index() {
    mpos_spin::set_core_index(|| crate::hal::core_index() as usize);
}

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

    #[test]
    fn a_cross_core_cell_reads_and_writes_inside_a_critical_section() {
        // The `std` critical-section implementation runs the body at once, so
        // this pins the shape the kernel calls: `borrow(cs)` then a value.
        crate::sync::irq::with(|cs| {
            let cell = Arc::new(RefLock::new(1u32));
            let read = cell.borrow(cs).borrow();
            assert_eq!(*read, 1);
            drop(read);
            *cell.borrow(cs).borrow_mut() = 2;
            assert_eq!(*cell.borrow(cs).borrow(), 2);
        });
    }
}
