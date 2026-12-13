//! t-mmap-fixed-race - a plain `mmap` and a concurrent `MAP_FIXED` must not
//! take the same address from each other.
//!
//! `mmap(NULL, …)` chooses its run and *then* describes it in the VMA table; a
//! `MAP_FIXED` at that address can land between the two, and the table's insert
//! takes the range it finds - `MAP_FIXED`'s replacement semantics - so the
//! plain caller's "new" mapping **overwrites the fixed one**, and the caller
//! that already got `0` loses the mapping it made. The other order is legal:
//! `MAP_FIXED` is documented to replace, so a plain mapping made first may be
//! replaced afterwards.
//!
//! The harness is a range this test owns: a large anonymous mapping is placed
//! and immediately released, which both pins the address range (later plain
//! placements descend below it, so nothing else uses it) and leaves every slot
//! free. Two worker threads then walk the slots in lockstep - one hinting a
//! read-write `mmap` at the slot, one `MAP_FIXED`ing `PROT_NONE` at the same
//! slot - released together at a barrier each round.
//!
//! The reading is a kernel copy into the slot (`process_vm_readv`): it applies
//! the mapping's permissions without faulting the caller. Three outcomes, and
//! only one of them is the bug:
//!
//! * the plain call did **not** get the slot (the fixed one went first, and the
//!   hint was relocated) - there is nothing to check;
//! * the plain call got the slot and the fixed call came **after** - the
//!   documented replacement, so the slot is `PROT_NONE` and the copy is
//!   refused with `EFAULT`;
//! * the plain call got the slot and its insert **overwrote the fixed one** -
//!   the slot is readable, and the fixed caller's mapping is gone. That order
//!   cannot happen under the address space's placement lock (`docs/notes/`
//!   §8.0.56).

use mpos_user_tests::Report;
use rustix::mm::{MapFlags, ProtFlags, mmap_anonymous, munmap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

/// One slot: a real run, small enough that the arena's slots are many.
const LEN: usize = 64 * 1024;
/// Slots in the arena, and therefore rounds. Each is free when its round
/// starts, so a `MAP_FIXED` can never replace anybody else's memory.
const SLOTS: usize = 1024;

fn plain_at(at: usize, len: usize, prot: ProtFlags, flags: MapFlags) -> Option<usize> {
    unsafe { mmap_anonymous(at as *mut _, len, prot, flags) }
        .ok()
        .map(|p| p as usize)
}

/// A hinted read-write placement: the exact address when it is free, and a
/// fresh run below the arena when the fixed call got there first.
fn hinted_rw(slot: usize) -> Option<usize> {
    // `MAP_SHARED` deliberately: its arm builds an unnamed `Memfd` between the
    // address choice and the table insert, which is the window this test is
    // about - a private mapping's tail is short enough that the two syscalls
    // rarely overlap at all.
    plain_at(
        slot,
        LEN,
        ProtFlags::READ | ProtFlags::WRITE,
        MapFlags::SHARED,
    )
}

/// A `PROT_NONE` mapping that takes the slot, whatever is there.
fn fixed_none(slot: usize) -> bool {
    plain_at(
        slot,
        LEN,
        ProtFlags::empty(),
        MapFlags::PRIVATE | MapFlags::FIXED,
    )
    .is_some()
}

/// Whether a kernel copy out of `at` is refused - `EFAULT` for a `PROT_NONE`
/// page. It asks the same permission question a fault does without faulting the
/// caller (this process would otherwise die on the legitimate `PROT_NONE`
/// outcome).
fn readable(at: usize) -> bool {
    let mut byte = 0u8;
    let local = libc::iovec {
        iov_base: &mut byte as *mut u8 as *mut libc::c_void,
        iov_len: 1,
    };
    let remote = libc::iovec {
        iov_base: at as *mut libc::c_void,
        iov_len: 1,
    };
    unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) == 1 }
}

fn main() {
    let mut r = Report::new();

    // The arena: placed (so the descending cursor is pinned at its top), then
    // released. Later plain placements descend below it, so the range stays
    // this test's to hand out slot by slot.
    let arena = plain_at(0, SLOTS * LEN, ProtFlags::empty(), MapFlags::PRIVATE)
        .expect("the arena placement");
    let _ = unsafe { munmap(arena as *mut _, SLOTS * LEN) };

    let go = Arc::new(Barrier::new(3));
    let done = Arc::new(Barrier::new(3));
    let plain_got = Arc::new(AtomicUsize::new(0));
    let fixed_failed = Arc::new(AtomicBool::new(false));

    let plain = thread::spawn({
        let go = Arc::clone(&go);
        let done = Arc::clone(&done);
        let got = Arc::clone(&plain_got);
        move || {
            for round in 0..SLOTS {
                go.wait();
                let slot = arena + round * LEN;
                got.store(hinted_rw(slot).unwrap_or(0), Ordering::Release);
                done.wait();
            }
        }
    });
    let fixed = thread::spawn({
        let go = Arc::clone(&go);
        let done = Arc::clone(&done);
        let failed = Arc::clone(&fixed_failed);
        move || {
            for round in 0..SLOTS {
                go.wait();
                let slot = arena + round * LEN;
                if !fixed_none(slot) {
                    failed.store(true, Ordering::Release);
                }
                done.wait();
            }
        }
    });

    let mut stole = 0usize;
    let mut checked = 0usize;
    for round in 0..SLOTS {
        let slot = arena + round * LEN;
        go.wait();
        done.wait();
        let got = plain_got.load(Ordering::Acquire);
        if got == slot {
            checked += 1;
            // The plain call took the slot. If the fixed call happened first its
            // mapping is the one that must survive - a copy has to be refused; a
            // readable slot is the plain insert having overwritten it.
            if readable(slot) {
                stole += 1;
            }
            let _ = unsafe { munmap(slot as *mut _, LEN) };
        } else if got != 0 {
            // The hint was relocated: the fixed call won the slot.
            let _ = unsafe { munmap(got as *mut _, LEN) };
            let _ = unsafe { munmap(slot as *mut _, LEN) };
        }
    }
    plain.join().expect("the plain worker runs");
    fixed.join().expect("the fixed worker runs");

    r.check(
        "MAP_FIXED at a free slot succeeds",
        !fixed_failed.load(Ordering::Acquire),
    );
    // The reading's own control, deterministic on any core count: a plain
    // mapping **replaced** by a fixed one is not readable, which is the same
    // fact the race asks of every slot the plain call took.
    let probe = arena + (SLOTS - 1) * LEN;
    let control = hinted_rw(probe) == Some(probe) && fixed_none(probe);
    r.check(
        "a plain mapping replaced by a fixed one is not readable",
        control && !readable(probe),
    );
    let _ = unsafe { munmap(probe as *mut _, LEN) };

    // A one-core lane serializes the two calls, so the race's own reading is a
    // measurement: it was `415 of 934` plain-taken slots with the lock removed
    // on four cores, and `0` everywhere with it.
    println!("race: {checked} slots taken by the plain call, {stole} overwritten");
    r.check(
        &format!("a plain placement never overwrites a fixed one ({stole} of {checked})"),
        stole == 0,
    );

    r.finish();
}
