//! The task table, the stacks tasks run on, and the scheduler task that runs
//! between them.
//!
//! # Two invariants, both about aliasing
//!
//! Tasks switch *inside* the interrupts-off window that guards the table, so a
//! `&mut Table` that outlived a switch would be aliased by the next task's own
//! `&mut Table`. Two `&mut` to one value is undefined behaviour even if only one
//! of them is running at a time, so no borrow here is ever alive across
//! [`context::switch`]. Every access is either inside a [`with_table`] closure,
//! which cannot switch, or the single statement at one of the two switch sites,
//! where the borrow is a temporary that dies at the semicolon.
//!
//! A [`Context`] must never move either, because a suspended task's saved stack
//! pointer lives inside it and the switch is handed a pointer to it. That is why
//! the table is a fixed-size array: growing a `Vec` would relocate every
//! suspended task's context.
//!
//! # Why everything goes through the scheduler task
//!
//! A task that gives up the CPU switches to the scheduler, which then picks the
//! next task, rather than switching to it directly. The extra hop is what makes
//! reaping possible: a task cannot free the stack it is standing on, so the one
//! that exits hands over and the scheduler buries it from a stack of its own.

mod child_exit;
mod child_mm;
mod child_signal;
/// The fork/COW counters the selftest heartbeat prints (`docs/notes/` §17).
#[cfg(feature = "selftest")]
mod cowstat;
mod load;
mod pid;
mod procfs;
mod task;
mod trace;
mod trail;

/// The whole retired record, for the `wait4`/`waitid` doors that read both a
/// code and its core-dump classification. `pub(crate)` because it names the
/// crate-private [`Retired`]; the rest of the crate reaches it through
/// `crate::sched`.
pub(crate) use child_exit::take_retired_current;
pub use child_exit::{
    CloneRequest, block_until_child_event, child_event, child_event_pending, clone, current_tgid,
    current_tid_address, die_of_fatal_signal, discard_exit_code, exec_replace, exit, exit_code,
    exit_group, fork, has_matching_children, out_of_memory, poll_any_child_event, poll_child_event,
    prefault_clear_tid, read_user, read_user_forced_of, read_user_of, retired_slot_for_number,
    retired_status, set_clear_tid, space_root_of, take_child_event, take_exit_code, tls_of, vfork,
    wait_any_child_event, wait_child_event, write_user, write_user_forced_of, write_user_of,
};
pub use child_mm::*;
pub use child_signal::*;
#[cfg(feature = "selftest")]
pub(crate) use load::spawn_masked;
pub(crate) use load::spawn_on_core;
pub use load::{init, resolve_script, spawn, spawn_init, spawn_user, try_spawn_user};
pub(crate) use load::{init_core_scheduler, run_scheduler_here, spawn_ap_runnable};
#[cfg(feature = "selftest")]
pub use load::{lazy_layout_rules, refused_load_returns_frames};
pub use pid::*;
pub use procfs::*;
pub use task::*;
#[cfg(target_os = "none")]
pub(crate) use task::{affinity_of, set_affinity};
/// Where the TSS points for `id`, and the top of its stack - the two numbers a
/// pin compares to prove a scheduler task keeps its trampoline clear.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) use task::{irq_top_for, stack_top_of};
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) use trace::pin_park_requeues_when_stop_cleared;
pub use trace::*;
pub use trail::*;

use crate::sched::policy::TaskId;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};

/// Task stacks are `2^STACK_ORDER` pages. The kernel stack has to hold the trap
/// frames that stack up above a task the clock preempted *and* whatever the
/// deepest syscall path needs - and `execve` is by far the deepest: it reads a
/// whole program image, hands it to a parser, and builds a new address space
/// underneath all of that.
///
/// The figure depends on the build, because those paths' frame sizes do. A
/// release image keeps 32 KiB (`STACK_ORDER` 3), not Linux's own 16. It kept
/// 16 until a child began inheriting its parent's signal table: `fork`'s
/// `spawn_copy` builds the whole `Task` - the 2 KiB `Actions` among its
/// fields - in a frame measured at ~13.8 KiB in the aarch64 release build,
/// and even a 16-byte addition to that frame overflowed a 16 KiB stack at the
/// first user fork (the alt-stack-only arm answered a bad frame free on one
/// boot and a branch to address zero on the next). 32 KiB leaves the fork
/// path's callees room, and the 64 ring-3 programs in the image are booted
/// and measured against it. A debug image keeps 64 KiB: unoptimised frames
/// are several times larger, and 16 KiB was measured to be too few for
/// `execve` there. The symptom of getting it wrong is the worst kind - the
/// overflow eats the fault handler's own frame, so the machine triple-faults
/// with nothing said - which is why the figures are the ones that have been
/// booted rather than the ones that look smallest.
#[cfg(debug_assertions)]
pub const STACK_ORDER: usize = 4;
#[cfg(not(debug_assertions))]
pub const STACK_ORDER: usize = 3;
pub(crate) const STACK_SIZE: usize = crate::mm::PAGE_SIZE << STACK_ORDER;

