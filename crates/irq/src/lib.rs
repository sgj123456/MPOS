#![no_std]

//! The interrupt mask, as a value.
//!
//! This crate replaces the `critical-section` crate in this tree, and it exists
//! because that crate's one shape - a closure handed a token - is the wrong
//! shape in two places (`docs/notes/17-smp-deferral.md`):
//!
//! * **The mask is a statement, not a region.** A context switch can happen
//!   inside a `with` body, and the switch needs the mask to hold *across
//!   everything `switch_context` does*, including the return from the call that
//!   will release it. [`mask`] returns an [`IrqGuard`] that lives until it is
//!   dropped, so a piece of code can hold the mask across a call and say so.
//! * **The token's lifetime is a type-level trick.** `RefLock::borrow` used to
//!   tie its borrow to the `CriticalSection` token only because the token's
//!   lifetime was the shorter of the two; a guard that must be named and carried
//!   has no such lifetime to borrow. Here [`Cs`] is still a token with a
//!   lifetime, so the "a borrow cannot outlive the mask" property survives.
//!
//! What this crate does **not** do is make the mask a lock. It buys per-core
//! atomicity only: no interrupt on *this* core runs the middle of the guarded
//! sequence. Cross-core exclusion is `mpos_spin::Locked`/`RefLock`/`SpinLock`,
//! every one of which takes its own mask - and that ordering (mask first, then
//! the cross-core word) is what keeps two cores from deadlocking on each
//! other's mask.
//!
//! # The two bodies
//!
//! The machine body is two symbols each port supplies (`arch/<arch>/irq.rs`),
//! declared `extern "Rust"` and linked unconditionally: a machine that forgets
//! one fails to link rather than silently running unmasked. The host body is a
//! process-wide `std::sync::Mutex` plus a thread-local nesting flag - the same
//! contract `critical-section`'s `std` feature had, so host unit tests that run
//! in parallel threads keep excluding one another.

use core::marker::PhantomData;

/// The host body needs the one `std` item a hosted build has: a real mutex.
/// Only hosted targets link it; bare metal has no `std` to link.
#[cfg(not(target_os = "none"))]
extern crate std;

/// Proof that this core's interrupts are masked, and that restoring them is
/// this guard's job.
///
/// `!Send` on purpose: the mask is a fact about *this* core's interrupt state,
/// so carrying the guard to another core and dropping it there would unmask a
/// core that never masked. The drop restores what the core had on entry, so a
/// nested mask does not unmask early.
#[cfg(target_os = "none")]
pub struct IrqGuard {
    was_enabled: bool,
    _pin: PhantomData<*const ()>,
}

#[cfg(target_os = "none")]
unsafe extern "Rust" {
    /// Mask interrupts on this core; returns whether they were enabled.
    fn mpos_irq_mask() -> bool;
    /// Restore the state [`mpos_irq_mask`] reported.
    fn mpos_irq_unmask(was_enabled: bool);
}

/// Mask interrupts on this core until the returned guard drops.
#[cfg(target_os = "none")]
#[inline]
pub fn mask() -> IrqGuard {
    // SAFETY: the symbols are supplied by this machine's port (`arch/<arch>/irq.rs`)
    // and the extern block is the crate boundary that makes a missing one a link
    // error. They touch only the local interrupt flag.
    let was_enabled = unsafe { mpos_irq_mask() };
    IrqGuard {
        was_enabled,
        _pin: PhantomData,
    }
}

#[cfg(target_os = "none")]
impl Drop for IrqGuard {
    fn drop(&mut self) {
        // SAFETY: this guard was produced by `mask`, so exactly one unmask is owed.
        unsafe { mpos_irq_unmask(self.was_enabled) }
    }
}

#[cfg(not(target_os = "none"))]
mod host_body;

#[cfg(not(target_os = "none"))]
pub use host_body::{IrqGuard, mask};

