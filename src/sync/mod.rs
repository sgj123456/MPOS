//! Synchronization primitives.
//!
//! This kernel is uniprocessor. Disabling interrupts **is** the mutual
//! exclusion mechanism — there is no second core to contend with. The
//! universal pattern is `critical_section::Mutex<RefCell<T>>`: the mutex
//! disables interrupts on acquire and restores them on release; the
//! `RefCell` provides interior mutability without `unsafe`.
//!
//! `spin::Mutex` is deliberately never used: busy-waiting on a lock held
//! by a task this same core just preempted would deadlock.
//!
//! [`spin::SpinLock`] is the one primitive that does busy-wait, and its module
//! doc states the contract that keeps that safe: it may guard only state no
//! preempted task on this core can hold - boot-time state, and later a second
//! core's. It replaces no `critical_section` site today.
//!
//! `spin::Once` is used in exactly two places (`arch::x86_64::gdt` and
//! `arch::x86_64::idt`) for one-time hardware initialization that must
//! happen exactly once.
//!
//! All lock acquisitions go through `critical_section::with`, which is
//! provided by `arch::x86_64::critical` on the bare-metal target and by
//! the standard library on the host test target.
//!
//! # Higher-level synchronization
//!
//! [`spin::SpinLock`] exists now (host-tested), because the SMP tier-1 registry
//! and a future application processor need a lock that does not mask and does
//! not sleep. A sleeping `Mutex<T>` and an `RwLock<T>` remain future work: a
//! sleeping lock needs the scheduler to exist and a wait queue per lock, which
//! only pays for itself once more than one core contends.

pub mod spin;
