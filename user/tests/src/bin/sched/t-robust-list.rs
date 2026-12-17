//! t-robust-list - a thread that dies holding a robust mutex leaves it
//! `FUTEX_OWNER_DIED`, which is how `pthread_mutex_lock` learns to answer
//! `EOWNERDEAD` instead of blocking for ever.
//!
//! Linux's `exit_robust_list` walks the head a thread registered with
//! `set_robust_list`: for every entry still holding a lock it sets the
//! `FUTEX_OWNER_DIED` bit and clears the owner bits. Measured on a current
//! host (Linux 7.2.14, the `r.c` probe) the word after the holder's exit read
//! `0x40000000` - `OWNER_DIED` with no owner, and no `WAITERS` bit when
//! nobody waited.
//!
//! This kernel stored the head and handed it back but never walked it, so the
//! word stayed naming the dead thread. The claims below fail on a kernel that
//! does not walk, which is the counterfactual: the lock word still carries the
//! holder's tid and no `OWNER_DIED` bit.
//!
//! The list is built by hand rather than through a libc's mutex, because the
//! layout *is* the contract under test - musl would hide which node the kernel
//! was expected to follow.

use std::sync::atomic::{AtomicUsize, Ordering};

use mpos_user_tests::Report;

/// `struct robust_list_head`: the sentinel the walk stops at, the distance
/// from a link node to its lock word, and the entry an operation is in flight
/// on. Twenty-four bytes, the length `set_robust_list` accepts.
#[repr(C)]
struct RobustHead {
    /// `struct robust_list.list`: the sentinel. Its `next` chains into the
    /// entries and the last entry's `next` comes back here.
    sentinel: usize,
    /// `long futex_offset`.
    futex_offset: isize,
    /// `struct robust_list *list_op_pending`.
    list_op_pending: usize,
}

/// One robust mutex: the link node first, the lock word immediately after it,
/// so `futex_offset` is the distance from `node` to `word`.
#[repr(C)]
struct RobustMutex {
    node: usize,
    word: u32,
    _pad: u32,
}

/// The entry the holder links in. `static` because the dying thread's exit
/// walk must still find it after the thread is gone.
#[repr(C)]
struct Shared {
    head: RobustHead,
    lock: RobustMutex,
}

/// A `UnsafeCell` is not `Sync`, so the block carries the promise itself: the
/// only concurrent access is the holder's single lock-word store and the
/// parent's read after `ARMED`, which the `ARMED` release/acquire pair orders.
struct SharedBlock(core::cell::UnsafeCell<Shared>);
// SAFETY: see the type comment - access is ordered by `ARMED`.
unsafe impl Sync for SharedBlock {}

/// The word and its list node, in one place so no allocator can move them.
/// `UnsafeCell` because the block is written by setup and the holder and read
/// by the parent and the kernel - interior mutability is exactly what this is.
static SHARED: SharedBlock = SharedBlock(core::cell::UnsafeCell::new(Shared {
    head: RobustHead {
        sentinel: 0,
        futex_offset: 0,
        list_op_pending: 0,
    },
    lock: RobustMutex {
        node: 0,
        word: 0,
        _pad: 0,
    },
}));

/// The lock word's `FUTEX_OWNER_DIED`, as `linux/futex.h` numbers it.
const FUTEX_OWNER_DIED: u32 = 1 << 30;
/// The low thirty bits name the owner.
const FUTEX_TID_MASK: u32 = 0x3fff_ffff;

/// Set once the holder has taken the lock, so the parent reads a word that
/// was armed rather than a zero it merely found early.
static ARMED: AtomicUsize = AtomicUsize::new(0);

/// Mutable access to the shared block. The holder writes the head's three
/// words and the lock word, and the parent reads the lock word; both are
/// plain memory the kernel also reads, so the pointer is the honest shape of
/// "one block two threads and the kernel touch".
fn shared() -> &'static mut Shared {
    // SAFETY: the block is a `UnsafeCell`, and every write below happens
    // while `ARMED` is 0 (setup) or is the single lock word (the holder), with
    // the parent only reading after `ARMED` is 1.
    unsafe { &mut *SHARED.0.get() }
}