/// Written at the bottom of every stack, which is where a runaway task arrives
/// last, and checked when the task is reaped. It catches overflow after the fact
/// rather than preventing it; preventing it needs a guard page, and the direct
/// map is not something to punch holes in for one task's benefit.
pub(crate) const STACK_CANARY: u64 = 0x6d70_6f73_5f73_746b;

/// Whether any task may have an `ITIMER_REAL` armed.
///
/// The hot-path half of [`Table::check_itimers`]: the scan of all 64 slots runs
/// on every scheduler turn and every clock tick, and all but a handful of
/// programs in the image never arm a timer at all. Set here by the one thing
/// that arms one ([`itimer_swap`]) and cleared by the scan itself when it finds
/// none - so it can be wrong only in the direction of "run the scan", never in
/// the direction of "skip a timer that is due".
///
/// Only `ITIMER_REAL` is tracked, because `check_itimers` scans that one slot
/// The wall-clock deadline the scheduler has to honour. The virtual and
/// profiling timers are installed and read back but never expire (§6.125's
/// named gap); CPU time *is* charged now (§6.95/§6.99/§6.123), the scan simply
/// does not consult it. The flag is about whether the REAL scan has work, not
/// about which of the three clocks the kernel can measure.
pub(crate) static ITIMER_ARMED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// The same flag for the `timer_create` family, and for the same reason: the
/// scan in [`Table::check_posix_timers`] is skipped entirely while no task has
/// a POSIX timer armed, which is the state of a machine running anything but
/// the program that asked for one. Set by the arm call, cleared by the scan
/// when it finds none - wrong only in the safe direction, "run the scan".
pub(crate) static POSIX_TIMERS_ARMED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// How many tasks are parked on `CLOCK_PROCESS_CPUTIME_ID`: exactly those with
/// a `Task::cpu_sleep_target`. The crossing is looked for once per scheduler
/// turn ([`Table::check_cpu_sleeps`]); an empty machine should not pay that
/// walk, so the scan is gated on this counter. Raised when a target is set,
/// lowered when it is cleared - by the wait returning, or by `Table::reap`
/// when a fatal signal ended the wait and the slot is being freed.
pub(crate) static CPU_SLEEPERS: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// How many tasks are parked on a **wall-clock absolute** sleep
/// (`clock_nanosleep(CLOCK_REALTIME/TAI, TIMER_ABSTIME)`): exactly those with
/// a `Task::wall_sleep`. A clock set walks them to recompute their deadlines
/// ([`wake_wall_sleepers`]), and the walk is gated on this counter so an
/// ordinary set does not scan the table. Raised at arm, lowered when the
/// wait returns or when `Table::reap` frees a task a fatal signal ended
/// inside the wait.
pub(crate) static WALL_SLEEPERS: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// Slot 0 belongs to whatever was running when [`init`] was called. It adopts
/// that stack instead of getting one, so there is nothing of ours to free.
pub(crate) const BOOT_SLOT: usize = 0;

/// The next slot after the boot task's. Slots below it stay empty rather than
/// first come, first served, so a pid never depends on how many tasks the
/// boot code happened to start: slot 1 is reserved for init, and the tests
/// that ran before it still get pids they can assert on.
///
/// The top slot belongs to the scheduler, which is never queued and never
/// exits; tasks reach it by switching to it. Why the top rather than 1: the
/// first process the kernel starts is init, and a pid is a slot number, so
/// init has to land on 1 - which is free exactly because the scheduler sits
/// out of the way at the far end. See [`Table::alloc_slot`].
pub(crate) const FIRST_ALLOC_SLOT: usize = 2;
pub(crate) const SCHED_ID: TaskId = TaskId(MAX_TASKS - 1);

