//! t-mmap-parallel - the two things `mmap`'s placement has to get right when
//! several threads use it at once.
//!
//! Both were measured from a rayon worker pool on the four-core run machine: a
//! worker read its neighbour's thread-local slots and died on a stack guard
//! page, and another died on `error 6` (a write to a page that was not present
//! at the fault and was mapped a moment later). They are two independent
//! defects of the same door:
//!
//! * the next free run was chosen in three steps - read a **per-task** cursor,
//!   walk the VMA table, write the cursor back - so two cores (or two threads,
//!   whose copies of the cursor never synced) placed two stacks over one range.
//!   This kernel now takes the run in one step from the **group's** cursor
//!   (`sched::take_mmap_range`), and a core that loses that race recomputes
//!   from the advanced cursor and lands below the winner;
//! * two cores faulting one anonymous page each claimed a frame, one installed
//!   it, and the loser's `try_map` answered "already there" with the fault
//!   **refused** - a `SIGSEGV` for a page that is present. A taken page is now
//!   a satisfied fault.
//!
//! Claims:
//!
//! 1. eight threads mapping at the same instant get **pairwise disjoint**
//!    ranges, and they are the anonymous process memory they asked for (each
//!    keeps its own byte);
//! 2. one anonymous page populated by eight threads at the barrier is served
//!    to every one of them (a refusal kills the program before the claim
//!    prints, so a green run here is the proof);
//! 3. single-threaded placement still works after all of that.
//!
//! The sweep's lanes run one core, where the races cannot interleave - this is
//! the rule on the machine's own four-core boot, which is where the reading
//! came from (`docs/notes/` §8.0.54).

use mpos_user_tests::Report;
use rustix::mm::{MapFlags, ProtFlags, mmap_anonymous, munmap};
use std::sync::{Arc, Barrier};
use std::thread;

/// Threads that map at the same instant, and rounds each one runs. Chosen so a
/// four-core machine always has more than one placement in flight.
const THREADS: usize = 8;
const ROUNDS: usize = 128;
/// One placement: large enough to be a real range, small enough that 1024 of
/// them fit in the lower half.
const LEN: usize = 64 * 1024;

/// An anonymous read-write mapping of `len` bytes, or `None` on refusal.
///
/// The address travels as a `usize`: a raw pointer is not `Send`, and the
/// threads that share one are sharing a *number* the kernel placed, not a
/// pointer into this thread's stack.
fn map(len: usize) -> Option<usize> {
    unsafe {
        mmap_anonymous(
            std::ptr::null_mut(),
            len,
            ProtFlags::READ | ProtFlags::WRITE,
            MapFlags::PRIVATE,
        )
    }
    .ok()
    .map(|p| p as usize)
}

fn main() {
    let mut r = Report::new();

    // --- 1. placements from eight threads are disjoint ----------------------
    let start = Arc::new(Barrier::new(THREADS));
    let ranges = Arc::new(std::sync::Mutex::new(Vec::<(usize, usize)>::new()));
    let mut workers = Vec::new();
    for thread_id in 0..THREADS {
        let start = Arc::clone(&start);
        let ranges = Arc::clone(&ranges);
        workers.push(thread::spawn(move || {
            start.wait();
            let mut mine = Vec::with_capacity(ROUNDS);
            for round in 0..ROUNDS {
                let Some(p) = map(LEN).map(|p| p as *mut u8) else {
                    return Err(format!("thread {thread_id} round {round}: mmap refused"));
                };
                // Touch both ends: the page has to be the process's own, and a
                // placement that aliases another thread's would show here as a
                // byte going missing from `mine`.
                let byte = (thread_id * ROUNDS + round) as u8 | 1;
                unsafe {
                    *p = byte;
                    *p.add(LEN - 1) = byte;
                }
                if unsafe { *p } != byte || unsafe { *p.add(LEN - 1) } != byte {
                    return Err(format!(
                        "thread {thread_id} round {round}: its own byte did not read back"
                    ));
                }
                mine.push((p as usize, p as usize + LEN));
            }
            ranges.lock().unwrap().extend(mine);
            Ok(())
        }));
    }
    let mut failed = false;
    for worker in workers {
        if let Err(why) = worker.join().expect("the mapping thread runs") {
            r.check(&why, false);
            failed = true;
        }
    }
    let mut all = ranges.lock().unwrap().clone();
    all.sort_unstable();
    let overlap = all
        .windows(2)
        .find(|pair| pair[0].1 > pair[1].0)
        .map(|pair| (pair[0], pair[1]));
    match overlap {
        Some((a, b)) => r.check(
            &format!("two threads' placements do not overlap ({a:?} and {b:?})"),
            false,
        ),
        None => r.check(
            &format!(
                "{} placements from {THREADS} threads are pairwise disjoint",
                all.len()
            ),
            !failed && all.len() == THREADS * ROUNDS,
        ),
    }

    // --- 2. one page, eight faulting threads --------------------------------
    // The page is *not* populated by the parent: every worker faults it at the
    // barrier, which is the shape the `try_map` race needs.
    let shared = map(LEN).expect("the shared mapping");
    let start = Arc::new(Barrier::new(THREADS));
    let mut workers = Vec::new();
    for _ in 0..THREADS {
        let start = Arc::clone(&start);
        workers.push(thread::spawn(move || {
            let shared = shared as *mut u8;
            start.wait();
            for round in 0..ROUNDS {
                unsafe { core::ptr::write_volatile(shared, (round & 0x7f) as u8) };
            }
        }));
    }
    for worker in workers {
        worker.join().expect("the writing thread runs");
    }
    r.check(
        "a page eight threads faulted at once is mapped and writable",
        unsafe { core::ptr::read_volatile(shared as *const u8) } <= 0x7f,
    );

    // --- 3. a quiet placement still lands ----------------------------------
    let after = map(LEN);
    r.check(
        "a placement after the race still answers a fresh range",
        after.is_some_and(|p| !all.iter().any(|(base, _)| p == *base)),
    );

    for (base, _) in all {
        let _ = unsafe { munmap(base as *mut _, LEN) };
    }
    if let Some(p) = after {
        let _ = unsafe { munmap(p as *mut _, LEN) };
    }
    let _ = unsafe { munmap(shared as *mut _, LEN) };

    r.finish();
}
