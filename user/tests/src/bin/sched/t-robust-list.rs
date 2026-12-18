//! t-robust-list - what a thread's death owes the mutexes its robust list
//! named.
//!
//! Linux's `exit_robust_list` does not have one answer; it reads the word and
//! decides. Measured on Linux 7.3.6 (the `death_matrix.c` probe, six cases), a
//! dying thread's exit:
//!
//! | the word when the thread dies | Linux's answer |
//! |---|---|
//! | owner = this thread, no waiters | store `OWNER_DIED`, owner cleared (`0x40000000`) |
//! | owner = this thread, `WAITERS` set | store `0xc0000000` - `OWNER_DIED` **kept with WAITERS** - and wake one |
//! | owner = **another live thread** | **nothing**, and no wake |
//! | owner = 0, `WAITERS` set, **pending** | **wake one, store nothing** (an unlock in flight) |
//! | owner = 0, `WAITERS` set, **listed** | **nothing** |
//! | owner = 0, no waiters | **nothing** |
//!
//! This kernel's first walk marked every non-zero word and woke nobody, which
//! passed only the first row. The claims below are the four that differ, plus
//! the registration pair.
//!
//! The list is built by hand rather than through a libc's mutex, because the
//! layout *is* the contract under test - musl would hide which node the kernel
//! was expected to follow.

use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering};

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
    /// `AtomicU32` rather than `u32`: the holder, the parent and a raw waiter
    /// all touch this word, and the layout is the `u32`'s (which is what the
    /// ABI pins, not the Rust type).
    word: AtomicU32,
    _pad: u32,
}

/// The head and the entry, in one block so no allocator can move them and the
/// dying thread's exit walk still finds them after the thread is gone.
#[repr(C)]
struct Shared {
    head: RobustHead,
    lock: RobustMutex,
}

impl Shared {
    const fn new() -> Self {
        Shared {
            head: RobustHead {
                sentinel: 0,
                futex_offset: 0,
                list_op_pending: 0,
            },
            lock: RobustMutex {
                node: 0,
                word: AtomicU32::new(0),
                _pad: 0,
            },
        }
    }
}

/// A `UnsafeCell` is not `Sync`, so the block carries the promise itself: only
/// the holder thread writes it (setup, then the word), and the parent reads it
/// after `ARMED`, which the `ARMED` release/acquire pair orders.
struct SharedBlock(core::cell::UnsafeCell<Shared>);
// SAFETY: see the type comment - access is ordered by `ARMED`.
unsafe impl Sync for SharedBlock {}

/// One block per case, because each case needs a list of its own and the
/// kernel walks each dying thread's registered head.
static BLOCKS: [SharedBlock; 7] = [
    SharedBlock(core::cell::UnsafeCell::new(Shared::new())),
    SharedBlock(core::cell::UnsafeCell::new(Shared::new())),
    SharedBlock(core::cell::UnsafeCell::new(Shared::new())),
    SharedBlock(core::cell::UnsafeCell::new(Shared::new())),
    SharedBlock(core::cell::UnsafeCell::new(Shared::new())),
    SharedBlock(core::cell::UnsafeCell::new(Shared::new())),
    SharedBlock(core::cell::UnsafeCell::new(Shared::new())),
];

/// The lock word's bits, as `linux/futex.h` numbers them.
const FUTEX_WAITERS: u32 = 1 << 31;
const FUTEX_OWNER_DIED: u32 = 1 << 30;
/// The low thirty bits name the owner.
const FUTEX_TID_MASK: u32 = 0x3fff_ffff;

const FUTEX_WAIT: i32 = 0;

/// `1` once the holder has armed the word, `2` if its registration failed.
static ARMED: [AtomicUsize; 7] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];
/// Set by the parent to let the holder exit.
static DIE: [AtomicUsize; 7] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];
/// `1` once a case's raw waiter is parked (it set `WAITERS` itself, as a
/// libc's `__lll_lock_wait` does before its `FUTEX_WAIT`).
static PARKED: [AtomicUsize; 7] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];
/// The waiter's `FUTEX_WAIT` answer: `-1` while it has not returned.
static WAITER_RC: [AtomicI32; 7] = [
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
    AtomicI32::new(-1),
];

fn shared(i: usize) -> &'static mut Shared {
    // SAFETY: the block is a `UnsafeCell`; every write happens inside the
    // case's own holder thread (setup and one word), and the parent only reads
    // after `ARMED[i]` is 1.
    unsafe { &mut *BLOCKS[i].0.get() }
}

