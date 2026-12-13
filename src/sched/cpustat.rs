//! The machine's own counters: the CPU time charged in each mode, how many
//! tasks have been made, and how often the machine has switched between them.
//!
//! `/proc/stat` is the door these answer through, and it is the one file a
//! monitor reads before anything else: `vmstat`, `top`, `sar` and every
//! exporter take the `cpu` line's ten fields as *counters*, `btime` as the boot
//! instant, `processes` as the task-creation count and `ctxt` as the switch
//! count. Before this module the file printed the machine's **uptime in
//! seconds** as the `cpu` line's user field and had no `btime`, `processes`,
//! `procs_running` or `procs_blocked` line at all, so a reader did arithmetic on
//! a number that was not a counter.
//!
//! Measured on a current host (the s.c probe, `§6.100`) so the shape
//! here is Linux's and not a convenient one:
//!
//! * `processes` counts **threads as well as processes** - three `fork`s and
//!   three `pthread_create`s moved it `+3` and `+3`, because Linux increments
//!   `total_forks` in `copy_process`, which every `clone` goes through;
//! * `ctxt` counts context switches (`+12` for that same run's six tasks and
//!   their waits);
//! * `btime` is the boot instant in epoch seconds, `now - uptime` rounded to the
//!   second (`btime=1793942878` against `now=1793998793`, `uptime=55915.27`);
//! * `procs_running` is the runnable-thread count and `procs_blocked` the tasks
//!   in an *uninterruptible* wait, which is the same pair the load average
//!   already samples (`sched::loadavg`).
//!
//! # What this kernel does not count
//!
//! The `cpu` line has ten fields and this machine keeps five of them: user,
//! nice, system, idle and iowait. `nice` is split the way Linux splits it
//! (`account_user_time`): a user-mode tick of a task whose nice is above zero
//! belongs to `nice`, everything else to `user` - a task's nice is already the
//! scheduler's own field, so the split is one comparison the tick was not
//! making. `iowait` is Linux's `account_idle_time` rule: an idle tick on a core
//! that owns an **uninterruptible** waiter (a block transfer's park) is iowait
//! time, not idle time - the waiter's `home_core` is the core the tick asks
//! about. The other five - irq, softirq, steal, guest, guest_nice - are printed
//! as zero because **this kernel has no separate accounting for them**, not
//! because they are empty: interrupt time is charged to whatever the interrupt
//! interrupted, exactly as the tick's own mode says, and a uniprocessor with no
//! steal or guest notion has nothing to report in the others. Linux's own
//! `irq`/`softirq` columns are time taken *out* of system and charged on their
//! own; adding that split would mean timing every handler, which is still a
//! measurement this kernel does not make, and printing a plausible zero there
//! would be the "shape that looks finished while doing less" that `AGENTS.md`
//! §3 refuses. The gap is named in `docs/ROADMAP.md` with its measurement. What
//! *is* timed now is the other masked stretch - the syscall gate's own span,
//! which `sched::latency` records at the gate itself; a handler's stretch needs
//! no instrument, being architecturally bounded by its own body's length.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The widest machine this table has room for. A per-core split that silently
/// dropped a core's ticks would be worse than the zeros it replaces.
const CORES_MAX: usize = 16;

/// Ticks charged in user mode, one column per core.
///
/// Per core, not one machine-wide number: `/proc/stat` prints a `cpuN` line for
/// every core the machine brought up, and a monitor reads those as the per-core
/// picture. Printing zeros there because only the sum was kept was an honest
/// gap, but it is not Linux's answer, and `nproc`-driven pacing in a userspace
/// scheduler needs the real split.
static USER_TICKS: [AtomicU64; CORES_MAX] = [const { AtomicU64::new(0) }; CORES_MAX];
/// Ticks a task with a nice above zero spent in user mode - Linux's `nice`
/// column, split out of `USER_TICKS` by the running task's own nice.
static NICE_TICKS: [AtomicU64; CORES_MAX] = [const { AtomicU64::new(0) }; CORES_MAX];
/// Ticks charged in kernel mode, the machine's own work included.
static SYSTEM_TICKS: [AtomicU64; CORES_MAX] = [const { AtomicU64::new(0) }; CORES_MAX];
/// Ticks where no task was running: the idle loop's own time.
static IDLE_TICKS: [AtomicU64; CORES_MAX] = [const { AtomicU64::new(0) }; CORES_MAX];
/// Idle ticks on a core that owned an uninterruptible waiter - Linux's
/// `iowait`, split out of `IDLE_TICKS` by the waiter's `home_core`.
static IOWAIT_TICKS: [AtomicU64; CORES_MAX] = [const { AtomicU64::new(0) }; CORES_MAX];
/// Cores whose last idle interval ended with an **uninterruptible** waiter
/// being made ready - by the clock expiring its park deadline, or by a waker.
///
/// The tick that finds such a core idle charges `iowait` even though the
/// sleeper is already out of the heap: the interval it spent parked is the
/// reading. Without this, a park whose poll deadline is one tick (the block
/// driver's, so a lost wire is recovered once per period) ends on every tick,
/// and the tick that expires it sees the task ready - so a slow emulated disk
/// charged every park tick to plain `idle` and `/proc/stat`'s `iowait` barely
/// moved. The flag is taken once, by the next tick on that core.
static IOWAIT_WOKE: [AtomicBool; CORES_MAX] = [const { AtomicBool::new(false) }; CORES_MAX];

