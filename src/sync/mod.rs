//! Synchronization primitives, and the rules that decide which one a site gets.
//!
//! # The one distinction that matters
//!
//! Two questions look alike and are not:
//!
//! * **Per-core atomicity** - "no interrupt on *this* core runs the middle of
//!   this sequence". A flag, a context swap, a park, an IPI send. The answer is
//!   `crate::sync::irq::with` and nothing else: it masks this core and needs no
//!   cross-core word, because no other core is looking.
//! * **Cross-core exclusion** - "no *other* core is inside this record". The
//!   answer is a lock with an owner, and its release is tied to the running
//!   context, so it may not outlive a switch.
//!
//! Using the first for the second is what the four-core lane found: the old
//! `critical_section::Mutex<RefCell<T>>` hands a second core the same `RefMut`
//! (the symptom is `RefCell already borrowed` on a core that never took the
//! borrow), because `critical_section` only ever bound the *compiler* to mask,
//! never the hardware to exclude. `docs/notes/` §12.4a, `docs/ARCHITECTURE.md`
//! §7 R1.
//!
//! # The shapes
//!
//! | shape | buys | may cross a park? | where |
//! |---|---|---|---|
//! | `crate::sync::irq::with` | this core's mask only | yes (it *is* the park/swap idiom) | swap, `park`, `idle`, IPI send |
//! | [`spin::Locked`] | mask + per-object cross-core lock, closure-scoped | no | a record a user task can reach |
//! | [`spin::RefLock`] | the same, in the `borrow(cs)` shape a field wants | no | field-level (`Arc<RefLock<T>>` inside a struct) |
//! | [`spin::SpinLock`] | cross-core exclusion, long hold, **no** mask | no, and no blocking at all | state no preempted task on this core can hold |
//! | [`spin::Once`] | one-time init | - | GDT/IDT |
//!
//! `spin::Mutex` is deliberately absent: busy-waiting on a lock a preempted task
//! on this core holds is a deadlock, and a sleeping mutex needs a wait queue the
//! scheduler parks on, which no measured site has asked for yet.
//!
//! [`spin::Locked`] is the default for cross-core state. It is one object: a
//! `Reentrant` (owner word + depth, so a second core spins and a same-core retake
//! nests) around a `RefCell`, entered only through `with`/`with_mut`. The closure
//! cannot leak the guard, and the mask is taken by the lock itself, so a caller
//! does not need to have arranged a critical section first. `RefLock` keeps the
//! older `borrow(cs)` call shape for a field whose holder already has a `cs`;
//! its borrow's lifetime is tied to that `cs`, so it cannot escape the mask
//! either.
//!
//! # The rules (each one has a measurement behind it)
//!
//! 1. **A cross-core lock is never held across a park, sleep, switch, IPI wait,
//!    faulting allocation, or a return to user mode.** The release is tied to
//!    the running context: a task that parks holding one has it released by
//!    nobody or by the next task. Enforced by `MAX_HELD_AT_SWITCH`, written by
//!    every switch path, and the `smp.portable::no_lock_is_held_across_a_switch`
//!    case.
//! 2. **Cross-core state gets `Locked` (or `RefLock`), never
//!    `critical_section::Mutex<RefCell<T>>`.** A site that reaches user space
//!    can run on an application processor (`docs/ROADMAP.md`'s seam item).
//! 3. **`critical_section` alone is for this core's atomicity**, and a site that
//!    uses it holds no lock across the section's end.
//! 4. **An interrupt handler takes no cross-core lock.** It touches this core's
//!    structures, or queues work for a task.
//! 5. **Lock order is the class order below**, so two locks never form an ABBA.
//!    The order is checked at acquisition for the locks that carry a class:
//!    `Locked::new_in_class` / `RefLock::new_in_class` and the task table's own
//!    `enter_class` call refuse a lower class while a higher one is held
//!    (`mpos_spin::enter_class`, whose panic names both classes). A class-0
//!    lock is an unranked leaf and is not checked.
//! 6. **A guard belongs to the core that took it** (`Guard`/`ReentrantGuard` are
//!    `!Send`): dropping it elsewhere would free someone else's lock.
//!
//! Lock classes (ascending): 10 scheduler, 20 task table, 25 address space
//! (VMA table), 30 inode/cache, 40 device queue, 50 frame allocator, 60 console.
//! A class constant lives here so the ordering is read from one place; the
//! leaf lock crate carries only the number.

//!
//! # What this module is not
//!
//! There is no `RwLock<T>`; every reader here also writes often enough that the
//! shared/exclusive split would buy nothing. `docs/modules/sync.md` has the site
//! counts.

/// Ordering classes, ascending. See the module docs' rule 5.
pub const CLASS_SCHEDULER: u8 = 10;
/// The machine-wide task table (`sched::runtime::task`'s `TABLE_OWNER`).
pub const CLASS_TASK_TABLE: u8 = 20;
/// A process's VMA table (`Mm::vmas`), always taken under the task table and
/// never holding it.
pub const CLASS_ADDRESS_SPACE: u8 = 25;
pub const CLASS_INODE_CACHE: u8 = 30;
pub const CLASS_DEVICE_QUEUE: u8 = 40;
pub const CLASS_FRAME_ALLOCATOR: u8 = 50;
pub const CLASS_CONSOLE: u8 = 60;

pub mod spin;

/// The interrupt mask, as a value: [`irq::with`] replaces `critical_section::with`
/// and [`irq::mask`] gives the guard a caller can hold across a call (a context
/// switch is the case that made the closure shape wrong).
pub use mpos_irq as irq;
