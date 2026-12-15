//! The `sched` suite: context switch, round-robin, preemption, sleep, idle, and
//! priority-based core stealing.
//!
//! A child of `sched` and compiled only into a test build, but it uses the
//! module's *public* API rather than its private state - the honest answer here,
//! because everything these cases observe (`task_count`, `permanent_tasks`,
//! `exit_code`) has a reader outside the suite anyway. A child module would buy
//! nothing but coupling (`docs/NOTES.md` §15.21).
//!
//! The cases assert on [`RECORD`] - which task ran, in the order they ran - rather
//! than on the log, because interleaving is exactly what has to be proven: a boot
//! log that reads correctly is not evidence that two tasks took turns.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use crate::case_check;
use crate::hal;
use crate::kunit::{Case, Phase, Suite};
use crate::mm::{PAGE_SIZE, frame_stats, heap_stats};
use crate::println;

use super::{
    MAX_TASKS, Priority, TaskId, discard_exit_code, exit_code, permanent_tasks, sleep_ticks, spawn,
    spawn_on_core, task_count, yield_now,
};

/// The suite this module contributes to the boot's self-tests.
pub const SUITE: Suite = Suite {
    name: "sched",
    phase: Phase::Scheduler,
    cases: &[
        Case {
            name: "alternating",
            run: alternating,
        },
        Case {
            name: "preempted",
            run: preempted,
        },
        Case {
            name: "sleeping",
            run: sleeping,
        },
        Case {
            name: "idling",
            run: idling,
        },
        Case {
            name: "priority_wins",
            run: priority_wins,
        },
        Case {
            name: "reaping",
            run: reaping,
        },
        Case {
            name: "table_borrow_is_enforced",
            run: table_borrow_is_enforced,
        },
        Case {
            name: "stacks_returned",
            run: stacks_returned,
        },
        Case {
            name: "the_tenant_ledger_agrees_with_the_table",
            run: the_tenant_ledger_agrees_with_the_table,
        },
        Case {
            name: "refused_load_returns_frames",
            run: refused_load_returns_frames_case,
        },
        Case {
            name: "lazy_layout_rules",
            run: lazy_layout_rules_case,
        },
        Case {
            name: "taken_page_returns_claimed_frame",
            run: taken_page_returns_claimed_frame_case,
        },
        Case {
            name: "a_missing_page_table_frame_ends_the_process",
            run: a_missing_page_table_frame_ends_the_process_case,
        },
        Case {
            name: "one_disown_takes_one_entry_and_says_so",
            run: one_disown_takes_one_entry_and_says_so_case,
        },
        Case {
            name: "syscall_spans_are_recorded_through_the_bridge",
            run: syscall_spans_are_recorded_through_the_bridge,
        },
        Case {
            name: "the_span_record_reads_as_percentiles",
            run: the_span_record_reads_as_percentiles,
        },
        #[cfg(target_arch = "aarch64")]
        Case {
            name: "el1_irq_keeps_the_simd_registers",
            run: el1_irq_keeps_the_simd_registers,
        },
        Case {
            name: "a_cleared_stop_does_not_lose_the_task",
            run: a_cleared_stop_does_not_lose_the_task,
        },
        Case {
            name: "a_reaped_slot_leaves_no_sleep_entry",
            run: a_reaped_slot_leaves_no_sleep_entry,
        },
        Case {
            name: "timer_flags_are_published_under_the_table",
            run: timer_flags_are_published_under_the_table,
        },
    ],
};

/// A page table the machine cannot grow is memory, not a bad address, so the
/// fault path ends the process the way Linux's OOM killer does instead of
/// telling it `SIGSEGV` (`docs/notes/` §8.0 / §8.0.1).
///
/// The decision lives in `child_mm`; this case reports the verdict its own test
/// door reaches. The counterfactual is folding `NoFrame` back into `PageTaken`
/// (which is what the code did before `MapError` existed): the first claim goes
/// red while its neighbours stay green.
fn a_missing_page_table_frame_ends_the_process_case(
    _info: &crate::boot::BootInfo,
) -> Result<(), String> {
    super::runtime::a_missing_page_table_frame_ends_the_process()?;
    println!("a page table with no frame left is answered as memory, and the frame goes back");
    Ok(())
}

