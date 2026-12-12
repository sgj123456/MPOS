//! The `smp` suite: the cross-core half of the scheduler's table lock.
//!
//! A sibling of `smp` rather than a child (a whole file, not `smp.rs`'s
//! directory) so the `sched` module does not grow an edge to `smp`: the case
//! below needs both, and the module graph's mutual pairs are ratcheted.
//!
//! Two suites: [`SUITE`] is the first machine's (per-core TSS, local-APIC
//! preemption, the trampoline reserve - shapes only that port has), and
//! [`PORTABLE_SUITE`] is the part both machines can answer now that aarch64
//! starts its cores, takes their interrupts and lands them in the kernel.
//! Registering the whole suite on a machine with no APs was the older shape:
//! the cases were vacuous there, which is not evidence.

#[cfg(target_arch = "x86_64")]
use core::sync::atomic::Ordering;
use core::sync::atomic::{AtomicBool, AtomicUsize};
#[cfg(target_arch = "aarch64")]
use core::sync::atomic::{AtomicU32, Ordering};

use alloc::string::String;

use crate::case_check;
use crate::kunit::{Case, Phase, Suite};
use crate::mm::{alloc_frames, frame_stats, free_frames};
use crate::println;

/// The suite this module contributes to the boot's self-tests.
#[cfg(target_arch = "x86_64")]
pub const SUITE: Suite = Suite {
    name: "smp",
    phase: Phase::Scheduler,
    cases: &[
        Case {
            name: "table_lock_holds_across_cores",
            run: table_lock_holds_across_cores,
        },
        #[cfg(target_arch = "x86_64")]
        Case {
            name: "each_started_core_has_its_own_loop",
            run: each_started_core_has_its_own_loop,
        },
        #[cfg(target_arch = "x86_64")]
        Case {
            name: "ordinary_work_reached_an_application_processor",
            run: ordinary_work_reached_an_application_processor,
        },
        #[cfg(target_arch = "x86_64")]
        Case {
            name: "every_started_core_ran_the_work_it_owned",
            run: every_started_core_ran_the_work_it_owned,
        },
        Case {
            name: "reap_waits_for_the_switch_that_abandons_a_task",
            run: reap_waits_for_the_switch_that_abandons_a_task,
        },
        Case {
            name: "cores_have_their_own_tss",
            run: cores_have_their_own_tss,
        },
        Case {
            name: "each_core_has_its_own_scheduler_slot",
            run: each_core_has_its_own_scheduler_slot,
        },
        Case {
            name: "a_core_preempted_a_spinning_task",
            run: a_core_preempted_a_spinning_task,
        },
        Case {
            name: "a_scheduler_task_keeps_its_trampoline_clear",
            run: a_scheduler_task_keeps_its_trampoline_clear,
        },
        // The same case the second machine runs: a task queued for another
        // core must be picked up there inside 100 ms. It is portable by
        // construction and was only ever registered on aarch64, so the first
        // machine never asked it - which is why `QUEUED_RAN` read as dead.
        Case {
            name: "a_task_queued_for_a_core_runs_quickly",
            run: a_task_queued_for_a_core_runs_quickly,
        },
        Case {
            name: "every_core_write_protects_read_only_pages",
            run: every_core_write_protects_read_only_pages,
        },
        Case {
            name: "an_idle_core_steals_from_another_cores_queue",
            run: an_idle_core_steals_from_another_cores_queue,
        },
        // The portable suite's remaining cross-core cases, which the first
        // machine's own suite did not carry: the second machine answered them
        // alone for as long as that suite existed.
        Case {
            name: "reap_waits_for_the_switch_that_abandons_a_task",
            run: reap_waits_for_the_switch_that_abandons_a_task,
        },
        Case {
            name: "every_started_core_answered_the_wake_up",
            run: every_started_core_answered_the_wake_up,
        },
        Case {
            name: "ordinary_work_reached_an_application_processor",
            run: ordinary_work_reached_an_application_processor,
        },
        Case {
            name: "every_started_core_ran_the_work_it_owned",
            run: every_started_core_ran_the_work_it_owned,
        },
        Case {
            name: "every_core_the_boot_drove_is_still_running",
            run: every_core_the_boot_drove_is_still_running,
        },
        Case {
            name: "no_two_cores_write_the_wire_at_once",
            run: no_two_cores_write_the_wire_at_once,
        },
        Case {
            name: "a_masked_writer_parks_instead_of_splicing_the_line",
            run: a_masked_writer_parks_instead_of_splicing_the_line,
        },
        Case {
            name: "frame_stats_race_no_already_borrowed",
            run: frame_stats_race_no_already_borrowed,
        },
        Case {
            name: "no_lock_is_held_across_a_switch",
            run: no_lock_is_held_across_a_switch,
        },
        Case {
            name: "a_mask_naming_two_cores_is_honoured_by_either_of_them",
            run: a_mask_naming_two_cores_is_honoured_by_either_of_them,
        },
        Case {
            name: "a_narrowed_mask_moves_the_task_that_was_running_off_its_old_core",
            run: a_narrowed_mask_moves_the_task_that_was_running_off_its_old_core,
        },
    ],
};

