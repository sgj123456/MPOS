//! A spinning mutual-exclusion lock, for the surface a second core would share.
//!
//! This kernel runs one core today, so the universal lock stays
//! `critical_section::Mutex<RefCell<T>>` (masks interrupts, which *is* mutual
//! exclusion on a uniprocessor). A spin lock is not that: it does not mask
//! anything, so it may only guard state that no preempted task on this core can
//! hold - state touched from an interrupt handler that has already masked, or
//! from code that has no scheduler at all (the boot, and a future application
//! processor). Written with Linux's `spinlock_t` contract in mind: acquire and
//! release are `Acquire`/`Release`, so the protected writes are ordered around
//! the lock and nothing else needs a fence.
//!
//! It is deliberately not used to replace any `critical_section` site: doing so
//! is the tier-2 conversion (a spin lock held across a preemption point on the
//! same core deadlocks exactly as `spin::Mutex` would). What it buys today is a
//! single home for the primitive, host-tested, ready for the first shared
//! ledger that outlives the uniprocessor model.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

/// A mutual-exclusion lock that spins instead of sleeping.
///
/// `T` must be `Send`, but not `Sync`: the lock is what makes it shareable.
pub struct SpinLock<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: `value` is reachable only through a [`Guard`], and a guard exists
// only while the one owner of `locked` holds it; the atomic orders every
// access around the hand-off.
unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    /// A lock holding `value`, unlocked.
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Take the lock, spinning until it is free.
    ///
    /// Must not be called from a context a holder can be preempted out of: on
    /// this core that means "callers mask interrupts first", the rule the
    /// module doc states.
    pub fn lock(&self) -> Guard<'_, T> {
        loop {
            if self
                .locked
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return Guard { lock: self };
            }
            // A relaxed read turns the retry into a load loop rather than a
            // stream of read-modify-writes on the line the holder needs.
            while self.locked.load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
        }
    }

    /// Take the lock if it is free, `None` otherwise.
    pub fn try_lock(&self) -> Option<Guard<'_, T>> {
        self.locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Guard { lock: self })
    }

    /// Whether the lock is held, for a diagnostic (never for a decision).
    pub fn is_locked(&self) -> bool {
        self.locked.load(Ordering::Relaxed)
    }

    /// The value, without locking. Only sound when the caller has exclusive
    /// access by construction - a `&mut Self`, or before the first share.
    pub fn get_mut(&mut self) -> &mut T {
        // SAFETY: `&mut self` excludes every other reference.
        unsafe { &mut *self.value.get() }
    }

    /// Give the value back.
    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }
}

/// Exclusive access to a [`SpinLock`]'s value; releases on drop.
pub struct Guard<'a, T> {
    lock: &'a SpinLock<T>,
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: holding the guard is holding the lock, and `T: Send` plus the
        // atomic hand-off is what makes that exclusive.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as `deref`, and the guard is the only path to the value.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
    }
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
}