fn word_address(i: usize) -> usize {
    // SAFETY: address arithmetic only; no reference is formed.
    unsafe { core::ptr::addr_of!((*BLOCKS[i].0.get()).lock.word) as *const u32 as usize }
}

fn head_address(i: usize) -> usize {
    // SAFETY: address arithmetic only; no reference is formed.
    unsafe { core::ptr::addr_of!((*BLOCKS[i].0.get()).head) as usize }
}

fn set_robust_list(head: usize, len: usize) -> isize {
    unsafe { libc::syscall(libc::SYS_set_robust_list, head, len) as isize }
}

fn raw_futex(word: usize, op: i32, expected: u32) -> i32 {
    unsafe { libc::syscall(libc::SYS_futex, word, op, expected, 0usize, 0usize, 0usize) as i32 }
}

/// Spin until `flag[i]` is non-zero, bounded so a broken kernel reddens the
/// claim instead of hanging the lane.
fn wait_for(flag: &[AtomicUsize; 7], i: usize) -> bool {
    let mut spins = 0usize;
    while flag[i].load(Ordering::Acquire) == 0 && spins < 200_000_000 {
        spins += 1;
        std::hint::spin_loop();
    }
    flag[i].load(Ordering::Acquire) != 0
}

/// Arm case `i`: the holder links its own entry, writes the word the case
/// describes, and waits for `DIE[i]`. Runs on the holder thread, which is the
/// one whose death the kernel walks.
fn holder(case: usize, word_value: u32, pending: bool, listed: bool) {
    let block = shared(case);
    let node = &block.lock.node as *const usize as usize;
    let word = &block.lock.word as *const AtomicU32 as *const u32 as usize;
    let sentinel = &block.head.sentinel as *const usize as usize;

    block.head.futex_offset = word.wrapping_sub(node) as isize;
    block.head.list_op_pending = 0;
    block.lock.node = sentinel;

    let registered = set_robust_list(head_address(case), core::mem::size_of::<RobustHead>()) == 0;

    // The empty circle is `list.next == &head->list` - the sentinel pointing
    // at itself - **not** a zero. Measured the hard way: with a zero there,
    // Linux's walk dereferences NULL and never reaches `list_op_pending`, so
    // the pending row's waiter is never woken.
    block.head.sentinel = sentinel;
    block.lock.word.store(word_value, Ordering::Release);
    if listed {
        block.head.sentinel = node;
    }
    if pending {
        block.head.list_op_pending = node;
    }
    ARMED[case].store(if registered { 1 } else { 2 }, Ordering::Release);

    while DIE[case].load(Ordering::Acquire) == 0 {
        std::hint::spin_loop();
    }
    // Return from the thread body: on Linux that is `exit`, and the exit path
    // is what walks the robust list.
}

/// A raw waiter: set `WAITERS` on a held word the way a libc does, park, and
/// record the answer. `-1` stays while it is still parked.
fn waiter(case: usize) {
    let word = word_address(case);
    // SAFETY: the case's own word, aligned, and only the waiter and the holder
    // write it - the parent reads after `ARMED`.
    let cell = unsafe { &*(word as *const AtomicU32) };
    // A libc's `__lll_lock_wait` sets `WAITERS` itself and only then waits.
    // A word already queued (the pending/unlock-in-flight case) needs no CAS;
    // a held word gets one; a *free* word is a case this test does not build.
    loop {
        let cur = cell.load(Ordering::Acquire);
        if cur & FUTEX_WAITERS != 0 {
            break;
        }
        if cur & FUTEX_TID_MASK == 0 {
            WAITER_RC[case].store(-2, Ordering::Release);
            return;
        }
        let want = cur | FUTEX_WAITERS;
        if cell
            .compare_exchange(cur, want, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            break;
        }
    }
    PARKED[case].store(1, Ordering::Release);
    let rc = raw_futex(word, FUTEX_WAIT, cell.load(Ordering::Acquire));
    // `0` woken, `EAGAIN` the word moved, anything else is not this test's.
    WAITER_RC[case].store(rc, Ordering::Release);
}

