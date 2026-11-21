//! A bounded per-boot trail of syscall **returns**, printed when a task dies of
//! a fault signal.
//!
//! # Why this exists
//!
//! A guest-side failure that does not happen on real Linux can only be diffed
//! against Linux by comparing the two programs' *syscall sequences*, and the
//! kernel already prints the death (`hal::kernel::signal_death`) but not the
//! calls that led to it. A `strace` of the same binary on the host is the other
//! half of that comparison; this ring is the guest's half. The case that forced
//! it: alacritty's shutdown recursion reproduces on the guest under both
//! `SIGINT` and `SIGTERM` with the same binary that exits cleanly on real
//! Linux, so the difference is in the sequence the kernel answered, not in the
//! program.
//!
//! # Why a ring, and why filtered by tid
//!
//! There is no allocation on the death path (the machine may be out of frames,
//! `docs/notes/` §8.0), so the store is a fixed array written in place. The
//! oldest entry is overwritten once it fills; the last [`TRAIL`] returns are the
//! interesting ones, and a program's shutdown does not need more.
//!
//! The ring is **global** and every task records into it, but the print filters
//! by tid. That is the whole point of this shape: a previous instrument of this
//! kind printed the ring unfiltered, and four threads' returns interleaved in
//! one listing while every conclusion drawn from it attributed another thread's
//! calls to the dying one. A real machine has many tasks; a trail whose subject
//! is ambiguous is worse than no trail, because it reads as evidence.
//!
//! # Why it is silent on a healthy boot
//!
//! Only [`trail_print`] formats, and it is called from exactly one place: the
//! fatal-signal door, and there only for the four fault signals (`SIGSEGV`,
//! `SIGBUS`, `SIGILL`, `SIGFPE`). `SIGKILL`/`SIGTERM` - which the test sweep
//! sends to children constantly - print nothing, and [`PRINT_LIMIT`] bounds the
//! whole boot to two listings. A healthy boot never reaches it at all, and a
//! sweep whose fixtures deliberately crash gets at most two listings for the
//! whole machine rather than one per death: the log stays readable either way,
//! and a crash names its own last calls without a `--debug` build.
//!
//! Recording is one critical section and a pair of stores, with no formatting
//! and no allocation, so the syscall return path pays a bounded cost on every
//! call rather than only where the instrument is interesting.

use core::sync::atomic::{AtomicUsize, Ordering};

use super::task::current;

/// How many syscall returns the ring holds.
///
/// Sixty-four is sized from the question the instrument answers: the last few
/// calls before a shutdown/abort fit comfortably, and the fixed array's cost
/// stays small on the death path. It is a bound, not a budget - when a task has
/// made more calls the oldest are overwritten, which is the right half to lose.
const TRAIL: usize = 64;

/// How many trail listings this boot may print.
///
/// The serial log is a shared, human-read surface: unbounded printing from the
/// death path would bury a boot's own narrative exactly when it is needed most.
/// Two covers a crash that kills a leader and then a sibling, which is the
/// shape a thread-group death takes, without turning a sweep's deliberate
/// fault fixtures into a wall of syscall listings.
const PRINT_LIMIT: usize = 2;

/// One recorded return: who called, which call, and what it answered.
///
/// `ret` is the dispatcher's own answer - a non-negative success or the negated
/// Linux errno - so a line reads the same way `strace` prints it. `Default` (and
/// the explicit [`TrailEntry::ZERO`] the static initialiser needs) keeps the
/// array repeat-able without an `Option` per slot: an unwritten slot is a
/// `tid`-mismatched entry, which the print's filter drops, rather than a
/// separate presence bit that would have to be kept in step with the index.
#[derive(Clone, Copy, Default)]
struct TrailEntry {
    tid: usize,
    nr: u64,
    ret: isize,
}

impl TrailEntry {
    /// The seed for every slot: an all-zero record. Its `tid` is 0, which is
    /// [`super::BOOT_SLOT`]'s own slot - the boot task, which never dies of a
    /// user fault signal, so the print's tid filter can never mistake a seed
    /// for a record. A `const` rather than `Default::default()` because an
    /// array repeat in a `static` initialiser must be const.
    const ZERO: Self = Self {
        tid: 0,
        nr: 0,
        ret: 0,
    };
}

