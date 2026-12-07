//! Synchronization primitives: the two lock shapes this kernel uses, and the
//! one it refuses.
//!
//! # Two shapes, because there are two kinds of state
//!
//! **One core's state** - the run queue, a device's registers, the console, a
//! task's own fields - is guarded by `critical_section::Mutex<RefCell<T>>`.
//! The mutex masks interrupts on acquire and restores them on release, and on
//! one core that *is* mutual exclusion: a preempting interrupt cannot reach the
//! state, and neither can a task, because there is nowhere else to run. The
//! `RefCell` gives interior mutability without `unsafe`.
//!
//! **State two cores touch** - the task table, a filesystem's cache, a socket's
//! receive queue, the entropy pool - needs the masking *plus* something the
//! other core will see. That is [`spin::CsMutex`], and it is the standard shape
//! for any record an application processor can reach. It keeps the
//! `critical_section::Mutex` call shape (`borrow(cs)`), but the borrow stays
//! exclusive until it ends rather than only until the interrupt mask lifts, and
//! a second core spins for it. Why a plain `RefCell` inside a
//! `critical_section::Mutex` is **not** enough: the compiler cannot tell a
//! one-core section from a cross-core one, so a section that looks single-core
//! still hands a second core the same `RefMut` - the symptom is
//! `RefCell already borrowed` on a core that never took the borrow
//! (`docs/notes/` §12.4a, `docs/ARCHITECTURE.md` §7 R1).
//!
//! `spin::Mutex` is deliberately never used: busy-waiting on a lock held by a
//! task this same core just preempted would deadlock. [`spin::SpinLock`] is the
//! one primitive that busy-waits, and it is safe only under a contract its
//! module doc states - it guards state no preempted task on this core can hold,
//! and it is taken *inside* a critical section, never across a park
//! (`docs/ARCHITECTURE.md` §7 R5).
//!
//! `spin::Once` is used in exactly two places (`arch::x86_64::gdt` and
//! `arch::x86_64::idt`) for one-time hardware initialization that must
//! happen exactly once.
//!
//! All `critical_section` acquisitions go through `critical_section::with`,
//! provided by each machine's `critical` module on the bare-metal targets and by
//! the standard library on the host test target.
//!
//! # What this module is not
//!
//! There is no sleeping `Mutex<T>` and no `RwLock<T>`. A sleeping lock needs a
//! wait queue per lock and the scheduler to park on it; the shapes above cover
//! every site today, and a lock that can sleep is a decision to make when a
//! measurement asks for one (`docs/modules/sync.md` has the site counts).

pub mod spin;