/// The scheduler task the core at `core` runs: the top slot for the boot
/// processor, the next one down for each further core.
///
/// One scheduler *task* per core, all running the same
/// [`scheduler_loop`](task::scheduler_loop) on a stack of their own, is what
/// lets a second core hand its task over and pick the next one without
/// treading on the boot processor's saved context. The slots come off the top
/// of the table, so they can never be allocated to a program.
pub(crate) const fn sched_slot(core: usize) -> TaskId {
    TaskId(MAX_TASKS - 1 - core)
}

/// Whether `id` is any core's scheduler task rather than a task that runs.
pub(crate) fn is_scheduler(id: TaskId) -> bool {
    (0..crate::percpu::MAX_CPUS).any(|core| sched_slot(core) == id)
}

/// The first user process the kernel starts: init, and the parent every
/// orphan ends up with.
pub const INIT_PID: TaskId = TaskId(1);

/// Permanent tasks: the boot task and the scheduler. Anything above this count
/// is a task the tests started and have not finished reaping.
/// The two tasks that are alive from the beginning: the boot task and the
/// scheduler. Only [`permanent_tasks`] reads it, and that is a test-build door -
/// so this is a test-build constant, and nothing in a shipping kernel counts
/// permanent tasks at all (`docs/NOTES.md` §15.22).
#[cfg(feature = "selftest")]
pub(crate) const PERMANENT_TASKS: usize = 2;

/// Tasks started as permanent since boot - see [`spawn_permanent`]. Kept apart
/// from the constant because it changes at runtime, and [`permanent_tasks`] is
/// the sum of the two.
pub(crate) static PERMANENT_EXTRA: AtomicUsize = AtomicUsize::new(0);

/// Set once [`init`] has built the table. Before that the clock still ticks but
/// [`preempt`] has nothing to switch to and must leave the running code alone,
/// which is what lets every milestone before this one keep working unchanged.
pub(crate) static STARTED: AtomicBool = AtomicBool::new(false);

static TABLE: mpos_irq::Masked<Shared> = mpos_irq::Masked::new(Shared::new(Table::new()));

/// Run `f` on the machine's one task table, inside the caller's interrupt mask.
///
/// The table is private because its value is reached through `get()`, an
/// `UnsafeCell` deref that no `RefCell` checks: the cross-core half is
/// `TABLE_OWNER` in `task.rs`, and a site that derefs without taking it aliases
/// a `&mut` with no panic to catch it. The raw deref lives in this door alone, so "who can touch the table" is one audit point.
///
/// The caller still takes and releases `TABLE_OWNER` itself: `scheduler_loop`
/// must let the lock go **before** `switch_context`, and a door that took it
/// here would hold it across the switch.
pub(crate) fn table_mut<'cs, R>(cs: mpos_irq::Cs<'cs>, f: impl FnOnce(&'cs mut Table) -> R) -> R {
    // SAFETY: the caller holds the machine-wide table lock (`table_lock_take`),
    // and the `&mut` cannot outlive this closure, hence cannot outlive a switch.
    f(unsafe { &mut *TABLE.borrow(cs).get() })
}

/// Where a user stack ends. Programs are linked around 0x400000, so 1 GiB
/// leaves the whole image below it and everything in between for a heap once
/// user memory grows one (M11+). The stack itself grows down from here.
pub(crate) const USER_STACK_TOP: usize = 0x4000_0000;
/// How much of the stack exists before the program runs. This is where a stack
/// *starts*, not how big one is: everything below it is mapped on first touch,
/// up to [`USER_STACK_MAX`].
pub(crate) const USER_STACK_PAGES: usize = 16;
/// How far down the main stack may grow. Linux's default `RLIMIT_STACK`, and
/// the whole reason a program may call deeper than any fixed reservation: the
/// region extends as it is used.
pub(crate) const USER_STACK_MAX: usize = 8 * 1024 * 1024;