/// Record that `core`'s idle interval was spent on an uninterruptible waiter
/// that has just been made ready.
pub fn note_uninterruptible_wake(core: usize) {
    IOWAIT_WOKE[core % CORES_MAX].store(true, Ordering::Relaxed);
}

/// Take (and clear) `core`'s flag; the tick is the one reader.
pub fn take_uninterruptible_wake(core: usize) -> bool {
    IOWAIT_WOKE[core % CORES_MAX].swap(false, Ordering::Relaxed)
}

/// Tasks created since boot - Linux's `processes`, which counts threads too.
static TASKS_MADE: AtomicU64 = AtomicU64::new(0);
/// Context switches since boot.
static SWITCHES: AtomicU64 = AtomicU64::new(0);

/// One tick, charged to `in_user` if a task was running and to idle if not.
/// A user-mode tick of a task with a positive nice is `nice`, not `user`; an
/// idle tick on a core that owns an uninterruptible waiter is `iowait`.
///
/// Called from the tick interrupt, so: no allocation, no walking, three adds at
/// most - the discipline `sched::loadavg`'s sampling already keeps.
pub fn charge(in_user: bool, running: bool, niced: bool, iowait: bool) {
    charge_on(this_core(), in_user, running, niced, iowait);
}

/// Which column a tick belongs to, on the core that took the tick.
fn this_core() -> usize {
    #[cfg(target_os = "none")]
    {
        crate::hal::processor_id() as usize % CORES_MAX
    }
    #[cfg(not(target_os = "none"))]
    {
        0
    }
}

/// Charge one tick to `core`'s column. Split out so a host test can state the
/// per-core rule on the one core the host has.
fn charge_on(core: usize, in_user: bool, running: bool, niced: bool, iowait: bool) {
    let slot = core % CORES_MAX;
    let column = if !running {
        if iowait { &IOWAIT_TICKS } else { &IDLE_TICKS }
    } else if in_user {
        if niced { &NICE_TICKS } else { &USER_TICKS }
    } else {
        &SYSTEM_TICKS
    };
    column[slot].fetch_add(1, Ordering::Relaxed);
}

/// A task slot was taken: one more task exists (Linux counts threads here, and
/// so does this - `alloc_slot` is the one door a task enters through).
pub fn count_task() {
    TASKS_MADE.fetch_add(1, Ordering::Relaxed);
}

/// The machine switched from one context to another.
pub fn count_switch() {
    SWITCHES.fetch_add(1, Ordering::Relaxed);
}

/// The counters, as one reading - so a file that prints several lines takes
/// them from one moment rather than from four separate loads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Counters {
    /// Ticks charged in user mode by a task with nice 0 or below.
    pub user: u64,
    /// Ticks charged in user mode by a task with a nice above zero.
    pub nice: u64,
    /// Ticks charged in kernel mode.
    pub system: u64,
    /// Ticks where nothing was running.
    pub idle: u64,
    /// Idle ticks on a core that owned an uninterruptible waiter.
    pub iowait: u64,
    /// Tasks created since boot.
    pub tasks: u64,
    /// Context switches since boot.
    pub switches: u64,
}

/// Read every counter.
pub fn counters() -> Counters {
    let mut total = Counters {
        user: 0,
        nice: 0,
        system: 0,
        idle: 0,
        iowait: 0,
        tasks: TASKS_MADE.load(Ordering::Relaxed),
        switches: SWITCHES.load(Ordering::Relaxed),
    };
    for slot in 0..CORES_MAX {
        total.user += USER_TICKS[slot].load(Ordering::Relaxed);
        total.nice += NICE_TICKS[slot].load(Ordering::Relaxed);
        total.system += SYSTEM_TICKS[slot].load(Ordering::Relaxed);
        total.idle += IDLE_TICKS[slot].load(Ordering::Relaxed);
        total.iowait += IOWAIT_TICKS[slot].load(Ordering::Relaxed);
    }
    total
}

