#![no_std]

//! A spinning mutual-exclusion lock, for the surface two cores share.
//!
//! Three shapes live here, and the distinction between them is the whole
//! doctrine (`docs/ARCHITECTURE.md` §7):
//!
//! **`CsMutex<T>`** is the standard one for state an application processor can
//! reach. It keeps the `critical_section::Mutex<RefCell<T>>` call shape
//! (`borrow(cs)`), but its borrow stays exclusive until the borrow ends rather
//! than only until the interrupt mask lifts, and a second core spins for it.
//! The masking alone is *not* enough across cores: the compiler cannot tell a
//! one-core section from a cross-core one, so a plain `RefCell` in a
//! `critical_section::Mutex` still hands a second core the same `RefMut` - the
//! symptom is `RefCell already borrowed` on a core that never took the borrow.
//! [`Reentrant`] is what makes the same-core case free (a core that already
//! holds the lock does not spin on itself) and reports a violation when a
//! section is entered twice without ending the first.
//!
//! **`SpinLock<T>`** does not mask anything, so it may only guard state that no
//! preempted task on this core can hold - state touched from an interrupt
//! handler that has already masked, or from code that has no scheduler at all
//! (the boot, and an application processor before it has tasks). Written with
//! Linux's `spinlock_t` contract in mind: acquire and release are
//! `Acquire`/`Release`, so the protected writes are ordered around the lock and
//! nothing else needs a fence. It is deliberately not used to replace any
//! `critical_section` site: doing so is the tier-2 conversion, and a spin lock
//! held across a preemption point on the same core deadlocks exactly as
//! `spin::Mutex` would (`docs/ARCHITECTURE.md` §7 R5).
//!
//! **`Once<T>`** is for one-time hardware initialization that must happen
//! exactly once, and is used in exactly two places (the x86_64 `gdt` and `idt`).
//!
//! `spin::Mutex` - a lock that busy-waits without masking - is never used: a
//! task preempted while holding one would deadlock its own core.

use core::cell::{Ref, RefCell, RefMut, UnsafeCell};
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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

/// A value behind a cross-core lock that **cannot be borrowed out**.
///
/// `CsMutex` keeps the `critical_section::Mutex<RefCell<T>>` call shape, and that
/// shape is its one remaining hole: `state.borrow(cs).borrow_mut()` hands the
/// `RefMut` to the caller, who takes it wherever they like - across a park, into
/// an interrupt handler, or out of the critical section entirely. Three defects
/// in this tree were exactly that: `PMM` read through a bare borrow while the
/// allocator mutated it, `render`'s queues pushed from a user task's core while
/// the render task popped on another, and `net`'s four globals before them. Each
/// was a `critical_section` that excluded one core while the value was reached
/// from two.
///
/// This type closes it by construction: the only way to the value is a closure,
/// the lock cannot outlive the call, and the closure cannot return a reference
/// to the value (`F: FnOnce(&T) -> R` with `R` free of the borrow - the compiler
/// enforces that, not a comment). A caller therefore cannot hold the borrow
/// while parking, and cannot carry it to a second core.
///
/// It is `SpinLock` + interrupt masking, the same pair `CsMutex` uses, so a
/// conversion from `CsMutex` changes the call sites and nothing else.
pub struct Cell<T> {
    lock: Reentrant,
    cell: RefCell<T>,
}

// SAFETY: the `RefCell` is reachable only inside a closure run while this core
// holds `lock`; `T: Send` plus the atomic hand-off makes that exclusive across
// cores, and the closure's `R` cannot borrow the value.
unsafe impl<T: Send> Sync for Cell<T> {}

impl<T> Cell<T> {
    /// A cell holding `value`, unlocked.
    pub const fn new(value: T) -> Self {
        Self {
            lock: Reentrant::new(),
            cell: RefCell::new(value),
        }
    }