/// One `disown` takes one list entry and answers whether it took one.
///
/// The decision lives in `child_mm`, so this case only reports the verdict the
/// module's own test door reaches. Two counterfactuals, one per half: `retain`
/// (which takes every entry naming the frame, so a frame held twice loses one
/// entry and one reference - a leak) and an unconditional `()` (which lets a
/// `munmap` free a frame the last thread's reaper already took - the double
/// free a 4-core mask-only sweep died of, `docs/notes/` §10.5).
fn one_disown_takes_one_entry_and_says_so_case(
    _info: &crate::boot::BootInfo,
) -> Result<(), String> {
    super::runtime::one_disown_takes_one_entry_and_says_so()?;
    println!("one disown took exactly one entry, and a frame already gone answered so");
    Ok(())
}

/// A fault whose page another task installed is resolved, and its redundant
/// frame returned.
///
/// The decision lives in `child_mm`, so this case only reports the verdict the
/// module's own test door reaches (`adopt_claimed`'s `PageTaken` half). The
/// counterfactual is answering `Refused` there: the case's first claim goes red
/// while its neighbours stay green (`docs/notes/` §4ai).
fn taken_page_returns_claimed_frame_case(_info: &crate::boot::BootInfo) -> Result<(), String> {
    super::runtime::taken_page_returns_claimed_frame()?;
    println!("a page taken by another task resolved the fault and returned the frame");
    Ok(())
}

/// A load refused part-way gives back every frame it took.
///
/// `load_user` is private to `runtime::load`, so the probe itself lives there
/// and this case only reports its verdict - the same shape the frame allocator
/// uses for a check that must read a module's private state. The counterfactual
/// is dropping `give_back_frames` from the refusal path: the frame taken for
/// the first segment stays taken, and the "leaked frames" claim goes red
/// (`docs/notes/` §8.0.3).
fn refused_load_returns_frames_case(_info: &crate::boot::BootInfo) -> Result<(), String> {
    super::runtime::refused_load_returns_frames()?;
    println!("a refused load returned every frame it took");
    Ok(())
}

/// A layout the lazy description cannot name keeps the eager fill.
///
/// `segments_layable` is private to `runtime::load`, so the probe lives there
/// and this case reports its verdict. The counterfactual is any one of the
/// four refusals admitting the description: an image mapped over offsets that
/// do not name its pages faults into raw file bytes, or overlays one
/// segment's VMA on another's (`docs/notes/` - the exec lazy-load record).
fn lazy_layout_rules_case(_info: &crate::boot::BootInfo) -> Result<(), String> {
    super::runtime::lazy_layout_rules()?;
    println!("layouts the lazy description cannot name kept the eager fill");
    Ok(())
}

/// Which task ran, in the order they ran.
static RECORD: [AtomicU8; 64] = [const { AtomicU8::new(0) }; 64];
static RECORD_LEN: AtomicUsize = AtomicUsize::new(0);

/// Note that `who` ran. Called from inside the tasks these cases spawn.
///
/// This is the one place in the suite that still panics, and the reason is that
/// it runs in a *task*: a failure there has no case to return to. It is a
/// scaffold rather than a check - the record is sized so that it cannot fill
/// within a case's five or ten slices - and a machine that overran it is one whose
/// scheduler ran a task a hundred times more often than it was asked to.
fn record(who: u8) {
    crate::sync::irq::with(|_| {
        let index = RECORD_LEN.fetch_add(1, Ordering::Relaxed);
        assert!(index < RECORD.len(), "the run record is full");
        RECORD[index].store(who, Ordering::Relaxed);
    });
}

/// What [`record`] has collected since the last [`reset_record`].
fn recorded() -> Vec<u8> {
    RECORD
        .iter()
        .take(RECORD_LEN.load(Ordering::Relaxed))
        .map(|entry| entry.load(Ordering::Relaxed))
        .collect()
}

fn reset_record() {
    RECORD_LEN.store(0, Ordering::Relaxed);
}

/// Wait until every task this suite started has finished and been reaped.
///
/// `pub` rather than `pub(crate)` because the two suites that run after this one -
/// `vfs`'s and the syscall gate's - are in the *wiring layer's* checks directory
/// until they move, and a `pub(crate)` item does not cross that boundary. It
/// belongs here regardless: the helper is about the scheduler's task table, which
/// is this module's.
pub fn drain() {
    let mut turns = 0usize;
    while task_count() > permanent_tasks() {
        discard_codes();
        sleep_ticks(1);
        turns += 1;
        if turns == 400 {
            let ids = occupied_slots();
            let details = slot_details();
            println!(
                "drain: {} slot(s) after 400 turns (permanent {}) {:?} {:?}",
                task_count(),
                permanent_tasks(),
                ids,
                details
            );
            panic!("drain: tasks nobody collects");
        }
    }
}