/// How far below [`USER_STACK_TOP`] a program's stack may start, in pages.
///
/// This is the one randomisation range that is *not* Linux's number: Linux
/// bounds the stack's movement by a fraction of the machine's memory and of
/// `RLIMIT_STACK`, so the range is a property of the box rather than of the
/// ABI. Measured over 64 runs here it came out at about 16 GiB, which this
/// kernel's layout cannot imitate - the stack top is 1 GiB and the program sits
/// below it. Eight MiB is the largest movement that keeps the whole stack clear
/// of the image no matter how far `RLIMIT_STACK` lets it grow.
pub(crate) const ASLR_STACK_PAGES: usize = 1 << 11;

/// How far below its landmark a randomised load address or `mmap` region may
/// sit, in pages: a tebibyte's worth.
///
/// The number comes from measuring Linux rather than from rounding: over 64
/// runs of the same position-independent binary, its code base, its `mmap`
/// region and its heap anchor each moved across a range of this order, and the
/// same program linked `-no-pie` moved its stack and `mmap` region but kept its
/// code address at `0x401156` every time. Matching that last half is the point:
/// randomising a fixed-address image's placement would break it, because the
/// addresses in its own instructions are the ones it was linked to run at.
pub(crate) const ASLR_REGION_PAGES: usize = 1 << 28;

/// The cores this machine brought up, as a mask of per-core ids.
///
/// It lives here rather than in `smp` so the scheduler can answer the affinity
/// doors without depending on the module that starts the cores; `smp::install`
/// publishes the computed mask through [`set_online_mask`].
static ONLINE_MASK: AtomicU64 = AtomicU64::new(1);

/// What this machine looks like, as one line, for a console asked while it is
/// alive or dead in the middle of a boot.
///
/// Built here because this is the scheduler's own public surface and the fact it
/// prints is the scheduler's: which task each core is running and what each core
/// last *entered*. The processors' half - which started core is still in its own
/// loop, how much work it has taken, how far its bring-up got - would make this
/// module name `smp`, which the module graph does not allow in both directions
/// (`xtask/src/depgraph.rs`), so it is the console's own line instead: both
/// doors that answer `^A s`/`state` print `smp`'s report first and this one
/// second.
///
/// Nothing in it takes a lock a caller might already hold: the per-task reads go
/// through `with_table`, which is recursive per core, and everything else is an
/// atomic.
#[cfg(target_os = "none")]
pub fn machine_state() -> alloc::string::String {
    let me = super::current();
    let ids = crate::percpu::slot_ids();
    let mut line = alloc::string::String::new();
    for (core, &id) in ids.iter().enumerate() {
        // A slot nothing has attached reads zero: no processor of this machine
        // is id 0 unless it said so, and a machine whose boot processor *is*
        // id 0 has attached it.
        if id == 0 && core != 0 {
            continue;
        }
        let cur = with_table(|t| t.currents[core]);
        let dispatched = crate::percpu::of(id).dispatched();
        let marked = if cur == me { "*" } else { "" };
        line.push_str(&alloc::format!(
            " core {core} (id {id:x}): current slot {}{marked} dispatched={dispatched};",
            cur.0
        ));
    }
    let tasks = with_table(|t| t.tasks.iter().filter(|slot| slot.is_some()).count());
    line.push_str(&alloc::format!(" {tasks} task slot(s) in use;"));
    let mut gates = alloc::string::String::new();
    for core in 0..crate::percpu::MAX_CPUS {
        let Some(age) = super::latency::gate_age_ms(core) else {
            continue;
        };
        let (task, nr, _) = super::latency::last_gate(core);
        gates.push_str(&alloc::format!(" {core}: slot {task}/nr {nr}/{age}ms;"));
    }
    line.push_str(&alloc::format!("\n  last gate per core:{gates}"));
    #[cfg(feature = "selftest")]
    line.push_str(&alloc::format!("\n  {}", cowstat::line()));
    line
}