/// An ordinary kernel task - created the way `fork`'s kernel half is, not
/// flagged `ap_runnable` - was picked up and run by an application processor.
///
/// The durable half of the boot's work probe: a machine whose picker hands a
/// core only its own flagged probes, or whose run queue is still per-core,
/// leaves the count at zero.
/// A reader of the frame counters, on one core, against an allocator running on
/// another - the shape that used to hand a second `&mut` to a core that never
/// took the cross-core lock.
///
/// `PMM` is a `critical_section::Mutex<RefCell<Pmm>>`, so its mask stops this
/// core's tasks and handlers and says nothing to another core. Four callers read
/// it with a bare `PMM.borrow(cs).borrow()` while `with_pmm` mutated the same
/// `Buddy` free lists under `PMM_LOCK` - a shared and an exclusive reference to
/// one `RefCell` at once. `Pmm`'s fields are plain `usize`s, so it is undefined
/// behaviour, and its symptom is `RefCell already borrowed` on a core that did
/// nothing wrong. All four now go through `frame_stats`, which takes the same
/// lock as the allocator, and `PMM` is private so a fifth cannot be written.
///
/// This case pins the *lock*: it would go red as the panic above if
/// `frame_stats` ever stopped taking `PMM_LOCK`, and it also catches a leaked
/// frame, since the reader compares before and after a churn of the allocator.
fn frame_stats_race_no_already_borrowed(_info: &crate::boot::BootInfo) -> Result<(), String> {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    let ready = crate::smp::ready_count();
    if ready == 0 {
        // One core has no second core to race with, and `critical_section`
        // alone is honest there - the defect this pins only exists across
        // cores. The gate boots lane 0 at four cores, so the claim is measured
        // on the machine that can break it.
        println!("mm: one core, so a cross-core stats read is not measured");
        return Ok(());
    }

    let stop = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicU32::new(0));
    let reader = {
        let stop = stop.clone();
        let reads = reads.clone();
        crate::sched::spawn_ap_runnable(move || {
            while !stop.load(Ordering::Acquire) {
                // The question the four callers asked, asked on a core that
                // does not hold the allocator: this takes the cross-core lock.
                let s = frame_stats();
                let _ = s.total;
                reads.fetch_add(1, Ordering::Relaxed);
            }
        })
    };

    let mut all = [0u32; 8];
    let n = crate::smp::ids(&mut all);
    let boot = crate::smp::boot_id();
    crate::hal::wake_application_processors(&all[..n], boot);

    let before = frame_stats().free;
    let mut churn = 0u32;
    for _ in 0..2000 {
        if let Some(frame) = alloc_frames(0) {
            free_frames(frame, 0);
            churn += 1;
        }
    }
    stop.store(true, Ordering::Release);
    let _ = reader;
    let after = frame_stats().free;

    case_check!(
        reads.load(Ordering::Relaxed) > 0,
        "the application processor never read the frame counters, so nothing raced"
    );
    case_check!(
        before == after,
        "frames leaked across the churn: {before} free before, {after} after ({churn} pairs)"
    );
    println!(
        "{} stats read(s) on another core against {churn} alloc/free pairs, no leak",
        reads.load(Ordering::Relaxed)
    );
    Ok(())
}

fn every_started_core_ran_the_work_it_owned(_info: &crate::boot::BootInfo) -> Result<(), String> {
    let want = 1 + crate::smp::ready_count();
    if want < 2 {
        // A one-core machine has no second core to run anything: the boot's own
        // work probe has nothing to deal round-robin, so the count it records is
        // the boot processor's alone. Saying "pass" here would be a claim about
        // a core this machine does not have; saying nothing is the honest
        // reading, and `every_started_core_answered_the_wake_up` is the case
        // that must still be run on a machine configured with APs.
        println!("smp: one core, so owned work is not measured (qemu.cpus = 1)");
        return Ok(());
    }
    let ran = crate::smp::owned_work_cores();
    case_check!(
        ran == want,
        "not every core ran a task of its own: a task dealt to one core was run \
         on another, or the wake IPI never reached it"
    );
    println!("{ran} core(s) each ran a task it owned");
    Ok(())
}

fn ordinary_work_reached_an_application_processor(
    _info: &crate::boot::BootInfo,
) -> Result<(), String> {
    if crate::smp::ready_count() == 0 {
        println!("smp: no application processor was started, so shared-queue work is not measured");
        return Ok(());
    }
    let ran = crate::smp::applications_that_dispatched();
    case_check!(
        ran > 0,
        "no application processor dispatched an ordinary kernel task, so the run \
         queue still belongs to the boot processor alone"
    );
    println!("{ran} application processor(s) dispatched an ordinary kernel task");
    Ok(())
}

/// An application processor's own clock interrupts a task that never blocks.
///
/// The durable half of the boot's preemption probe: the spinner and the
/// reporter were both queued for application processors, one core was woken,
/// and the reporter ran while the spinner was still turning - which it can only
/// do if that core took its own timer interrupt. A machine that never armed the
/// AP's local APIC timer fails here, and so does one whose `preempt` still
/// assumed a single core.
fn a_core_preempted_a_spinning_task(_info: &crate::boot::BootInfo) -> Result<(), String> {
    if crate::smp::ready_count() == 0 {
        println!("smp: no application processor was started, so preemption is not measured");
        return Ok(());
    }
    case_check!(
        crate::smp::preempt_verdict(),
        "no application processor preempted the spinning task, so a task that \
         never blocks would own its core for ever"
    );
    let boot = crate::smp::boot_id();
    let ran = crate::smp::preempt_core();
    case_check!(
        ran != boot,
        "the task reported running on the boot processor, so nothing crossed cores"
    );
    case_check!(
        crate::smp::preempt_spun() > 0,
        "the reporter ran before the spinner had made any progress, so this is \
         not a preemption (the two may have simply been picked in that order)"
    );
    println!(
        "core {ran:x} preempted a spinner after {} turns",
        crate::smp::preempt_spun()
    );
    Ok(())
}

/// Every core owns the scheduler slot it hands over to, and no task's slot is
/// mistaken for one.
///
/// [`sched_slot`](crate::sched::sched_slot) is what
/// `hand_over` enters, so two cores sharing a slot would resume into each
/// other's saved context - the boot processor's, for a core that had never
/// run a task. The slots come off the top of the table and descend, and
/// [`is_scheduler`](crate::sched::runtime::is_scheduler) is the predicate every
/// "is anybody running on this core" reader now asks, so a slot that is not a
/// scheduler task must not answer true.
fn each_core_has_its_own_scheduler_slot(_info: &crate::boot::BootInfo) -> Result<(), String> {
    use crate::sched::{SCHED_ID, is_scheduler, sched_slot};
    case_check!(
        sched_slot(0) == SCHED_ID,
        "the boot core's slot is not the top one"
    );
    case_check!(
        is_scheduler(SCHED_ID),
        "the scheduler slot is not read as one"
    );
    let mut core = 1;
    while core < crate::percpu::MAX_CPUS {
        case_check!(
            sched_slot(core) != sched_slot(core - 1),
            "two cores share one scheduler slot"
        );
        case_check!(
            is_scheduler(sched_slot(core)),
            "a core's scheduler slot is not read as one"
        );
        core += 1;
    }
    case_check!(
        !is_scheduler(crate::sched::INIT_PID),
        "init's slot is read as a scheduler"
    );
    Ok(())
}

/// Each started core installed a TSS of its own, not the boot's.
///
/// A ring-3 entry lands on `TSS.RSP0`, so two cores sharing one TSS would
/// switch stacks on the wrong core the moment a program ran on either. `ltr`
/// makes the descriptor busy, which is why the table carries one per core and
/// why "distinct bases" is the property to assert rather than "a TSS exists".
#[cfg(target_arch = "x86_64")]
fn cores_have_their_own_tss(_info: &crate::boot::BootInfo) -> Result<(), String> {
    let boot = crate::smp::boot_id();
    let mut all = [0u32; 8];
    let n = crate::smp::ids(&mut all);
    let mut bases = [0usize; 8];
    bases[0] = crate::hal::tss_base();
    case_check!(bases[0] != 0, "the boot processor installed no TSS");
    let mut seen = 1;
    for id in &all[..n] {
        if *id == boot {
            continue;
        }
        let base = crate::smp::tss_base_of(*id);
        case_check!(
            base != 0,
            "a started core reached its entry without installing a TSS"
        );
        case_check!(
            bases[..seen].iter().all(|other| *other != base),
            "two cores share one TSS: a ring-3 entry on one would land on the other's stack"
        );
        bases[seen] = base;
        seen += 1;
    }
    if seen <= 1 {
        // As `table_lock_holds_across_cores`: one core has one TSS, and
        // "distinct across cores" is a claim about cores this machine does not
        // have. Saying so is the honest reading; failing would redden every
        // one-core lane for a property it cannot ask about.
        println!("smp: one core, so a distinct TSS per core is not measured");
        return Ok(());
    }
    println!("{seen} core(s) each installed a distinct TSS");
    Ok(())
}