/// Which slots are occupied right now, for a diagnosis.
fn occupied_slots() -> alloc::vec::Vec<usize> {
    crate::sched::with_table(|t| {
        (0..crate::sched::MAX_TASKS)
            .filter(|&slot| t.tasks[slot].is_some())
            .collect()
    })
}

/// Wait until `id` has left an exit code, by polling rather than sleeping.
pub fn wait_for_code(id: TaskId) {
    while exit_code(id).is_none() {
        sleep_ticks(1);
    }
}

/// Take every exit code nobody is going to ask for, so the slots they hold can be
/// freed.
fn discard_codes() {
    for slot in 2..MAX_TASKS - 1 {
        discard_exit_code(TaskId(slot));
    }
}

/// Two tasks at the same priority take turns.
///
/// The record is this case's own, and it is proved complete before it is read:
/// the two tasks are gone (their last write is `ALT_DONE`) before the array is
/// walked, so a slice recorded after the read cannot be reported as a duplicate.
/// The loop carries **no console write**: `claim_wire` parks a task while
/// another core holds the wire, so a printing task is legitimately not
/// runnable and its peer recording twice is not a rotation failure. Measured
/// 2026-12-12, the per-slice printout was this case's own duplicate source; the
/// other was a second ready entry from a wake over a task left ready beside its
/// sleep entry, fixed in `push_ready_deferred` (`docs/notes/` §17-smp-deferral).
static ALT_RECORD: [AtomicU8; 32] = [const { AtomicU8::new(0) }; 32];
static ALT_LEN: AtomicUsize = AtomicUsize::new(0);
static ALT_DONE: AtomicUsize = AtomicUsize::new(0);

fn alternating_record(who: u8) {
    crate::sync::irq::with(|_| {
        let index = ALT_LEN.fetch_add(1, Ordering::Relaxed);
        assert!(index < ALT_RECORD.len(), "the alternating record is full");
        ALT_RECORD[index].store(who, Ordering::Relaxed);
    });
}

fn alternating(_info: &crate::boot::BootInfo) -> Result<(), String> {
    ALT_LEN.store(0, Ordering::Relaxed);
    ALT_DONE.store(0, Ordering::Relaxed);
    crate::sync::irq::with(|_| {
        // Skin in the game: the property is this core's rotation among equal
        // priorities. Pin both tasks to the boot core, or a mask that lets any
        // core run anything turns the check into a measurement of where the
        // machine happened to place them.
        for who in [0u8, 1] {
            spawn_on_core(0, move || {
                for _ in 0..5 {
                    alternating_record(who);
                    yield_now();
                }
                ALT_DONE.fetch_add(1, Ordering::Release);
            });
        }
    });
    drain();
    // The two tasks have to be *gone* before the array is read: their last
    // write is the done counter, and a slice recorded after the read is
    // exactly the duplicate this case used to report.
    let start = crate::hal::since_boot_nanos();
    while ALT_DONE.load(Ordering::Acquire) < 2 {
        if crate::hal::since_boot_nanos() - start > 3_000_000_000 {
            return Err(String::from("the two alternating tasks did not finish"));
        }
        yield_now();
    }
    let got: Vec<u8> = ALT_RECORD
        .iter()
        .take(ALT_LEN.load(Ordering::Relaxed))
        .map(|entry| entry.load(Ordering::Relaxed))
        .collect();
    let repeats = got.windows(2).filter(|pair| pair[0] == pair[1]).count();
    case_check!(
        got.len() == 10 && repeats <= 2,
        "two tasks at the same priority did not take turns: {got:?}"
    );
    // The switch published this core's new task where a reader without the
    // table lock can see it: the per-processor block must name the same task
    // `current` does, or a cross-core wake would aim at the wrong one.
    case_check!(
        crate::percpu::here().task() == crate::sched::current().0 as u32,
        "the per-processor block does not name the task this core is running"
    );
    println!("two tasks alternated five slices each, and the per-core block names the runner");
    Ok(())
}

/// A task that never yields still loses the core.
fn preempted(_info: &crate::boot::BootInfo) -> Result<(), String> {
    reset_record();
    const SPIN_TICKS: u64 = 10;

    spawn(
        || {
            let start = hal::ticks();
            while hal::ticks() - start < SPIN_TICKS {
                core::hint::spin_loop();
            }
            record(0);
        },
        Priority::NORMAL,
    );
    spawn(
        || {
            for _ in 0..3 {
                record(1);
                yield_now();
            }
        },
        Priority::NORMAL,
    );
    drain();

    case_check!(
        recorded() == vec![1, 1, 1, 0],
        "a task that never yielded held the core to itself: {:?}",
        recorded()
    );
    println!("a task that never yielded was preempted for {SPIN_TICKS} ticks");
    Ok(())
}