fn main() {
    println!("t-robust-list");
    let mut r = Report::new();

    // The registration pair, unchanged from when this pin was written: a
    // wrong size is refused and 24 is the one Linux accepts.
    let sentinel = &shared(0).head.sentinel as *const usize as usize;
    r.check(
        "a wrong head size answers EINVAL",
        set_robust_list(sentinel, core::mem::size_of::<RobustHead>() - 1) == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL),
    );

    let main_tid = unsafe { libc::syscall(libc::SYS_gettid) as u32 };

    // === A. nobody waits: OWNER_DIED alone ==============================
    let a = std::thread::Builder::new()
        .spawn(|| {
            holder(
                0,
                unsafe { libc::syscall(libc::SYS_gettid) as u32 },
                false,
                true,
            )
        })
        .expect("spawn case A");
    if !wait_for(&ARMED, 0) {
        r.check("case A armed", false);
    }
    DIE[0].store(1, Ordering::Release);
    let _ = a.join();
    let word = unsafe { core::ptr::read_volatile(word_address(0) as *const u32) };
    r.check(
        &format!("A: no waiter stores OWNER_DIED alone ({word:#x})"),
        word == FUTEX_OWNER_DIED,
    );

    // === B. a waiter parked: 0xc0000000, and it is woken ================
    let tid_b = AtomicUsize::new(0);
    let b = std::thread::Builder::new()
        .spawn(move || {
            // The owner is this thread's own number, which the holder writes
            // once it knows it.
            let tid = unsafe { libc::syscall(libc::SYS_gettid) as u32 };
            tid_b.store(tid as usize, Ordering::Release);
            holder(1, tid, false, true);
        })
        .expect("spawn case B");
    if !wait_for(&ARMED, 1) {
        r.check("case B armed", false);
    }
    let w = std::thread::Builder::new()
        .spawn(|| waiter(1))
        .expect("spawn B waiter");
    if !wait_for(&PARKED, 1) {
        r.check("B: the waiter set WAITERS and parked", false);
    }
    // Let the waiter reach FUTEX_WAIT before the holder dies.
    // `PARKED` is set just before the `FUTEX_WAIT` syscall, so a death inside
    // that window wakes nobody and the sleeper then parks on a word nobody
    // will move again. The wait has to be asleep before the holder dies; the
    // same 50 ms window `death_matrix.c` used stands in for a kernel-side
    // guarantee this program cannot ask for.
    std::thread::sleep(std::time::Duration::from_millis(50));
    DIE[1].store(1, Ordering::Release);
    let _ = b.join();
    let _ = w.join();
    let after = unsafe { core::ptr::read_volatile(word_address(1) as *const u32) };
    let rc = WAITER_RC[1].load(Ordering::Acquire);
    r.check(
        &format!("B: a parked waiter leaves OWNER_DIED and keeps WAITERS ({after:#x})"),
        after == FUTEX_OWNER_DIED | FUTEX_WAITERS,
    );
    r.check(&format!("B: and that waiter is woken (rc {rc})"), rc == 0);

    // === C. the word names another live thread: untouched ==============
    let c = std::thread::Builder::new()
        .spawn(move || holder(2, main_tid, false, true))
        .expect("spawn case C");
    if !wait_for(&ARMED, 2) {
        r.check("case C armed", false);
    }
    let before = unsafe { core::ptr::read_volatile(word_address(2) as *const u32) };
    DIE[2].store(1, Ordering::Release);
    let _ = c.join();
    let after = unsafe { core::ptr::read_volatile(word_address(2) as *const u32) };
    r.check(
        &format!("C: a live owner's word is not marked ({before:#x} -> {after:#x})"),
        after == before && after & FUTEX_OWNER_DIED == 0,
    );

    // === D. pending, owner already cleared, a waiter queued: wake, no store =
    let d = std::thread::Builder::new()
        .spawn(|| holder(3, FUTEX_WAITERS, true, false))
        .expect("spawn case D");
    if !wait_for(&ARMED, 3) {
        r.check("case D armed", false);
    }
    // The waiter's own `WAITERS` store is what makes this the "unlock in
    // flight" row: owner 0, WAITERS set, entry only in `list_op_pending`.
    let w = std::thread::Builder::new()
        .spawn(|| waiter(3))
        .expect("spawn D waiter");
    if !wait_for(&PARKED, 3) {
        r.check("D: the waiter parked on an ownerless word", false);
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    DIE[3].store(1, Ordering::Release);
    let _ = d.join();
    let _ = w.join();
    let after = unsafe { core::ptr::read_volatile(word_address(3) as *const u32) };
    let rc = WAITER_RC[3].load(Ordering::Acquire);
    r.check(
        &format!("D: an ownerless pending entry is not stored ({after:#x})"),
        after == FUTEX_WAITERS,
    );
    r.check(
        &format!("D: and its queued waiter is woken (rc {rc})"),
        rc == 0,
    );

    // === E. two threads register a list: each one's own is followed ======
    //
    // A libc registers **one head per thread**. A kernel that keeps one head
    // per address space (the `Mm`, which threads share by `Arc`) has the
    // second registration overwrite the first - so the thread that dies first
    // walks the *survivor's* list, and two errors follow at once: the
    // survivor's live lock is marked `OWNER_DIED` (its next taker told a death
    // that never happened) while the dying thread's own lock is left naming a
    // dead tid.
    //
    // Block 4 is the dying thread's, block 5 the survivor's, and the survivor
    // must register **after** the dying one so its head is the one an
    // per-`Mm` kernel would have kept. The two words are then read after the
    // dying thread is gone.
    let e1 = std::thread::Builder::new()
        .spawn(|| {
            holder(
                4,
                unsafe { libc::syscall(libc::SYS_gettid) as u32 },
                false,
                true,
            )
        })
        .expect("spawn case E dying");
    if !wait_for(&ARMED, 4) {
        r.check("case E dying thread armed", false);
    }
    let e2 = std::thread::Builder::new()
        .spawn(|| {
            holder(
                5,
                unsafe { libc::syscall(libc::SYS_gettid) as u32 },
                false,
                true,
            )
        })
        .expect("spawn case E survivor");
    if !wait_for(&ARMED, 5) {
        r.check("case E survivor armed", false);
    }
    // The dying thread goes first; the survivor stays alive holding its lock.
    DIE[4].store(1, Ordering::Release);
    let _ = e1.join();
    let dying_word = unsafe { core::ptr::read_volatile(word_address(4) as *const u32) };
    let survivor_before = unsafe { core::ptr::read_volatile(word_address(5) as *const u32) };
    r.check(
        &format!("E: the dying thread's own word is marked ({dying_word:#x})"),
        dying_word == FUTEX_OWNER_DIED,
    );
    r.check(
        &format!("E: and the survivor's live lock is untouched ({survivor_before:#x})"),
        survivor_before & FUTEX_OWNER_DIED == 0 && survivor_before & FUTEX_TID_MASK != 0,
    );
    DIE[5].store(1, Ordering::Release);
    let _ = e2.join();

    // === F. `get_robust_list` names the *sibling*, not the caller =========
    //
    // The head is per thread, so the call that reads another thread's head is
    // the one a libc uses (`get_robust_list(thread_tid, ..)`). It used to
    // resolve only "myself": a sibling's tid was `ESRCH`, and a worker naming
    // its leader was handed the caller's own head. Measured on Linux
    // 7.3.6: the call answers `0`, `len` 24, and the head that thread
    // registered.
    static SIBLING_TID: AtomicUsize = AtomicUsize::new(0);
    let f = std::thread::Builder::new()
        .spawn(move || {
            let tid = unsafe { libc::syscall(libc::SYS_gettid) as usize };
            SIBLING_TID.store(tid, Ordering::Release);
            holder(6, 0, false, true);
        })
        .expect("spawn case F");
    if !wait_for(&ARMED, 6) {
        r.check("case F armed", false);
    }
    let tid = SIBLING_TID.load(Ordering::Acquire);
    let mut head: usize = 0;
    let mut len: usize = 0;
    let rc = unsafe {
        libc::syscall(
            libc::SYS_get_robust_list,
            tid as i32,
            &mut head as *mut usize,
            &mut len as *mut usize,
        ) as i32
    };
    r.check(&format!("F: a sibling's head is served (rc {rc})"), rc == 0);
    r.check(
        &format!("F: and it is the head that sibling registered ({head:#x})"),
        rc == 0 && head == head_address(6),
    );
    r.check("F: and the length is 24", rc == 0 && len == 24);
    // A number that names no task is `ESRCH`, not a head.
    let mut bad: usize = 0;
    let mut bad_len: usize = 0;
    let rc = unsafe {
        libc::syscall(
            libc::SYS_get_robust_list,
            i32::MAX,
            &mut bad as *mut usize,
            &mut bad_len as *mut usize,
        ) as i32
    };
    r.check(
        &format!("F: a number that names nothing is ESRCH (rc {rc})"),
        rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
    );
    DIE[6].store(1, Ordering::Release);
    let _ = f.join();

    r.finish()
}