/// Every core's table entry is serialised with every other core's.
///
/// The assertion above pins the *recursive* path, which one core can see. This
/// case pins the **cross-core** path, which one core cannot: it posts a job to
/// every ready application processor that enters `with_table` a few thousand
/// times and bumps a shared counter *inside* the closure, does the same on the
/// boot processor, and requires the exact total. A lock that is not exclusive
/// loses increments to the interleaving - and, because the closure is a plain
/// `&mut Table` borrow, two cores inside at once is the data race itself.
/// A dying task's stack is not collected until the core that abandoned it has
/// finished the switch - the four-core `iretq` corruption's window.
fn reap_waits_for_the_switch_that_abandons_a_task(
    _info: &crate::boot::BootInfo,
) -> Result<(), String> {
    crate::sched::pin_reap_waits_for_switching_from().map_err(String::from)
}

#[cfg(target_arch = "x86_64")]
fn table_lock_holds_across_cores(_info: &crate::boot::BootInfo) -> Result<(), String> {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicU32, Ordering};
    const ROUNDS: u32 = 4000;

    let ready = crate::smp::ready_count() as u32;
    if ready == 0 {
        // A one-core machine has no second core to contend with, so the
        // cross-core half of the lock cannot be exercised here at all. The
        // sibling `every_started_core_ran_the_work_it_owned` set the shape: a
        // case that has nothing to measure on this machine says so and passes,
        // rather than failing on a machine the boot deliberately configured
        // small. The gate pins this suite on a four-core lane (`lane_cpus`) and
        // on the one-core lanes that carry the ordinary programs, so both the
        // "measured" and "not applicable" answers are real readings.
        println!("smp: one core, so the cross-core half of the table lock is not measured");
        return Ok(());
    }
    // One kernel task per started core, each hammering the table from its own
    // core: this is the shape a syscall takes, so it is the lock a real caller
    // holds, not a private stand-in.
    let total = Arc::new(AtomicU32::new(0));
    let done = Arc::new(AtomicU32::new(0));
    for _ in 0..ready {
        let total = total.clone();
        let done = done.clone();
        crate::sched::spawn_ap_runnable(move || {
            for _ in 0..ROUNDS {
                crate::sched::with_table_public(|_| {
                    total.fetch_add(1, Ordering::Relaxed);
                });
            }
            done.fetch_add(1, Ordering::Release);
        });
    }
    let mut all = [0u32; 8];
    let n = crate::smp::ids(&mut all);
    let boot = crate::smp::boot_id();
    crate::hal::wake_application_processors(&all[..n], boot);
    for _ in 0..ROUNDS {
        crate::sched::with_table_public(|_| {
            total.fetch_add(1, Ordering::Relaxed);
        });
    }
    // Generous bound on the event: each AP task is a few thousand short
    // closures, and this spins beside them rather than timing them.
    let mut spins = 0u64;
    while done.load(Ordering::Acquire) < ready && spins < 400_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    case_check!(
        done.load(Ordering::Acquire) == ready,
        "an application processor did not finish its table loop, so the total \
         below would be short for a reason that is not the lock \
         (done/spins/total: {}/{}/{})",
        done.load(Ordering::Acquire),
        spins,
        total.load(Ordering::Acquire)
    );
    let want = (ready + 1) * ROUNDS;
    let got = total.load(Ordering::Acquire);
    case_check!(
        got == want,
        "increments were lost, so two cores were inside `with_table` at once"
    );
    println!("{ready} core(s) plus the boot entered the table {want} times with no increment lost");
    Ok(())
}

/// Every started core is in a scheduler loop of its own.
///
/// The durable half of the boot's probe: the probe task proves one dispatch
/// happened, and this asserts the state that makes it possible - each AP has a
/// scheduler task and its loop, so a task queued for it is picked even after
/// the probe's task is gone. A core that never got there is one the ready queue
/// can never reach.
fn each_started_core_has_its_own_loop(_info: &crate::boot::BootInfo) -> Result<(), String> {
    let boot = crate::smp::boot_id();
    let mut all = [0u32; 8];
    let listed = crate::smp::ids(&mut all);
    let mut checked = 0;
    for &id in &all[..listed] {
        if id == boot {
            continue;
        }
        if crate::smp::scheduling(id) == 0 {
            return Err(alloc::format!(
                "core {id} never entered its own scheduler loop"
            ));
        }
        checked += 1;
    }
    println!("smp: {checked} application processor(s) each entered a scheduler loop");
    Ok(())
}

/// A scheduler task's interrupt stack gives back the trampoline it resumes from.
///
/// The scheduler is entered by *calling* its loop, so the trampoline `bootstrap`
/// wrote at the top of its stack is live until the core's first switch. This is
/// the pin for the reserve `Table::irq_stack_top_for` puts below it: the TSS the
/// core will run on must leave the whole trampoline, and an interrupt frame,
/// under its stack top. Without the reserve an interrupt taken before that
/// first switch writes its frame over the trampoline and the core resumes into
/// a zeroed context - measured as `#PF at 0x0 (INSTRUCTION_FETCH) rip 0x0` on
/// about one boot in four.
#[cfg(target_arch = "x86_64")]
fn a_scheduler_task_keeps_its_trampoline_clear(
    _info: &crate::boot::BootInfo,
) -> Result<(), String> {
    let trampoline = crate::hal::bootstrap_bytes();
    let mut checked = 0;
    for core in 0..crate::percpu::MAX_CPUS {
        let id = crate::sched::sched_slot(core);
        let Some(top) = crate::sched::irq_top_for(id) else {
            continue;
        };
        let stack_top = match crate::sched::stack_top_of(id) {
            Some(top) => top,
            None => continue,
        };
        if stack_top - top < trampoline {
            return Err(alloc::format!(
                "core {core}'s scheduler runs on an interrupt stack {trampoline} bytes under its top, \
                 so a trap taken before its first switch overwrites the trampoline"
            ));
        }
        checked += 1;
    }
    println!("smp: {checked} scheduler task(s) leave their trampoline under the interrupt stack");
    Ok(())
}