/// What the sleeping task measured about its own sleep.
///
/// A task cannot return a value to the case that spawned it, so the number it
/// observed comes back through a static. It is the *whole* of the task's claim -
/// how long the sleep actually took - and asserting it in the case rather than
/// inside the task is what makes the failure name the number instead of panicking
/// the machine with it.
static SLEPT_TICKS: AtomicUsize = AtomicUsize::new(0);

/// A sleeping task is off the ready queue until the clock puts it back.
fn sleeping(_info: &crate::boot::BootInfo) -> Result<(), String> {
    reset_record();
    const SLEEP_TICKS: u64 = 10;

    spawn(
        || {
            record(0);
            let start = hal::ticks();
            sleep_ticks(SLEEP_TICKS);
            SLEPT_TICKS.store((hal::ticks() - start) as usize, Ordering::Relaxed);
            record(0);
        },
        Priority::NORMAL,
    );
    sleep_ticks(1);
    spawn(
        || {
            for _ in 0..3 {
                record(1);
                yield_now();
            }
        },
        Priority::NORMAL,
    );
    drain();

    let got = recorded();
    case_check!(
        got == vec![0, 1, 1, 1, 0],
        "a sleeping task kept running: {got:?}"
    );
    let slept = SLEPT_TICKS.load(Ordering::Relaxed) as u64;
    case_check!(
        (SLEEP_TICKS..SLEEP_TICKS + 3).contains(&slept),
        "asked for {SLEEP_TICKS} ticks of sleep and got {slept}"
    );
    println!("a task slept {slept} ticks while the other ran");
    Ok(())
}

/// The scheduler's idle path still wakes on the clock.
fn idling(_info: &crate::boot::BootInfo) -> Result<(), String> {
    reset_record();
    spawn(|| record(0), Priority::NORMAL);
    drain();

    record(1);
    sleep_ticks(5);
    record(1);

    let got = recorded();
    case_check!(
        got == vec![0, 1, 1],
        "the boot task did not come back from a sleep with nothing else runnable: {got:?}"
    );
    println!("the scheduler idled with nothing to run and the clock woke it");
    Ok(())
}

/// A higher band takes the core from a task that is already running.
fn priority_wins(_info: &crate::boot::BootInfo) -> Result<(), String> {
    reset_record();
    const SPIN_TICKS: u64 = 5;
    const WAKE_AFTER: u64 = 2;

    spawn(
        || {
            let start = hal::ticks();
            while hal::ticks() - start < SPIN_TICKS {
                core::hint::spin_loop();
            }
            record(0);
        },
        Priority::LOW,
    );
    spawn(
        || {
            sleep_ticks(WAKE_AFTER);
            for _ in 0..2 {
                record(1);
                yield_now();
            }
        },
        Priority::HIGH,
    );
    drain();

    let got = recorded();
    case_check!(
        got == vec![1, 1, 0],
        "a HIGH task did not outrank a LOW one that held the core: {got:?}"
    );
    println!("a HIGH task took the core from a spinning LOW one");
    Ok(())
}

/// Every task the cases above started has been reaped.
///
/// An absolute claim rather than a delta, which is why it can be a case of its
/// own: "the alive count is the permanent count" needs no baseline, and the five
/// scenarios above each drained.
fn reaping(_info: &crate::boot::BootInfo) -> Result<(), String> {
    case_check!(
        task_count() == permanent_tasks(),
        "a task that exited was never reaped: {} alive, {} permanent",
        task_count(),
        permanent_tasks()
    );
    println!("every task reaped");
    Ok(())
}