/// The token a guarded body is handed, tying a borrow to the mask's lifetime.
///
/// It is a zero-sized proof that the caller is inside a masked region, kept in
/// the signature of [`crate::with`] and of `mpos_spin::RefLock::borrow` so a
/// borrow cannot outlive the mask that makes it safe - the property the
/// `critical_section` token had, kept without that crate.
#[derive(Clone, Copy)]
pub struct Cs<'a> {
    _p: PhantomData<&'a ()>,
}

impl Cs<'_> {
    /// A token for a caller that already holds an [`IrqGuard`].
    ///
    /// The lifetime is the guard's borrow, which is what makes the token
    /// usable only while the guard lives.
    #[inline]
    pub fn of_guard<'a>(_guard: &'a IrqGuard) -> Cs<'a> {
        Cs { _p: PhantomData }
    }
}

/// Run `f` with this core's interrupts masked for its whole body.
///
/// The mask is released after `f` returns; its return type cannot borrow from
/// the token, so nothing it hands back outlives the mask.
#[inline]
pub fn with<R>(f: impl FnOnce(Cs<'_>) -> R) -> R {
    let guard = mask();
    f(Cs::of_guard(&guard))
}

/// A value reachable only while this core's interrupts are masked.
///
/// This is `critical_section::Mutex<T>`'s shape, kept for the two sites that
/// genuinely need it - the kernel heap's same-core re-entry catcher (whose
/// cross-core exclusion is a `SpinLock` beside it) and the task table (whose
/// cross-core owner word is `TABLE_OWNER`). **It is not a lock across cores**:
/// two cores both masking their own interrupts still reach the value. `Sync` is
/// claimed only for `T: Send` because that is the most the mask can honestly
/// promise - a site that needs cross-core exclusion must put a `Reentrant` in
/// front of it, which is what `RefLock`/`Locked` are.
pub struct Masked<T> {
    value: core::cell::UnsafeCell<T>,
}

// SAFETY: every access goes through a `Cs` token, whose lifetime is a live
// mask on the calling core. That excludes interrupts and preemption on this
// core; it does *not* exclude another core, which is why the type is documented
// as a mask and not a lock, and why every production user pairs it with a
// cross-core lock.
unsafe impl<T: Send> Sync for Masked<T> {}

impl<T> Masked<T> {
    /// A masked value, unmasked.
    pub const fn new(value: T) -> Self {
        Self {
            value: core::cell::UnsafeCell::new(value),
        }
    }

    /// Shared access, under the caller's mask.
    #[inline]
    pub fn borrow<'a>(&'a self, _cs: Cs<'a>) -> &'a T {
        // SAFETY: the token proves this core is masked, and `&'a self` proves
        // no `&mut` exists.
        unsafe { &*self.value.get() }
    }

    /// Exclusive access, under the caller's mask.
    #[inline]
    pub fn borrow_mut<'a>(&'a self, _cs: Cs<'a>) -> &'a mut T {
        // SAFETY: as `borrow`; the `&'a mut` is handed out once because only a
        // masked region can reach this, and a mask cannot be re-entered on the
        // same core by an interrupt.
        unsafe { &mut *self.value.get() }
    }

    /// The value through a unique borrow, for a `static`'s one-time build.
    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mask_nests_on_one_thread_and_restores_once() {
        let outer = mask();
        // A second mask on the same thread must not deadlock on the global
        // mutex; that is the re-entrancy the kernel relies on when a `Locked`
        // body calls another one.
        let inner = mask();
        drop(inner);
        assert_eq!(with(|_cs| 7), 7);
        drop(outer);
    }

    #[test]
    fn one_token_can_make_several_borrows() {
        let cell = Masked::new(0u32);
        let seen = with(|cs| {
            *cell.borrow_mut(cs) = 9;
            *cell.borrow(cs)
        });
        assert_eq!(seen, 9);
    }

    #[test]
    fn the_mask_excludes_other_threads() {
        static COUNTER: Masked<usize> = Masked::new(0);
        let bump = || {
            for _ in 0..500 {
                with(|cs| *COUNTER.borrow_mut(cs) += 1);
            }
        };
        std::thread::scope(|scope| {
            scope.spawn(bump);
            scope.spawn(bump);
        });
        assert_eq!(with(|cs| *COUNTER.borrow(cs)), 1000);
    }
}