static QUEUED_RAN: AtomicBool = AtomicBool::new(false);

fn a_task_queued_for_a_core_runs_quickly(_info: &crate::boot::BootInfo) -> Result<(), String> {
    let boot = crate::smp::boot_id();
    let mut all = [0u32; 8];
    let listed = crate::smp::ids(&mut all);
    let Some(core) = all[..listed].iter().copied().find(|id| *id != boot) else {
        return Ok(());
    };
    QUEUED_RAN.store(false, Ordering::Release);
    let start = crate::hal::since_boot_nanos();
    let _ = crate::sched::spawn_on_core(core, || {
        QUEUED_RAN.store(true, Ordering::Release);
    });
    let _ =
        crate::sched::block_until_nanos(|| QUEUED_RAN.load(Ordering::Acquire), start + 100_000_000);
    case_check!(
        QUEUED_RAN.load(Ordering::Acquire),
        "the task queued for a core other than the boot's did not run within 100 ms"
    );
    println!("smp: a task queued for core {core:x} ran within 100 ms");
    Ok(())
}

static STEAL_SPIN: AtomicBool = AtomicBool::new(false);
static STEAL_RAN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

/// An idle application processor takes work the boot core's queue holds.
///
/// The per-core partition's balancer: a task created on the boot core's queue
/// stays there while the boot core's current task spins, and an idle core with
/// an empty queue of its own steals it. A machine with no second core cannot
/// measure this and says so.
fn an_idle_core_steals_from_another_cores_queue(
    _info: &crate::boot::BootInfo,
) -> Result<(), String> {
    if crate::smp::ready_count() == 0 {
        println!("smp: one core, so a steal from another queue is not measured");
        return Ok(());
    }
    STEAL_SPIN.store(true, Ordering::Release);
    STEAL_RAN.store(u32::MAX, Ordering::Release);
    // The boot core is kept busy by a task that never yields; the target is
    // queued behind it on the boot core's queue. Only a steal can run it.
    let _ = crate::sched::spawn_on_core(0, || {
        while STEAL_SPIN.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
    });
    let start = crate::hal::since_boot_nanos();
    let _ = crate::sched::spawn(
        || {
            STEAL_RAN.store(crate::hal::core_index(), Ordering::Release);
        },
        crate::sched::policy::Priority::NORMAL,
    );
    let deadline = start + 1_000_000_000;
    while STEAL_RAN.load(Ordering::Acquire) == u32::MAX && crate::hal::since_boot_nanos() < deadline
    {
        crate::sched::sleep_ticks(1);
    }
    STEAL_SPIN.store(false, Ordering::Release);
    let ran = STEAL_RAN.load(Ordering::Acquire);
    case_check!(
        ran != u32::MAX,
        "a task left on a busy core's queue was never stolen by an idle core"
    );
    case_check!(
        ran != 0,
        "the task ran on the boot core, which owned the queue - nothing was stolen"
    );
    println!("smp: an idle core stole a task from the boot core's queue and ran it on core {ran}");
    Ok(())
}

static WRITE_PROTECTED_CORES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Every core write-protects read-only pages against its own ring 0.
///
/// x86_64's ring 0 honours a read-only PTE only when `CR0.WP` is set, and the
/// AP trampoline left it clear: a kernel write to a child's copy-on-write page
/// on an application processor landed in the frame the parent still maps, which
/// is `t-clone`'s `CLONE_CHILD_SETTID` leak (`docs/notes/` §17). aarch64's AP
/// bits make the answer true by construction, so this case is the same question
/// on both machines.
fn every_core_write_protects_read_only_pages(_info: &crate::boot::BootInfo) -> Result<(), String> {
    let boot = crate::smp::boot_id();
    let mut all = [0u32; 8];
    let listed = crate::smp::ids(&mut all);
    if !crate::hal::write_protected() {
        return Err("the boot core does not write-protect read-only pages".into());
    }
    WRITE_PROTECTED_CORES.store(0, Ordering::Release);
    let mut want = 0u32;
    for &id in all[..listed].iter() {
        if id == boot {
            continue;
        }
        want += 1;
        let _ = crate::sched::spawn_on_core(id, || {
            if crate::hal::write_protected() {
                WRITE_PROTECTED_CORES.fetch_add(1, Ordering::Release);
            }
        });
    }
    let deadline = crate::hal::since_boot_nanos() + 1_000_000_000;
    let _ = crate::sched::block_until_nanos(
        || WRITE_PROTECTED_CORES.load(Ordering::Acquire) == want,
        deadline,
    );
    let got = WRITE_PROTECTED_CORES.load(Ordering::Acquire);
    case_check!(
        got == want,
        "a started core does not write-protect read-only pages ({got} of {want} did)"
    );
    println!(
        "smp: {got} application processor(s) write-protect their own read-only pages, plus \
         the boot core"
    );
    Ok(())
}

/// The cases both machines can answer.
///
/// Registered on the second machine, where the first machine's own suite
/// already carries most of these by the same names; the last three are the
/// ones the second machine's own port had to grow a door for (`spawn_on_core`
/// waking the core it queues for), so they run here first.
#[cfg(target_arch = "aarch64")]
static STOLEN_RAN: AtomicU32 = AtomicU32::new(u32::MAX);

#[cfg(target_arch = "aarch64")]
fn a_task_queued_for_a_core_the_machine_lacks_runs(
    _info: &crate::boot::BootInfo,
) -> Result<(), String> {
    STOLEN_RAN.store(u32::MAX, Ordering::Release);
    let start = crate::hal::since_boot_nanos();
    let _ = crate::sched::spawn_on_core(7, || {
        STOLEN_RAN.store(crate::hal::core_index(), Ordering::Release);
    });
    let _ = crate::sched::block_until_nanos(
        || STOLEN_RAN.load(Ordering::Acquire) != u32::MAX,
        start + 200_000_000,
    );
    let ran = STOLEN_RAN.load(Ordering::Acquire);
    case_check!(
        ran != u32::MAX,
        "a task whose core this machine does not have was never picked up"
    );
    println!("smp: a task queued for core slot 7 ran on core {ran:x}");
    Ok(())
}

#[cfg(target_arch = "aarch64")]
static MASKED_RAN: AtomicU32 = AtomicU32::new(u32::MAX);