/// A task's stack comes back to the frame allocator when the task is reaped.
///
/// Measured over a window this case owns - spawn, wait, look - rather than across
/// the whole family, and the reason is the shape of the claim: the original
/// compared the frames consumed by all five scenarios against the heap's growth
/// over the same span, so split into a case of its own it would compare a baseline
/// against whatever the state happened to be by the time the last scenario ended.
/// The claim itself is the same one: the *only* frames this window consumes are
/// the heap's own growth, so every stack came back.
fn stacks_returned(_info: &crate::boot::BootInfo) -> Result<(), String> {
    let before = (frame_stats().free, heap_stats().mapped);
    for _ in 0..4 {
        spawn(|| {}, Priority::NORMAL);
    }
    drain();
    let after = (frame_stats().free, heap_stats().mapped);
    let heap_growth = (after.1 - before.1) / PAGE_SIZE;
    case_check!(
        before.0 - after.0 == heap_growth,
        "a task stack was not returned to the frame allocator: {} frames consumed, \
         {} of them the heap's own growth",
        before.0 - after.0,
        heap_growth
    );
    println!("every stack returned to the frame allocator");
    Ok(())
}

/// The lock-free tenant ledger says what the table says, slot for slot.
///
/// `TENANTS` exists so that a block-cache claim can ask "which task is this,
/// and is it still there?" without the table lock - the inversion a four-core
/// mask-only sweep hung on (`docs/notes/` §6.210). A ledger that could drift
/// from the table would be worse than the lock it replaced: a claim would give
/// a live holder's work away, or wait for ever on one that is gone. So the
/// agreement is a claim, not an assumption, and it is checked on every slot
/// rather than on a sample - an empty slot reading as occupied is the failure
/// that never shows up in a happy-path test.
///
/// The counterfactual is a `publish_tenant` that skips the `exited` half: the
/// released-slot claim stays green (a release writes zero) while the
/// exited-but-unreaped claim goes red, which is why both halves are walked.
fn the_tenant_ledger_agrees_with_the_table(_info: &crate::boot::BootInfo) -> Result<(), String> {
    // An exited-but-unreaped slot does not exist on a healthy machine for long:
    // `reap` collects it on the next turn. So the case *makes* one, with the
    // same window `pin_reap_waits_for_switching_from` uses - a task confined to
    // this core, taken out of the ready bands, marked `exited` while the core
    // still names it as the one it is switching from, which is exactly the
    // shape `reap` must leave alone.
    // `Table::core_slot()`'s own arithmetic, which is private: the index of
    // this core into the table's per-core arrays.
    let core = crate::hal::core_index() as usize % crate::percpu::MAX_CPUS;
    let dead_id = crate::sched::spawn_on_core(core as u32, || crate::sched::block_until(|| false));

    // The whole comparison runs **inside** one table borrow, which is the point:
    // the ledger answers while the lock is held, because it does not want it.
    // A `slot_tenant` that still took the table lock here would deadlock the
    // machine rather than fail the case - the same inversion the ledger exists
    // to remove, caught at its most obvious.
    let outcome = crate::sched::with_table_public(|t| {
        let Some(task) = t.tasks[dead_id.0].as_mut() else {
            return Err(alloc::format!(
                "the probe task {dead_id:?} was gone before the window"
            ));
        };
        t.sched.leave_ready(dead_id);
        task.exited = true;
        crate::sched::runtime::note_tenant_exited(dead_id.0);
        t.switching_from[core] = dead_id;

        let mut checked = 0usize;
        let mut disagreements: Vec<(usize, Option<(u64, bool)>, Option<(u64, bool)>)> = Vec::new();
        for slot in 0..MAX_TASKS {
            let table_answer = t.tasks[slot]
                .as_ref()
                .map(|task| (t.generations[slot], !task.exited));
            let ledger_answer = crate::sched::slot_tenant(TaskId(slot));
            if table_answer != ledger_answer {
                disagreements.push((slot, table_answer, ledger_answer));
            }
            checked += 1;
        }
        // The two shapes a claim actually asks about, named rather than inferred
        // from the walk: a live slot answers `Some((_, true))` and an exited one
        // `Some((_, false))` - never `None`, which would read as "nobody here"
        // and let a live claim be given away.
        let dead_reads = crate::sched::slot_tenant(dead_id);
        let live_reads = crate::sched::slot_tenant(t.cur());
        // The identity door this ledger was built for: what this core is
        // running, answered without the lock, must be what the table says.
        let current_agrees = t.cur() == crate::sched::current();
        Ok((
            checked,
            disagreements,
            dead_reads,
            live_reads,
            current_agrees,
            t.cur(),
            t.generations[dead_id.0],
        ))
    });

    // Close the window whatever the comparison said, so a red case does not
    // leave a task nobody can reap.
    let closed = crate::sched::with_table_public(|t| {
        t.switching_from[core] = TaskId(usize::MAX);
        t.reap();
        t.tasks[dead_id.0].is_none()
    });
    case_check!(
        closed,
        "the probe task outlived its window and nobody could reap it"
    );

    let (checked, disagreements, dead_reads, live_reads, current_agrees, running, generation) =
        outcome?;
    case_check!(
        disagreements.is_empty(),
        "the tenant ledger disagreed with the table on {} of {checked} slot(s): {:?}",
        disagreements.len(),
        disagreements
    );
    case_check!(
        dead_reads == Some((generation, false)),
        "an exited, unreaped slot read as {dead_reads:?}, not Some(({generation}, false))"
    );
    case_check!(
        live_reads.is_some_and(|(_, alive)| alive),
        "the running task's slot read as {live_reads:?} rather than live"
    );
    case_check!(
        current_agrees,
        "`current` answered a different task than the table names for this core"
    );
    // An empty slot is the third shape, and the one a happy-path test never
    // reaches: it must read `None`, not `Some((_, false))`.
    let free =
        crate::sched::with_table_public(|t| (0..MAX_TASKS).find(|&slot| t.tasks[slot].is_none()));
    if let Some(slot) = free {
        case_check!(
            crate::sched::slot_tenant(TaskId(slot)).is_none(),
            "the empty slot {slot} read as occupied"
        );
    }
    let _ = running;

    println!("the tenant ledger agreed with the table on all {checked} slots");
    Ok(())
}