    /// Run `f` with shared access to the value, holding both locks for the
    /// whole call.
    ///
    /// **This type masks interrupts itself.** That is the difference from
    /// [`CsMutex::borrow`], which takes a `cs` the caller already holds and so
    /// still leaves "did I remember the critical section" to the caller. A
    /// `Cell` takes no `cs`: the mask and the cross-core lock are both acquired
    /// here and released before `f` returns, so there is no state in which a
    /// caller can hold the value unprotected. The closure is the only path to
    /// the value, and its return type cannot borrow from it.
    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        critical_section::with(|_cs| {
            let _guard = self.lock.lock();
            f(&self.cell.borrow())
        })
    }

    /// [`Cell::with`] with exclusive access.
    pub fn with_mut<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        critical_section::with(|_cs| {
            let _guard = self.lock.lock();
            f(&mut self.cell.borrow_mut())
        })
    }

    /// Build the whole value once, at boot, through a mutable reference.
    ///
    /// The one door a `static` can still reach, and it needs `&mut self`: a
    /// caller holding `&mut` is the only owner, so nothing else can be reading.
    pub fn get_mut(&mut self) -> &mut T {
        // SAFETY: `&mut self` excludes every other reference.
        unsafe { &mut *self.cell.as_ptr() }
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

/// The core a lock owner runs on, until the kernel installs the real answer.
///
/// The primitive lives in this leaf because the machine layer and the pure
/// crates name it too, and neither may read the kernel's `hal`. The kernel
/// hands the answer in once, before the first application processor runs;
/// until then every context is the boot core's, which is what a boot before
/// SMP needs.
static CORE_INDEX: AtomicUsize = AtomicUsize::new(0);

/// Install the machine's "which core is this" answer.
///
/// `f` must be the machine's own register read, not something that can change
/// while a lock is held.
pub fn set_core_index(f: fn() -> usize) {
    CORE_INDEX.store(f as usize, Ordering::Release);
}

/// The owner token for this context: `0` means "nobody", so every core is
/// offset by one and a lock taken before the hook is installed belongs to the
/// boot core.
pub fn core_token() -> usize {
    let raw = CORE_INDEX.load(Ordering::Acquire);
    if raw == 0 {
        return 1;
    }
    // SAFETY: the only writer is `set_core_index`, storing a `fn() -> usize`
    // that this same program defined; the `Release`/`Acquire` pair publishes it.
    let f: fn() -> usize = unsafe { core::mem::transmute::<usize, fn() -> usize>(raw) };
    f() + 1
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
        let me = core_token();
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
                Err(holder) => {
                    let mut spins = 0u32;
                    while self.owner.load(Ordering::Relaxed) != 0 {
                        core::hint::spin_loop();
                        spins = spins.wrapping_add(1);
                        // A lock held across a preemption point on its own core
                        // is a deadlock, and the shape that produces one is a
                        // spin with no report: say who holds it, once, so the
                        // machine's silence names a core rather than nothing.
                        // The report goes through an injected hook for the same
                        // reason every other kernel service here is injected -
                        // this crate cannot name a console.
                        if spins == SPIN_REPORT_AFTER {
                            report_held(holder);
                        }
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

/// How many spins a waiter makes before it says who holds the lock.
///
/// Not a timeout - nothing is given up - but a machine that stops scheduling
/// otherwise reports nothing at all, and "core 3 has held this word for
/// several seconds" is the one fact that turns a silence into a diagnosis.
pub const SPIN_REPORT_AFTER: u32 = 40_000_000;

/// Where [`Reentrant`]'s report goes, or 0 for nowhere.
///
/// A function pointer rather than a call, so this crate stays free of any
/// console: the kernel installs its printer at boot with [`set_report_hook`],
/// and a host test leaves it unset.
static REPORT_HOOK: AtomicUsize = AtomicUsize::new(0);

/// Install the report hook - a `fn(holder: usize)`.
pub fn set_report_hook(hook: fn(usize)) {
    REPORT_HOOK.store(hook as usize, Ordering::Release);
}

fn report_held(holder: usize) {
    let hook = REPORT_HOOK.load(Ordering::Acquire);
    if hook != 0 {
        // SAFETY: the word was stored from a `fn(usize)` by `set_report_hook`,
        // and a function's address is valid for the life of the image.
        let hook: fn(usize) = unsafe { core::mem::transmute(hook) };
        hook(holder);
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