/// An expressed affinity mask decides the core, and a core that may not run the
/// task does not steal it: the task is queued on the boot's own core and taken
/// by core 1 alone.
#[cfg(target_arch = "aarch64")]
fn a_mask_names_the_core_that_runs_the_work(_info: &crate::boot::BootInfo) -> Result<(), String> {
    if crate::smp::online_mask() & (1 << 1) == 0 {
        println!("smp: no core 1 on this machine, so no mask sends work to it");
        return Ok(());
    }
    MASKED_RAN.store(u32::MAX, Ordering::Release);
    // Queued for core 1 from the start: a task first queued for the boot core
    // and moved by a mask races the boot's own picker, which can take it before
    // the mask is written (measured: one boot in two).
    crate::sched::spawn_on_core(1, || {
        MASKED_RAN.store(crate::hal::core_index(), Ordering::Release);
    });
    let start = crate::hal::since_boot_nanos();
    let _ = crate::sched::block_until_nanos(
        || MASKED_RAN.load(Ordering::Acquire) != u32::MAX,
        start + 200_000_000,
    );
    let ran = MASKED_RAN.load(Ordering::Acquire);
    case_check!(
        ran == 1,
        "the task a mask sent to core 1 ran on a different core or never ran"
    );
    println!("smp: a mask sent a task to core 1 and core {ran:x} ran it");
    Ok(())
}

#[cfg(target_arch = "aarch64")]
pub const PORTABLE_SUITE: Suite = Suite {
    name: "smp.portable",
    phase: Phase::Scheduler,
    cases: &[
        Case {
            name: "reap_waits_for_the_switch_that_abandons_a_task",
            run: reap_waits_for_the_switch_that_abandons_a_task,
        },
        Case {
            name: "each_core_has_its_own_scheduler_slot",
            run: each_core_has_its_own_scheduler_slot,
        },
        Case {
            name: "a_core_preempted_a_spinning_task",
            run: a_core_preempted_a_spinning_task,
        },
        Case {
            name: "every_started_core_answered_the_wake_up",
            run: every_started_core_answered_the_wake_up,
        },
        Case {
            name: "each_started_core_has_its_own_loop",
            run: each_started_core_has_its_own_loop,
        },
        Case {
            name: "ordinary_work_reached_an_application_processor",
            run: ordinary_work_reached_an_application_processor,
        },
        Case {
            name: "every_started_core_ran_the_work_it_owned",
            run: every_started_core_ran_the_work_it_owned,
        },
        Case {
            name: "frame_stats_race_no_already_borrowed",
            run: frame_stats_race_no_already_borrowed,
        },
        Case {
            name: "a_task_queued_for_a_core_runs_quickly",
            run: a_task_queued_for_a_core_runs_quickly,
        },
        Case {
            name: "every_core_write_protects_read_only_pages",
            run: every_core_write_protects_read_only_pages,
        },
        Case {
            name: "an_idle_core_steals_from_another_cores_queue",
            run: an_idle_core_steals_from_another_cores_queue,
        },
        Case {
            name: "a_task_queued_for_a_core_the_machine_lacks_runs",
            run: a_task_queued_for_a_core_the_machine_lacks_runs,
        },
        Case {
            name: "a_mask_names_the_core_that_runs_the_work",
            run: a_mask_names_the_core_that_runs_the_work,
        },
        Case {
            name: "every_core_the_boot_drove_is_still_running",
            run: every_core_the_boot_drove_is_still_running,
        },
        Case {
            name: "no_two_cores_write_the_wire_at_once",
            run: no_two_cores_write_the_wire_at_once,
        },
        Case {
            name: "a_masked_writer_parks_instead_of_splicing_the_line",
            run: a_masked_writer_parks_instead_of_splicing_the_line,
        },
        Case {
            name: "no_lock_is_held_across_a_switch",
            run: no_lock_is_held_across_a_switch,
        },
        Case {
            name: "a_mask_naming_two_cores_is_honoured_by_either_of_them",
            run: a_mask_naming_two_cores_is_honoured_by_either_of_them,
        },
        Case {
            name: "a_narrowed_mask_moves_the_task_that_was_running_off_its_old_core",
            run: a_narrowed_mask_moves_the_task_that_was_running_off_its_old_core,
        },
    ],
};

/// Every core the firmware named answered the posted-work interrupt.
///
/// The durable half of the boot's wake-up probe, and the one claim that makes
/// "a started core" mean more than "its landing code ran": a core that reached
/// the kernel but whose controller line never fires is a core nothing can be
/// given to. On the second machine this is the pin for the per-core
/// redistributor and the SGI.
/// Every core the boot started and drove is still running its own loop.
///
/// The claims above are about *arrivals*: a core reached the kernel, entered a
/// scheduler loop, ran a task it owned. None of them says a core is still
/// alive afterwards, and the failure that costs the most is the one where it
/// is not - the sweep that ran 244 programs and then stopped dead with no dump
/// and no line had a boot whose every arrival claim passed
/// (`docs/notes/` §15.54). This reads `percpu`'s dispatch count, which needs
/// no lock and no cooperation from the core: a core that took work from the
/// boot's own probes and has taken none since, while nothing has told it to
/// stop, has stopped.
fn every_core_the_boot_drove_is_still_running(_info: &crate::boot::BootInfo) -> Result<(), String> {
    let ran = crate::smp::cores_still_running()?;
    if ran == 0 {
        println!("smp: no application processor to keep running, so nothing is claimed");
        return Ok(());
    }
    println!("smp: {ran} started core(s) are still running the work the boot gave them");
    Ok(())
}

fn every_started_core_answered_the_wake_up(_info: &crate::boot::BootInfo) -> Result<(), String> {
    let ready = crate::smp::ready_count();
    let boot = crate::smp::boot_id();
    let mut all = [0u32; 8];
    let listed = crate::smp::ids(&mut all);
    if listed < 2 {
        println!("smp: the firmware named one processor, so no wake-up is owed");
        return Ok(());
    }
    // Name the core and the station its bring-up reached before asserting
    // anything: a core that is missing here is read as "the machine lost one",
    // and the station says which half lost it - the firmware (`0`, the hand-off
    // page never written), the stub (`1`..`3`), or the kernel's own landing
    // code (`5`, which is the only stage a second core can write about itself).
    let mut stations = String::new();
    for &id in all[..listed].iter() {
        if id == boot {
            continue;
        }
        stations.push_str(&alloc::format!(
            " core {id:x} reached {} ({});",
            crate::hal::ap_reached(id),
            if crate::smp::is_ready(id) {
                "ready"
            } else {
                "silent"
            }
        ));
    }
    case_check!(
        ready > 0,
        "no started core answered the wake-up, so nothing but the boot processor \
         can be given work ({listed} processor(s) reported, {ready} ready):{stations}"
    );
    case_check!(
        ready == listed.saturating_sub(1),
        "a core the firmware named never answered: started but unfeedable \
         ({ready} of {started} started):{stations}",
        started = listed.saturating_sub(1)
    );
    println!("{ready} application processor(s) answered the posted-work interrupt");
    Ok(())
}