/// A task switch asked for **inside** a `with_table` closure is refused, not
/// aliased.
///
/// This is the invariant item 301 found the hard way (`docs/notes/` §6.181): a
/// fault resolved a file mapping's page by reading it, the read parked on the
/// block device, the park switched tasks, and the switch re-entered the task
/// table while its `&mut` was still live. Two `&mut Table`s to one object is not
/// a race that needs luck to show - one core makes it deterministic undefined
/// behaviour - but it *showed* as an intermittent weston segfault, which is why
/// the rule is now a check at the one path every switch takes rather than a
/// sentence in a doc comment.
///
/// The claim is the guard, so the case has to make a closure that yields and see
/// it refused. `catch_unwind` is not available (`panic = "abort"` ends the
/// machine), so the probe is a **nested** borrow instead: entering `with_table`
/// and asking the same question the switch asks, which must read `true` from
/// inside and `false` from outside. That pins the depth counter the assertion is
/// built on - a counter that read zero inside would make the assertion vacuous,
/// and a vacuous assertion passes every test.
fn table_borrow_is_enforced(_info: &crate::boot::BootInfo) -> Result<(), String> {
    case_check!(
        !crate::sched::runtime::table_borrowed(),
        "a table borrow was reported live outside any closure"
    );
    let (inside, nested) = crate::sched::runtime::with_table_public(|t| {
        let inside = crate::sched::runtime::table_borrowed();
        // A nested entry must also be visible - the counter is a depth, not a
        // flag, because a closure that calls a helper which borrows again is
        // legal as long as neither of them parks.
        let nested =
            crate::sched::runtime::with_table_public(|_| crate::sched::runtime::table_borrowed());
        let _ = t;
        (inside, nested)
    });
    case_check!(
        inside,
        "the borrow counter read zero from inside a `with_table` closure, so the \
         switch assertion is vacuous"
    );
    case_check!(
        nested,
        "a nested `with_table` did not raise the depth, so the assertion could be \
         fooled by one level of indirection"
    );
    case_check!(
        !crate::sched::runtime::table_borrowed(),
        "the borrow counter was left raised after the closure returned"
    );
    println!("a table borrow is visible while it is held, and the switch guard can see it");
    Ok(())
}

/// The IF=0-stretch instrument records spans through the same door the gates
/// use.
///
/// The case walks the full bridge the machine's gates walk - `hal::kernel`'s
/// free fn, the registered [`crate::hal::kernel::Kernel`], the
/// `kernel_services` impl, `sched::latency`'s statics - so every link but the
/// two two-line hook insertions in the gate bodies themselves is pinned here.
/// Those two hooks are the residual gap this case cannot reach (a boot suite
/// runs before any ring-3 gate entry), and their verification is the
/// heartbeat's `syscall max=` line on a `heartbeat` boot: the record's count
/// only moves if a gate called it. The counterfactual is dropping the hooks:
/// this case stays green (it drives the bridge directly), which is why the
/// heartbeat line, not this case, is the wiring's own check (`docs/notes/`
/// §17).
fn syscall_spans_are_recorded_through_the_bridge(
    _info: &crate::boot::BootInfo,
) -> Result<(), String> {
    let before = crate::sched::latency::snapshot();
    crate::hal::kernel::note_syscall_enter();
    crate::hal::kernel::note_syscall_exit();
    let after = crate::sched::latency::snapshot();
    case_check!(
        after.samples == before.samples + 1,
        "an enter/exit pair through the hal bridge did not record one span \
         (samples {before} -> {after})",
        before = before.samples,
        after = after.samples
    );
    case_check!(
        after.max >= before.max,
        "the high-water mark moved backwards"
    );
    println!(
        "the span instrument recorded one span through the bridge (samples now {}, max {}us)",
        after.samples,
        after.max / 1_000
    );
    Ok(())
}

