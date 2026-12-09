//! The host body: a process-wide mutex plus a thread-local nesting flag.
//!
//! A hosted build has no interrupt flag to mask, so "no interrupt preempts this
//! core" becomes "no other thread is inside the region" - the same contract the
//! `critical-section` crate's `std` feature provided, which is what host unit
//! tests were already written against. Re-entry is tracked per thread, so a
//! nested mask on the thread that already holds the mutex does not deadlock.

use std::cell::{Cell, RefCell};
use std::sync::{Mutex, MutexGuard};

static GLOBAL: Mutex<()> = Mutex::new(());

std::thread_local! {
    /// How many masks this thread is inside.
    static DEPTH: Cell<usize> = const { Cell::new(0) };
    /// The global guard, held by the outermost masked region on this thread.
    static GUARD: RefCell<Option<MutexGuard<'static, ()>>> = const { RefCell::new(None) };
}

/// The hosted [`crate::IrqGuard`]: holds the global guard while outermost.
pub struct IrqGuard {
    outermost: bool,
    _pin: core::marker::PhantomData<*const ()>,
}

/// Mask this thread until the returned guard drops.
pub fn mask() -> IrqGuard {
    let nested = DEPTH.with(|depth| {
        let depth_now = depth.get();
        depth.set(depth_now + 1);
        depth_now > 0
    });
    if !nested {
        // Poison only means a previous holder panicked mid-region; the region
        // still has to end, exactly as the `critical-section` std body did.
        let guard = match GLOBAL.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        GUARD.with(|slot| *slot.borrow_mut() = Some(guard));
    }
    IrqGuard {
        outermost: !nested,
        _pin: core::marker::PhantomData,
    }
}

impl Drop for IrqGuard {
    fn drop(&mut self) {
        if self.outermost {
            // Dropping the guard unlocks, and the flag is cleared after so a
            // thread-local read never sees "free" while the mutex is held.
            GUARD.with(|slot| *slot.borrow_mut() = None);
            DEPTH.with(|depth| depth.set(0));
        } else {
            DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
        }
    }
}