/// One line per live task slot for the selftest progress heartbeat: whether the
/// task is current on a core, ready, or asleep, with the deadline it chose and
/// the park site it last named.
///
/// [`machine_state`] says what each core is running *now*; the heartbeat that
/// prints it is that task by construction, so the parked ones are invisible in
/// it. This is the complement, and it exists for the one question the stall
/// instrument still could not answer: at the captured `t-thread-join` stop every
/// program task was silent while the machine kept dispatching, and the line
/// could not say which slots were asleep until an instant, which until somebody
/// waked them, or which stood in no queue at all. The deadline's two numbers are
/// the reading: `-0ms/+max` is "until woken", a positive `-Nms` with the entry
/// still queued is a deadline the tick has not served, and a slot in neither
/// queue that no core names is a task the scheduler has lost.
///
/// Selftest only: the line is long, and the mode that prints it is already the
/// instrument.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub fn task_states() -> alloc::string::String {
    let now = crate::hal::since_boot_nanos();
    let mut line = alloc::string::String::new();
    with_table(|t| {
        line.push_str(&alloc::format!(
            "tasks: ready {} sleeping {}; wake {}/{}/{};",
            t.sched.ready_count(),
            t.sched.sleeping_count(),
            WAKE_CALLS.load(core::sync::atomic::Ordering::Relaxed),
            WAKE_HITS.load(core::sync::atomic::Ordering::Relaxed),
            WAKE_MISSES.load(core::sync::atomic::Ordering::Relaxed),
        ));
        for (slot, task) in t.tasks.iter().enumerate() {
            let Some(task) = task.as_ref() else { continue };
            let id = TaskId(slot);
            let pid = pid_number_of(id).unwrap_or(0);
            let comm = task.mm.comm_name_bytes();
            let exe = task.exe.as_bytes();
            let mut tail = [0u8; 32];
            let n = exe.len().min(tail.len());
            tail[..n].copy_from_slice(&exe[exe.len() - n..]);
            let comm_end = comm.iter().position(|&b| b == 0).unwrap_or(comm.len());
            let name = if comm_end > 0 {
                core::str::from_utf8(&comm[..comm_end]).unwrap_or("?")
            } else {
                core::str::from_utf8(&tail[..n]).unwrap_or("?")
            };
            if is_scheduler(id) {
                // A scheduler slot is current on the core whose number its
                // slot encodes; asking `currents` would match an offline
                // core's starting value first.
                line.push_str(&alloc::format!(" {slot}/{pid}:K ({name});"));
            } else if let Some(core) = t.currents.iter().position(|&cur| cur == id) {
                line.push_str(&alloc::format!(" {slot}/{pid}:C{core} ({name});"));
            } else if let Some(deadline) = t.sched.sleeping_deadline(id) {
                // "Until woken" sleeps name `u64::MAX`, and the two clock
                // reads inside `block_until_nanos` leave a deadline a few
                // nanoseconds under it - both read as forever here, not as
                // 585-million-year figures.
                let left = deadline.saturating_sub(now);
                let timing = if left > u64::MAX / 2 {
                    alloc::string::String::from("-0ms/+max")
                } else {
                    alloc::format!(
                        "-{}ms/+{}ms",
                        now.saturating_sub(deadline) / 1_000_000,
                        left / 1_000_000
                    )
                };
                line.push_str(&alloc::format!(
                    " {slot}/{pid}:S park {} sys {} dl {timing} ({name});",
                    park_site(slot),
                    last_syscall(slot),
                ));
            } else if t.sched.is_ready(id) {
                line.push_str(&alloc::format!(" {slot}/{pid}:R ({name});"));
            } else if task.exited {
                line.push_str(&alloc::format!(" {slot}/{pid}:X ({name});"));
            } else {
                // A slot in none of the queues is the reading a lost task leaves:
                // name its own record so the next capture says which core may
                // still be switching away from it (`switching_from`), where it
                // last parked, and what it last called.
                let switching = t
                    .switching_from
                    .iter()
                    .position(|&abandoned| abandoned == id);
                line.push_str(&alloc::format!(
                    " {slot}/{pid}:? park {} sys {} home {}{} ({name});",
                    park_site(slot),
                    last_syscall(slot),
                    task.home_core,
                    switching.map_or_else(
                        || alloc::string::String::new(),
                        |core| alloc::format!(" switch-from {core}")
                    ),
                ));
            }
        }
    });
    line
}

/// Publish the mask `smp::install` measured.
#[cfg(target_os = "none")]
pub(crate) fn set_online_mask(mask: u64) {
    ONLINE_MASK.store(mask, core::sync::atomic::Ordering::Release);
}

/// The cores this machine brought up.
pub(crate) fn online_mask() -> u64 {
    ONLINE_MASK.load(core::sync::atomic::Ordering::Acquire)
}