/// The ring, and the slot the next record overwrites - the oldest entry once
/// the ring has filled.
///
/// `critical_section::Mutex<RefCell<_>>` is the house shape for shared state
/// (AGENTS.md "Concurrency"): the syscall-return path is reached from a task
/// that another task's tick can preempt between the borrow and the stores, so
/// the pair is taken with interrupts off. Never a `spin::Mutex`: a task that
/// preempts the holder while it holds this would spin with the machine stopped
/// on it.
static TRAIL_RING: critical_section::Mutex<core::cell::RefCell<([TrailEntry; TRAIL], usize)>> =
    critical_section::Mutex::new(core::cell::RefCell::new(([TrailEntry::ZERO; TRAIL], 0)));

/// How many listings have been printed this boot. See [`PRINT_LIMIT`].
static PRINTED: AtomicUsize = AtomicUsize::new(0);

/// Record one syscall return for `tid`, overwriting the oldest entry.
///
/// One critical section, two stores and an index update - the return path of
/// every syscall pays this, so it must stay cheaper than the handler it
/// observes. The caller (`dispatch`'s tail) passes the slot id it already has,
/// which is why this takes a tid rather than asking the scheduler itself.
pub fn trail_record(tid: usize, nr: u64, ret: isize) {
    critical_section::with(|cs| {
        let ring = TRAIL_RING.borrow(cs);
        let mut ring = ring.borrow_mut();
        let (entries, next) = &mut *ring;
        entries[*next] = TrailEntry { tid, nr, ret };
        *next = (*next + 1) % TRAIL;
    });
}

/// Print the recorded returns of the **calling task**, oldest first.
///
/// The ring is global, so the listing is the caller's entries alone: the header
/// names the subject and its count, and every entry line repeats the tid, so a
/// reader can paste a line without having to trust the header. Printing another
/// task's calls as this one's is the failure this filter exists to prevent.
///
/// The snapshot is copied out of the critical section before anything is
/// formatted: the console backend may busy-wait on a device, and a listing is
/// tens of lines, so holding the interrupt mask across it would keep the
/// machine's own timer parked for the duration. A `[TrailEntry; TRAIL]` on the
/// stack is the whole cost - no allocation, which the death path cannot do
/// (`docs/notes/` §8.0).
///
/// Bounded by [`PRINT_LIMIT`] per boot. The bound is consumed before the
/// snapshot, so a second death still prints even if the first trail was empty:
/// "this task died with nothing recorded" is itself the reading (a fault before
/// any syscall), and hiding it would make the instrument look absent.
pub fn trail_print() {
    if PRINTED.fetch_add(1, Ordering::Relaxed) >= PRINT_LIMIT {
        return;
    }
    let tid = current().0;
    let (kept, count) = critical_section::with(|cs| {
        let ring = TRAIL_RING.borrow(cs);
        let ring = ring.borrow();
        let (entries, next) = &*ring;
        let mut kept: [TrailEntry; TRAIL] = [TrailEntry::ZERO; TRAIL];
        let mut count = 0;
        // Oldest first: the next write lands on the oldest entry, so ring order
        // from `next` is chronological whether or not the ring has wrapped.
        for step in 0..TRAIL {
            let entry = entries[(next + step) % TRAIL];
            if entry.tid == tid {
                kept[count] = entry;
                count += 1;
            }
        }
        (kept, count)
    });
    crate::hal::kernel::print_line(format_args!(
        "mpos: trail for tid={} (last {} syscalls)\n",
        tid, count
    ));
    // Print the caller's own entries only; the unfiltered ring mixed four
    // threads' calls once and poisoned every reading taken from it.
    for entry in kept.iter().take(count) {
        crate::hal::kernel::print_line(format_args!(
            "mpos: trail tid={} nr={} ret={}\n",
            entry.tid, entry.nr, entry.ret
        ));
    }
}