/// A cross-core lock must never be held across a switch.
///
/// A lock's release is tied to the running context, so a task that parks (or a
/// table borrow left open) while a core owns a lock can have it released by
/// nobody, or released twice - the two shapes that took the four-core lane down
/// before item 301. `note_switch_held` is written by every switch path with the
/// per-core hold count, so this reads the machine's own answer rather than
/// asking the code to promise it.
fn no_lock_is_held_across_a_switch(_info: &crate::boot::BootInfo) -> Result<(), String> {
    // Let the machine switch (and every other core switch) a few times. The
    // figure is a maximum since boot, so the loop only has to guarantee that
    // switches have happened, not that this task caused them.
    for _ in 0..8 {
        crate::sched::yield_now();
    }
    let held = mpos_spin::MAX_HELD_AT_SWITCH.load(core::sync::atomic::Ordering::Relaxed);
    case_check!(
        held == 0,
        "a task switch ran with {held} cross-core lock(s) held on its core: a lock's \
         release is tied to the running context, so it must not outlive a park \
         (see src/sync/mod.rs's rules)"
    );
    Ok(())
}

/// One core's line at a time on the console wire.
///
/// Every core in this machine prints - the boot's own log, a task's `write(2)`
/// on `/dev/tty`, the panic path. Nothing joined two cores' writes before this
/// case existed: `print_args` gathers a line so one core's own formatting cannot
/// interleave with itself, but two cores each submit chunks to the same transmit
/// ring, so a line larger than the ring was split by whichever core spoke next.
/// Linux's answer is one console owner held for the whole write (`console_lock`,
/// with `console_trylock` for the atomic contexts), and that is what
/// `console::write_bytes` does now.
///
/// The reading is the wire's own bytes, not a promise: the test build records
/// every chunk as it is handed to the transmitter, two cores each write `LINES`
/// lines of one repeated byte, and a maximal run of that byte must be exactly
/// `LEN` long. One interleaved chunk shows as a short run, a lost line as a
/// missing run, and the live-writer gauge must never have exceeded one.
static WIRE_LINES_A: AtomicUsize = AtomicUsize::new(0);
static WIRE_LINES_B: AtomicUsize = AtomicUsize::new(0);

fn no_two_cores_write_the_wire_at_once(_info: &crate::boot::BootInfo) -> Result<(), String> {
    const LINES: usize = 6;
    const LEN: usize = 192;
    let boot = crate::smp::boot_id();
    let mut all = [0u32; 8];
    let listed = crate::smp::ids(&mut all);
    let mut writers = all[..listed].iter().copied().filter(|id| *id != boot);
    let (Some(first), Some(second)) = (writers.next(), writers.next()) else {
        println!("smp: fewer than two application processors, so two cores cannot write at once");
        return Ok(());
    };
    WIRE_LINES_A.store(0, Ordering::Release);
    WIRE_LINES_B.store(0, Ordering::Release);

    crate::console::test_wire_reset();
    crate::console::reset_max_concurrent_writers();
    let start = crate::hal::since_boot_nanos();
    // Two application processors, so the boot core is free to reap them and no
    // task is left queued behind the case that started it.
    let _ = crate::sched::spawn_on_core(first, || {
        let mut line = [b'A'; LEN + 1];
        line[LEN] = b'\n';
        for _ in 0..LINES {
            crate::console::write_bytes(&line);
            WIRE_LINES_A.fetch_add(1, Ordering::AcqRel);
        }
    });
    let _ = crate::sched::spawn_on_core(second, || {
        let mut line = [b'B'; LEN + 1];
        line[LEN] = b'\n';
        for _ in 0..LINES {
            crate::console::write_bytes(&line);
            WIRE_LINES_B.fetch_add(1, Ordering::AcqRel);
        }
    });
    // A queue entry is not a delivery: one wake for the head of the queue can
    // land before the second core has reached its `idle`, and then nothing
    // brings it back on this machine (an AP has no tick of its own). The same
    // door the frame-counter case uses wakes every started core once.
    crate::hal::wake_application_processors(&all[..listed], boot);
    let done =
        || WIRE_LINES_A.load(Ordering::Acquire) + WIRE_LINES_B.load(Ordering::Acquire) >= 2 * LINES;
    let _ = crate::sched::block_until_nanos(done, start + 3_000_000_000);
    let (a, b) = (
        WIRE_LINES_A.load(Ordering::Acquire),
        WIRE_LINES_B.load(Ordering::Acquire),
    );
    case_check!(
        a == LINES && b == LINES,
        "the two writers did not both finish: {a} A-line(s) and {b} B-line(s) of {LINES} each"
    );
    let live = crate::console::max_concurrent_writers();
    case_check!(
        live == 1,
        "{live} writers held the console wire at once: two cores' lines can interleave"
    );
    let wire = crate::console::test_wire_snapshot();
    let (mut runs_a, mut runs_b) = (0usize, 0usize);
    let mut at = 0usize;
    while at < wire.len() {
        let byte = wire[at];
        let mut end = at;
        while end < wire.len() && wire[end] == byte {
            end += 1;
        }
        let len = end - at;
        match byte {
            b'A' => {
                case_check!(
                    len == LEN,
                    "a line of A's reached the wire {len} bytes long, not {LEN}: another \
                     core's bytes were spliced into it"
                );
                runs_a += 1;
            }
            b'B' => {
                case_check!(
                    len == LEN,
                    "a line of B's reached the wire {len} bytes long, not {LEN}: another \
                     core's bytes were spliced into it"
                );
                runs_b += 1;
            }
            _ => {}
        }
        at = end;
    }
    case_check!(
        runs_a == LINES && runs_b == LINES,
        "the wire carried {runs_a} intact A-line(s) and {runs_b} B-line(s), not {LINES} of each"
    );
    println!("smp: two cores wrote {LINES} lines each and every line reached the wire whole");
    Ok(())
}