/// One core's five columns, in `/proc/stat`'s order: user, nice, system, idle,
/// iowait.
pub fn core_ticks(core: usize) -> (u64, u64, u64, u64, u64) {
    let slot = core % CORES_MAX;
    (
        USER_TICKS[slot].load(Ordering::Relaxed),
        NICE_TICKS[slot].load(Ordering::Relaxed),
        SYSTEM_TICKS[slot].load(Ordering::Relaxed),
        IDLE_TICKS[slot].load(Ordering::Relaxed),
        IOWAIT_TICKS[slot].load(Ordering::Relaxed),
    )
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    for slot in 0..CORES_MAX {
        USER_TICKS[slot].store(0, Ordering::Relaxed);
        NICE_TICKS[slot].store(0, Ordering::Relaxed);
        SYSTEM_TICKS[slot].store(0, Ordering::Relaxed);
        IDLE_TICKS[slot].store(0, Ordering::Relaxed);
        IOWAIT_TICKS[slot].store(0, Ordering::Relaxed);
    }
    TASKS_MADE.store(0, Ordering::Relaxed);
    SWITCHES.store(0, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one property the file depends on: a tick lands in exactly one of the
    /// five CPU columns, so the sum of the columns is the ticks the machine has
    /// had, and a tick with no task running is idle rather than charged to
    /// whoever happened to hold the CPU last.
    /// The split is per core, and the aggregate is the sum - a core's ticks are
    /// never folded into the machine's line and lost, and never counted twice.
    #[test]
    fn a_tick_is_charged_to_the_core_that_took_it_and_the_total_is_the_sum() {
        let _lock = crate::sched::test_lock::take();
        reset_for_test();
        charge_on(3, false, true, false, false);
        charge_on(3, true, true, false, false);
        charge_on(1, false, false, false, false);
        assert_eq!(core_ticks(3), (1, 0, 1, 0, 0));
        assert_eq!(core_ticks(1), (0, 0, 0, 1, 0));
        assert_eq!(counters().user, 1);
        assert_eq!(counters().system, 1);
        assert_eq!(counters().idle, 1);
    }

    #[test]
    fn a_tick_lands_in_one_mode_and_idle_means_nobody_was_running() {
        let _lock = crate::sched::test_lock::take();
        reset_for_test();
        charge(false, true, false, false); // system, a task running in kernel mode
        charge(true, true, false, false); // user
        charge(true, false, false, false); // idle: the user flag cannot make nobody a caller
        let got = counters();
        assert_eq!((got.user, got.system, got.idle), (1, 1, 1));
        assert_eq!(got.user + got.nice + got.system + got.idle + got.iowait, 3);
    }

    /// Linux's `nice` column is user time of tasks whose nice is above zero
    /// (`account_user_time`), split from `user` by one field the scheduler
    /// already keeps - not a second clock.
    #[test]
    fn a_niced_task_is_charged_to_nice_not_user() {
        let _lock = crate::sched::test_lock::take();
        reset_for_test();
        charge(true, true, true, false); // a niced task in user mode
        charge(true, true, false, false); // a plain user tick
        let got = counters();
        assert_eq!((got.user, got.nice), (1, 1));
        assert_eq!(core_ticks(0), (1, 1, 0, 0, 0));
        assert_eq!(got.user + got.nice + got.system + got.idle + got.iowait, 2);
    }

    /// Linux's `iowait` is an idle tick whose core owns an uninterruptible
    /// waiter (`account_idle_time` with `nr_iowait` set); the runtime answers
    /// the ownership question, the column is the same one idle uses otherwise.
    #[test]
    fn an_idle_tick_with_an_owned_io_wait_is_iowait_not_idle() {
        let _lock = crate::sched::test_lock::take();
        reset_for_test();
        charge_on(2, true, false, false, true); // idle + this core owns a waiter
        charge_on(2, true, false, false, false); // plain idle
        charge_on(2, true, true, false, true); // a running task is never iowait
        assert_eq!(core_ticks(2), (1, 0, 0, 1, 1));
        assert_eq!(counters().idle, 1);
        assert_eq!(counters().iowait, 1);
    }

    /// The uninterruptible-wake flag is taken once: the tick that charges it
    /// clears it, so a later idle tick cannot claim the same park.
    #[test]
    fn an_uninterruptible_wake_is_charged_to_one_tick() {
        assert!(!take_uninterruptible_wake(15));
        note_uninterruptible_wake(15);
        assert!(take_uninterruptible_wake(15));
        assert!(!take_uninterruptible_wake(15));
        assert!(!take_uninterruptible_wake(14));
    }

    /// Creation and switching are counted where they happen, and nothing else
    /// reads as either.
    #[test]
    fn tasks_and_switches_are_counted_apart_from_the_cpu_columns() {
        let _lock = crate::sched::test_lock::take();
        reset_for_test();
        count_task();
        count_task();
        count_switch();
        let got = counters();
        assert_eq!((got.tasks, got.switches), (2, 1));
        assert_eq!(got.user + got.nice + got.system + got.idle + got.iowait, 0);
    }
}