/// The record's percentile answer reads off the histogram, not off a second
/// copy of the counts.
///
/// The arithmetic lives host-tested in `sched::latency`'s own `#[cfg(test)]`
/// module; this case pins the one thing a boot can see - that a machine whose
/// gates have recorded spans answers a percentile at all, and that the answer
/// is an upper bound no recorded span can exceed. It reads rather than
/// drives: a `reset_for_test` here would erase the machine's own boot-long
/// record for the cases after it.
fn the_span_record_reads_as_percentiles(_info: &crate::boot::BootInfo) -> Result<(), String> {
    let got = crate::sched::latency::snapshot();
    let p99 = crate::sched::latency::percentile(99);
    case_check!(
        p99.is_some() && got.samples > 0,
        "the machine has run gate entries but the span record is empty \
         (samples {}, max {})",
        got.samples,
        got.max
    );
    // The histogram and the maximum are one record, not two: the last
    // populated bucket's upper bound must cover the recorded maximum, and the
    // p99 answer must sit no higher than that tail bucket. A max that escaped
    // its own histogram would mean the two halves were fed by different
    // spans.
    let top = crate::sched::latency::percentile(100);
    case_check!(
        top.unwrap() >= got.max,
        "the histogram's top bucket does not cover the recorded maximum \
         (top {t}us, max {m}us)",
        t = top.unwrap() / 1_000,
        m = got.max / 1_000
    );
    case_check!(
        p99.unwrap() <= top.unwrap(),
        "p99 answered above the histogram's top bucket \
         (p99 {p}us, top {t}us)",
        p = p99.unwrap() / 1_000,
        t = top.unwrap() / 1_000
    );
    println!(
        "the span record answers p99 = {}us under top = {}us against max = {}us over {} spans",
        p99.unwrap() / 1_000,
        top.unwrap() / 1_000,
        got.max / 1_000,
        got.samples
    );
    Ok(())
}