/// The address of the lock word alone, for the holder thread: it needs no
/// `&mut` to the whole block, and taking one would borrow across the parent's
/// own reads.
fn lock_word_address() -> usize {
    // SAFETY: address arithmetic only; no reference is formed.
    unsafe { core::ptr::addr_of!((*SHARED.0.get()).lock.word) as usize }
}

/// The address of the head, which is what `set_robust_list` takes.
fn head_address() -> usize {
    // SAFETY: address arithmetic only; no reference is formed.
    unsafe { core::ptr::addr_of!((*SHARED.0.get()).head) as usize }
}

fn set_robust_list(head: usize, len: usize) -> isize {
    unsafe { libc::syscall(libc::SYS_set_robust_list, head, len) as isize }
}

fn main() {
    println!("t-robust-list");
    let mut r = Report::new();

    let shared = shared();
    let sentinel = &shared.head.sentinel as *const usize as usize;
    let node = &shared.lock.node as *const usize as usize;
    let word = &shared.lock.word as *const u32 as usize;

    // The layout the kernel will walk: the sentinel's `next` is the entry's
    // node, the node's `next` comes back to the sentinel, and
    // `futex_offset` is the node-to-word distance.
    shared.head.sentinel = node;
    shared.head.futex_offset = word.wrapping_sub(node) as isize;
    shared.head.list_op_pending = 0;
    shared.lock.node = sentinel;
    shared.lock.word = 0;

    // A wrong size is refused before anything else, and 24 is the one Linux
    // accepts; the registration this claim checks happens **in the holder**
    // below, because the robust list is the *thread's* - measured, `r.c`: a
    // head the main thread registered is not the one the exiting thread's
    // `exit_robust_list` walks, and the word stayed naming the dead tid.
    r.check(
        "a wrong head size answers EINVAL",
        set_robust_list(sentinel, core::mem::size_of::<RobustHead>() - 1) == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL),
    );

    // The holder registers its own head, takes the lock and exits without
    // releasing it. `spawn` is joined below: the walk runs on the thread's
    // own way out, inside `join`.
    ARMED.store(0, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .spawn(|| {
            let head = head_address();
            let registered = set_robust_list(head, core::mem::size_of::<RobustHead>()) == 0;
            let word = lock_word_address();
            // The owner is this thread's own tid, as a libc's mutex writes it.
            let tid = unsafe { libc::syscall(libc::SYS_gettid) as u32 };
            unsafe { core::ptr::write_volatile(word as *mut u32, tid) };
            ARMED.store(if registered { 1 } else { 2 }, Ordering::Release);
            // Return from the thread body: on Linux that is `exit`, and the
            // exit path is what walks the robust list.
        })
        .expect("spawn a holder thread");

    // Wait until the holder has taken the lock before letting it exit, so the
    // word is armed when the walk happens.
    let mut spins = 0usize;
    while ARMED.load(Ordering::Acquire) == 0 && spins < 100_000_000 {
        spins += 1;
        std::hint::spin_loop();
    }
    let armed = ARMED.load(Ordering::Acquire);
    r.check(
        &format!("the holder registered its own head ({armed})"),
        armed == 1,
    );
    let _ = spawned.join();

    // The walk runs on the thread's own way out, which is inside `join`.
    let after = unsafe { core::ptr::read_volatile(word as *const u32) };
    let owner = after & FUTEX_TID_MASK;
    r.check(
        &format!("the dead holder's word is marked FUTEX_OWNER_DIED ({after:#x})"),
        after & FUTEX_OWNER_DIED != 0,
    );
    r.check(
        &format!("and its owner bits are cleared ({after:#x})"),
        owner == 0,
    );

    r.finish()
}
