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

use core::cell::{Ref, RefCell, RefMut};
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicUsize, Ordering};

/// The identity of the calling execution context, for [`Reentrant`].
///
/// On the machines one core is one context: two tasks never run at once on a
/// core, and a critical section has already masked interrupts, so the only
/// thing that can re-enter a lock on a core is *this* core. The index answers
/// which one it is, and `+ 1` keeps `0` free as "nobody holds it".
#[cfg(target_os = "none")]
#[inline]
fn me() -> usize {
    crate::hal::core_index() as usize + 1
}

/// On the host every test thread is the same "core".
///
/// This is only sound because a [`CsMutex`] is never *shared* between host
/// test threads - each fixture builds its own filesystem and its own devices -
/// so the only re-entry the lock has to allow is nesting inside one thread,
/// which is exactly what "one context" models. It is not a claim that two
/// threads may share one `CsMutex`; the machines are the only place that
/// happens, and there `me()` names the core.
#[cfg(not(target_os = "none"))]
#[inline]
fn me() -> usize {
    1
}

/// A spin lock that the **same** context may take again.
///
/// `critical_section::Mutex` excludes only the one core it masks, which is all
/// a uniprocessor needs. A second core running a user task is not excluded by
/// it at all: it borrows the `RefCell` while the boot core already has it and
/// panics `already borrowed`. This lock is the real exclusion - a `CAS` on the
/// owner word - while still letting one core nest, because a `critical_section`
/// body calls other bodies that borrow the same cell again.
///
/// The owner is what makes re-entry safe: an acquire by the owner bumps a depth
/// instead of spinning, and only the depth returning to zero frees the word.
pub struct Reentrant {
    owner: AtomicUsize,
    depth: AtomicUsize,
}

impl Reentrant {
    /// A lock nobody holds.
    pub const fn new() -> Self {
        Self {
            owner: AtomicUsize::new(0),
            depth: AtomicUsize::new(0),
        }
    }

    /// Take the lock, spinning on another context and re-entering on our own.
    pub fn lock(&self) -> ReentrantGuard<'_> {
        let me = me();
        loop {
            match self
                .owner
                .compare_exchange_weak(0, me, Ordering::Acquire, Ordering::Relaxed)
            {
                // We just took it from nobody.
                Ok(_) => {
                    self.depth.store(1, Ordering::Relaxed);
                    return ReentrantGuard { lock: self };
                }
                // We already hold it: nest.
                Err(cur) if cur == me => {
                    self.depth.fetch_add(1, Ordering::Relaxed);
                    return ReentrantGuard { lock: self };
                }
                // Somebody else holds it: wait for the word to free, then retry.
                Err(_) => {
                    while self.owner.load(Ordering::Relaxed) != 0 {
                        core::hint::spin_loop();
                    }
                }
            }
        }
    }
}

impl Default for Reentrant {
    fn default() -> Self {
        Self::new()
    }
}

/// The hold on a [`Reentrant`]; the innermost `drop` is what frees the word.
pub struct ReentrantGuard<'a> {
    lock: &'a Reentrant,
}

impl Drop for ReentrantGuard<'_> {
    fn drop(&mut self) {
        // Only the owner touches `depth`, so a relaxed decrement orders nothing;
        // the `Release` store of the owner word is what publishes the protected
        // writes to the next taker's `Acquire` load.
        if self.lock.depth.fetch_sub(1, Ordering::Relaxed) == 1 {
            self.lock.owner.store(0, Ordering::Release);
        }
    }
}

/// A `RefCell` behind a cross-core [`Reentrant`] lock.
///
/// This is the drop-in for `critical_section::Mutex<RefCell<T>>` on a datum two
/// cores can reach at once. `borrow(cs)` keeps the same call shape - it still
/// takes the critical-section token so a caller's interrupt masking is
/// unchanged - but the returned [`CsRef`] carries the `Reentrant` guard, so the
/// exclusion lasts as long as the borrow, not just the statement.
pub struct CsMutex<T> {
    lock: Reentrant,
    cell: RefCell<T>,
}

// SAFETY: the `RefCell` is reachable only through a [`CsRef`], and a `CsRef`
// exists only while its `ReentrantGuard` holds the lock; `T: Send` plus the
// atomic hand-off is what makes that exclusive. (This mirrors
// `critical_section::Mutex`'s own `unsafe impl<T: Send> Sync`.)
unsafe impl<T: Send> Sync for CsMutex<T> {}

impl<T> CsMutex<T> {
    /// A lock holding `value`, unlocked.
    pub const fn new(value: T) -> Self {
        Self {
            lock: Reentrant::new(),
            cell: RefCell::new(value),
        }
    }

    /// Borrow the cell for as long as the returned [`CsRef`] lives.
    ///
    /// `_cs` is accepted and dropped for source compatibility with the
    /// `critical_section::Mutex<RefCell<T>>` it replaces: the caller is still
    /// inside `critical_section::with`, which is what keeps a same-core task
    /// from being preempted while it holds the lock.
    pub fn borrow<'a>(&'a self, _cs: critical_section::CriticalSection<'_>) -> CsRef<'a, T> {
        CsRef {
            guard: self.lock.lock(),
            cell: &self.cell,
        }
    }
}

/// A [`CsMutex`] borrow, still holding its lock. Read it with [`CsRef::borrow`]
/// or [`CsRef::borrow_mut`], which move the lock into the returned guard so the
/// lock cannot outlive the borrow that needs it.
pub struct CsRef<'a, T> {
    guard: ReentrantGuard<'a>,
    cell: &'a RefCell<T>,
}

impl<'a, T> CsRef<'a, T> {
    /// The cell, shared, holding the lock for the borrow's whole life.
    pub fn borrow(self) -> CsRefRead<'a, T> {
        let CsRef { guard, cell } = self;
        let value = cell.borrow();
        // `value` first: fields drop in declaration order, so the `RefMut` is
        // released before the lock that guards it.
        CsRefRead {
            value,
            _guard: guard,
        }
    }

    /// The cell, exclusive, holding the lock for the borrow's whole life.
    pub fn borrow_mut(self) -> CsRefWrite<'a, T> {
        let CsRef { guard, cell } = self;
        let value = cell.borrow_mut();
        CsRefWrite {
            value,
            _guard: guard,
        }
    }
}

/// A shared borrow of a [`CsMutex`], carrying its lock.
pub struct CsRefRead<'a, T> {
    value: Ref<'a, T>,
    _guard: ReentrantGuard<'a>,
}

impl<T> Deref for CsRefRead<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // `&self.value` deref-coerces `&Ref<T>` to `&T`, which is what
        // `clippy::explicit_auto_deref` asks for over `&*self.value`.
        &self.value
    }
}

/// An exclusive borrow of a [`CsMutex`], carrying its lock.
pub struct CsRefWrite<'a, T> {
    value: RefMut<'a, T>,
    _guard: ReentrantGuard<'a>,
}

impl<T> Deref for CsRefWrite<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for CsRefWrite<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // `&mut self.value` deref-coerces `&mut RefMut<T>` to `&mut T`.
        &mut self.value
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