/// The EL1 trap entry must hand the interrupted kernel back its SIMD registers.
///
/// The compiler keeps live constants in `q0..q31`, and an exception is not a
/// call: the handler's own Rust - `core`'s formatting and `memcpy` included -
/// uses the same registers. This sets all thirty-two low halves to one pattern,
/// waits two timer ticks with no call in between, and reads them back. The
/// counterfactual is the EL1 stub without its 528-byte save, which hands the
/// handler's scratch back instead - measured as the synthetic ELF's header pair
/// arriving at `refused_load_returns_frames`'s store as `[0xff, 0]`.
#[cfg(target_arch = "aarch64")]
fn el1_irq_keeps_the_simd_registers(_info: &crate::boot::BootInfo) -> Result<(), String> {
    let pattern = 0x0123_4567_89ab_cdefu64;
    let before = hal::ticks();
    let bad: u64;
    // SAFETY: the block touches no memory and reads no device; it sets and
    // reads the floating-point registers and polls the counter. Every vector
    // register is declared clobbered, so nothing the compiler held there is
    // expected back.
    unsafe {
        core::arch::asm!(
            "fmov d0, {p}",
            "fmov d1, {p}",
            "fmov d2, {p}",
            "fmov d3, {p}",
            "fmov d4, {p}",
            "fmov d5, {p}",
            "fmov d6, {p}",
            "fmov d7, {p}",
            "fmov d8, {p}",
            "fmov d9, {p}",
            "fmov d10, {p}",
            "fmov d11, {p}",
            "fmov d12, {p}",
            "fmov d13, {p}",
            "fmov d14, {p}",
            "fmov d15, {p}",
            "fmov d16, {p}",
            "fmov d17, {p}",
            "fmov d18, {p}",
            "fmov d19, {p}",
            "fmov d20, {p}",
            "fmov d21, {p}",
            "fmov d22, {p}",
            "fmov d23, {p}",
            "fmov d24, {p}",
            "fmov d25, {p}",
            "fmov d26, {p}",
            "fmov d27, {p}",
            "fmov d28, {p}",
            "fmov d29, {p}",
            "fmov d30, {p}",
            "fmov d31, {p}",
            // One tick period is four milliseconds; a sixteenth of a second
            // holds at least two, with no call that would let the compiler
            // move the pattern out of the registers.
            "mrs {freq}, cntfrq_el0",
            "lsr {freq}, {freq}, #4",
            "mrs {t}, cntvct_el0",
            "add {deadline}, {t}, {freq}",
            "2:",
            "mrs {t}, cntvct_el0",
            "cmp {t}, {deadline}",
            "b.lo 2b",
            "fmov {v}, d0",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d1",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d2",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d3",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d4",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d5",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d6",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d7",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d8",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d9",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d10",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d11",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d12",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d13",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d14",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d15",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d16",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d17",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d18",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d19",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d20",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d21",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d22",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d23",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d24",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d25",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d26",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d27",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d28",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d29",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d30",
            "cmp {v}, {p}",
            "b.ne 9f",
            "fmov {v}, d31",
            "cmp {v}, {p}",
            "b.ne 9f",
            "mov {bad}, #0",
            "b 8f",
            "9:",
            "mov {bad}, #1",
            "8:",
            p = in(reg) pattern,
            freq = out(reg) _,
            t = out(reg) _,
            deadline = out(reg) _,
            v = out(reg) _,
            bad = out(reg) bad,
            out("v0") _,
            out("v1") _,
            out("v2") _,
            out("v3") _,
            out("v4") _,
            out("v5") _,
            out("v6") _,
            out("v7") _,
            out("v8") _,
            out("v9") _,
            out("v10") _,
            out("v11") _,
            out("v12") _,
            out("v13") _,
            out("v14") _,
            out("v15") _,
            out("v16") _,
            out("v17") _,
            out("v18") _,
            out("v19") _,
            out("v20") _,
            out("v21") _,
            out("v22") _,
            out("v23") _,
            out("v24") _,
            out("v25") _,
            out("v26") _,
            out("v27") _,
            out("v28") _,
            out("v29") _,
            out("v30") _,
            out("v31") _,
            options(nomem, nostack),
        );
    }
    let after = hal::ticks();
    case_check!(
        after > before,
        "no timer tick landed while the SIMD registers were held"
    );
    if bad == 0 {
        Ok(())
    } else {
        Err(String::from(
            "an EL1 timer tick did not give the interrupted kernel its SIMD \
             registers back",
        ))
    }
}

/// Slot, `user`, `ap_runnable`, `affinity` per occupied slot - a stranded
/// task's shape is what names it, since a name is not kept.
fn slot_details() -> alloc::vec::Vec<(usize, bool, bool, u64)> {
    crate::sched::with_table(|t| {
        (0..crate::sched::MAX_TASKS)
            .filter_map(|slot| {
                t.tasks[slot]
                    .as_ref()
                    .map(|task| (slot, task.user, task.ap_runnable, task.affinity))
            })
            .collect()
    })
}

/// A reaped slot leaves no scheduler queue naming it.
///
/// The four-core aarch64 `complete_irq -> wake -> there is no task 9` crash
/// is [`crate::sched::pin_reap_retires_the_slots_scheduler_entries`]'s; this
/// is the suite entry that runs it.
fn a_reaped_slot_leaves_no_sleep_entry(_info: &crate::boot::BootInfo) -> Result<(), String> {
    crate::sched::pin_reap_retires_the_slots_scheduler_entries().map_err(String::from)
}

/// The timer-armed flags are published under the table lock, after the record.
///
/// The four-core aarch64 timer failures this pins are
/// [`crate::sched::pin_timer_flags_are_published_under_the_table`]'s; this is
/// the suite entry that runs it.
fn timer_flags_are_published_under_the_table(_info: &crate::boot::BootInfo) -> Result<(), String> {
    crate::sched::pin_timer_flags_are_published_under_the_table().map_err(String::from)
}

/// A stop cleared between `park`'s check and its sleep must not lose the task.
///
/// The cross-core window and its `?`-slot counterfactual are
/// [`crate::sched::pin_park_requeues_when_stop_cleared`]'s; this is the suite
/// entry that runs it. A one-core boot has nothing to interleave with, and the
/// door says so.
fn a_cleared_stop_does_not_lose_the_task(_info: &crate::boot::BootInfo) -> Result<(), String> {
    crate::sched::pin_park_requeues_when_stop_cleared()
}