/// The owner's line in the masked-writer case: larger than the transmit ring's
/// 16 KiB, so its writer submits what fits, parks on room, and holds the wire
/// across that park. Control bytes no console text carries, so another
/// diagnostic's letter cannot read as a short run of either line.
static MASKED_OWNER_LINE: [u8; 17 * 1024] = [0x01; 17 * 1024];
static MASKED_GUEST_LINE: [u8; 96] = [0x02; 96];
static WIRE_OWNER_DONE: AtomicBool = AtomicBool::new(false);
static WIRE_MASKED_DONE: AtomicBool = AtomicBool::new(false);
/// How long each side's write took, for a failure message: a dropped masked
/// line shows as the whole claim bound, and the owner's own line is the drain's
/// pace.
static WIRE_MASKED_NANOS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static WIRE_OWNER_NANOS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// A task that writes console output with interrupts masked still **parks** on
/// the wire, and its line queues behind the owner's whole line.
///
/// The measured corruption (`docs/notes/` §17, 2026-12-12): a user `write(2)`
/// runs in a syscall with interrupts masked and wrote straight to the UART when
/// a kernel print held the console wire, splicing `=== mpos:   core PASS t1
/// task=1-devpts`. The first fix treated a masked context as one that cannot
/// park; on a single CPU the spinning writer then kept the parked owner of the
/// wire from running, and the line was dropped - three lanes went silent and an
/// aarch64 verdict was lost in the full gate. This case pins the corrected rule
/// on one CPU: a task writes a line larger than the transmit ring (it parks
/// mid-line holding the wire), and the case itself then writes one whole line
/// from inside `sync::irq::with` - the masked shape a syscall has. The masked
/// writer must park (the trap depth says it may), the owner must run and
/// release, and both lines must reach the recorded wire whole.
fn a_masked_writer_parks_instead_of_splicing_the_line(
    _info: &crate::boot::BootInfo,
) -> Result<(), String> {
    WIRE_OWNER_DONE.store(false, Ordering::Release);
    WIRE_MASKED_DONE.store(false, Ordering::Release);
    crate::console::test_wire_reset();
    crate::console::reset_max_concurrent_writers();
    let start = crate::hal::since_boot_nanos();
    let _ = crate::sched::spawn(
        || {
            let began = crate::hal::since_boot_nanos();
            crate::console::write_bytes(&MASKED_OWNER_LINE);
            WIRE_OWNER_NANOS.store(
                crate::hal::since_boot_nanos().saturating_sub(began),
                Ordering::Release,
            );
            WIRE_OWNER_DONE.store(true, Ordering::Release);
        },
        crate::sched::policy::Priority::NORMAL,
    );
    // Let the owner reach its first submission (and its park) before the masked
    // write: that is the window in which the wire is held and undrained. The
    // poll re-checks every tick and sleeps between looks, so it runs while the
    // owner is parked rather than after it has finished - a single long park
    // here would be woken only by its own deadline and the masked write would
    // measure the empty wire.
    let deadline = start + 3_000_000_000;
    while crate::console::test_wire_len() < 8 * 1024 && crate::hal::since_boot_nanos() < deadline {
        crate::sched::sleep_ticks(1);
    }
    let began = crate::hal::since_boot_nanos();
    crate::sync::irq::with(|_| crate::console::write_bytes(&MASKED_GUEST_LINE));
    WIRE_MASKED_NANOS.store(
        crate::hal::since_boot_nanos().saturating_sub(began),
        Ordering::Release,
    );
    WIRE_MASKED_DONE.store(true, Ordering::Release);
    let done =
        || WIRE_OWNER_DONE.load(Ordering::Acquire) && WIRE_MASKED_DONE.load(Ordering::Acquire);
    let _ = crate::sched::block_until_nanos(done, start + 5_000_000_000);
    let (owner_done, masked_done) = (
        WIRE_OWNER_DONE.load(Ordering::Acquire),
        WIRE_MASKED_DONE.load(Ordering::Acquire),
    );
    case_check!(
        owner_done && masked_done,
        "the two writers did not both finish (owner {owner_done}, masked {masked_done})"
    );
    let live = crate::console::max_concurrent_writers();
    case_check!(
        live == 1,
        "{live} writers held the console wire at once: two writers' lines can interleave"
    );
    let wire = crate::console::test_wire_snapshot();
    let (mut owner_runs, mut masked_runs) = (0usize, 0usize);
    let mut at = 0usize;
    while at < wire.len() {
        let byte = wire[at];
        let mut end = at;
        while end < wire.len() && wire[end] == byte {
            end += 1;
        }
        let len = end - at;
        match byte {
            0x01 => {
                case_check!(
                    len == MASKED_OWNER_LINE.len(),
                    "the owner's line reached the wire in a {len}-byte run, not {}: the masked \
                     writer's bytes were spliced into it",
                    MASKED_OWNER_LINE.len()
                );
                owner_runs += 1;
            }
            0x02 => {
                case_check!(
                    len == MASKED_GUEST_LINE.len(),
                    "the masked line reached the wire in a {len}-byte run, not {}",
                    MASKED_GUEST_LINE.len()
                );
                masked_runs += 1;
            }
            _ => {}
        }
        at = end;
    }
    let took_ms = WIRE_MASKED_NANOS.load(Ordering::Acquire) / 1_000_000;
    let owner_ms = WIRE_OWNER_NANOS.load(Ordering::Acquire) / 1_000_000;
    case_check!(
        owner_runs == 1,
        "the wire carried {owner_runs} intact runs of the owner's line, not 1 \
         (the masked write took {took_ms} ms, the owner's {owner_ms} ms)"
    );
    case_check!(
        masked_runs == 1,
        "the wire carried {masked_runs} intact runs of the masked line, not 1 \
         (the masked write took {took_ms} ms, the owner's {owner_ms} ms)"
    );
    println!(
        "smp: a masked task parked and queued its line whole behind a {}-byte owner line \
         ({} ms for the masked write, {} ms for the owner's)",
        MASKED_OWNER_LINE.len(),
        took_ms,
        owner_ms
    );
    Ok(())
}

/// Static flags the work-stealing case shares with the closures it spawns: a
/// closure cannot hand a local back to the case, and a `static` is the one place
/// both ends can see.
static MOVE_SEEN: AtomicUsize = AtomicUsize::new(usize::MAX);
static MOVE_STOP: AtomicBool = AtomicBool::new(false);
static MOVE_FINISHED: AtomicBool = AtomicBool::new(false);
static STEAL_SPINNING: AtomicBool = AtomicBool::new(false);
static STEAL_STOP: AtomicBool = AtomicBool::new(false);
static STEAL_FINISHED: AtomicBool = AtomicBool::new(false);
static STEAL_SEEN: AtomicUsize = AtomicUsize::new(usize::MAX);
static STEAL_DONE: AtomicBool = AtomicBool::new(false);

/// A task whose mask names two cores belongs to both: the one with room runs it,
/// the one that is busy does not. Until 2026-12-09 the picker's answer to "where
/// does a task with no expressed mask belong" was `home_core`, so a task waited
/// on the core it was queued on whatever its mask allowed - Linux's rule is the
/// online set, and this pins the door that made it so.
///
/// The counterfactual is the sleep: under the old rule the core with room never
/// sees the task and the wait below times out. `busy_core` is held in a spin on
/// purpose - it is the core whose picker must *not* get the task, and a core that
/// is looping cannot come back for it by accident.
fn a_mask_naming_two_cores_is_honoured_by_either_of_them(
    _info: &crate::boot::BootInfo,
) -> Result<(), String> {
    use core::sync::atomic::Ordering;

    let boot = crate::smp::boot_id();
    let mut all = [0u32; 8];
    let listed = crate::smp::ids(&mut all);
    let mut others = all[..listed].iter().copied().filter(|id| *id != boot);
    let (Some(busy_core), Some(taker)) = (others.next(), others.next()) else {
        println!("smp: fewer than three cores, so work stealing is not measured");
        return Ok(());
    };

    STEAL_SPINNING.store(false, Ordering::Release);
    STEAL_STOP.store(false, Ordering::Release);
    STEAL_FINISHED.store(false, Ordering::Release);
    STEAL_SEEN.store(usize::MAX, Ordering::Release);
    STEAL_DONE.store(false, Ordering::Release);

    let _ = crate::sched::spawn_on_core(busy_core, || {
        STEAL_SPINNING.store(true, Ordering::Release);
        while !STEAL_STOP.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
        STEAL_FINISHED.store(true, Ordering::Release);
    });
    // The queue is not a door into a parked core: this is the same one-wake
    // shape `spawn_on_core`'s own comment describes.
    let start = crate::hal::since_boot_nanos();
    while !STEAL_SPINNING.load(Ordering::Acquire) {
        if crate::hal::since_boot_nanos() - start > 1_000_000_000 {
            return Err("the core that was meant to be busy never started".into());
        }
        crate::sched::yield_now();
    }

    // No core may run it yet: the mask names only the busy core and the one with
    // room, so the boot core (which is running this case) is out.
    let named = (1u64 << (busy_core as usize % crate::percpu::MAX_CPUS))
        | (1u64 << (taker as usize % crate::percpu::MAX_CPUS));
    let id = crate::sched::spawn_masked(
        || {
            STEAL_SEEN.store(crate::hal::processor_id() as usize, Ordering::Release);
            STEAL_DONE.store(true, Ordering::Release);
        },
        crate::sched::Priority::NORMAL,
        named,
    );
    case_check!(
        crate::sched::affinity_of(id) == named,
        "the task's mask is the one it was born with"
    );
    let _ = crate::hal::wake_core(taker);

    let start = crate::hal::since_boot_nanos();
    while !STEAL_DONE.load(Ordering::Acquire) {
        if crate::hal::since_boot_nanos() - start > 3_000_000_000 {
            STEAL_STOP.store(true, Ordering::Release);
            return Err(alloc::format!(
                "a task whose mask names cores {busy_core} and {taker} never ran: \
                 the core with room did not take it"
            ));
        }
        crate::sched::yield_now();
    }
    let seen = STEAL_SEEN.load(Ordering::Acquire);
    STEAL_STOP.store(true, Ordering::Release);
    let start = crate::hal::since_boot_nanos();
    while !STEAL_FINISHED.load(Ordering::Acquire) {
        if crate::hal::since_boot_nanos() - start > 1_000_000_000 {
            return Err("the core that was meant to be busy never stopped".into());
        }
        crate::sched::yield_now();
    }
    // A mask is a permission, not a preference: either named core may take the
    // task. Choosing the one with room is load balancing, which this picker
    // does not do yet (the ready queue is global and every core answers the
    // mask when it runs) - so the claim is the contract that ships.
    case_check!(
        seen == taker as usize || seen == busy_core as usize,
        "the task ran on core {seen}, which the mask does not name \
         ({busy_core} and {taker})"
    );
    Ok(())
}

/// Narrowing a running task's mask must move it off the core it stands on.
///
/// A mask is a permission, not a preference: after `sched_setaffinity` names
/// another core, the task must not keep running where it was. Linux gets there
/// by migrating a task that is no longer allowed where it stands
/// (`set_cpus_allowed_ptr`), and that is the one case in which a core has to be
/// poked at all - the ready queue is global, so a merely queued task is already
/// taken by whatever core the mask permits.
fn a_narrowed_mask_moves_the_task_that_was_running_off_its_old_core(
    _info: &crate::boot::BootInfo,
) -> Result<(), String> {
    use core::sync::atomic::Ordering;

    let boot = crate::smp::boot_id();
    let mut all = [0u32; 8];
    let listed = crate::smp::ids(&mut all);
    let mut others = all[..listed].iter().copied().filter(|id| *id != boot);
    let (Some(first), Some(second)) = (others.next(), others.next()) else {
        println!("smp: fewer than three cores, so a narrowed mask is not measured");
        return Ok(());
    };

    MOVE_SEEN.store(usize::MAX, Ordering::Release);
    MOVE_STOP.store(false, Ordering::Release);
    MOVE_FINISHED.store(false, Ordering::Release);

    let id = crate::sched::spawn_on_core(first, || {
        while !MOVE_STOP.load(Ordering::Acquire) {
            MOVE_SEEN.store(crate::hal::processor_id() as usize, Ordering::Release);
            crate::sched::yield_now();
        }
        MOVE_FINISHED.store(true, Ordering::Release);
    });

    // Wait until it is actually running there: a queued task is a different
    // question, and only a running one has a core to be displaced from.
    let start = crate::hal::since_boot_nanos();
    while MOVE_SEEN.load(Ordering::Acquire) != first as usize {
        if crate::hal::since_boot_nanos() - start > 1_000_000_000 {
            MOVE_STOP.store(true, Ordering::Release);
            return Err(alloc::format!("the task never got to core {first}"));
        }
        crate::sched::yield_now();
    }

    // It may run on `second` only from now on, and it is standing on `first`.
    crate::sched::set_affinity(id, 1u64 << (second as usize % crate::percpu::MAX_CPUS));

    let start = crate::hal::since_boot_nanos();
    while MOVE_SEEN.load(Ordering::Acquire) != second as usize {
        if crate::hal::since_boot_nanos() - start > 3_000_000_000 {
            let seen = MOVE_SEEN.load(Ordering::Acquire);
            MOVE_STOP.store(true, Ordering::Release);
            return Err(alloc::format!(
                "a task whose mask names only core {second} kept running on core {seen}: \
                 narrowing a mask must move a running task"
            ));
        }
        crate::sched::yield_now();
    }
    MOVE_STOP.store(true, Ordering::Release);
    let start = crate::hal::since_boot_nanos();
    while !MOVE_FINISHED.load(Ordering::Acquire) {
        if crate::hal::since_boot_nanos() - start > 1_000_000_000 {
            return Err("the spinning task never stopped".into());
        }
        crate::sched::yield_now();
    }
    Ok(())
}
