//! The `smp` suite: the cross-core half of the scheduler's table lock.
//!
//! A sibling of `smp` rather than a child (a whole file, not `smp.rs`'s
//! directory) so the `sched` module does not grow an edge to `smp`: the case
//! below needs both, and the module graph's mutual pairs are ratcheted.
//!
//! x86_64 only: the case posts to application processors, and an aarch64 boot
//! has none until PSCI start lands, so there it would be vacuous rather than
//! evidence.

use alloc::string::String;

use crate::case_check;
use crate::kunit::{Case, Phase, Suite};
use crate::println;

/// The suite this module contributes to the boot's self-tests.
pub const SUITE: Suite = Suite {
    name: "smp",
    phase: Phase::Scheduler,
    cases: &[
        Case {
            name: "table_lock_holds_across_cores",
            run: table_lock_holds_across_cores,
        },
        Case {
            name: "cores_have_their_own_tss",
            run: cores_have_their_own_tss,
        },
    ],
};

/// Each started core installed a TSS of its own, not the boot's.
///
/// A ring-3 entry lands on `TSS.RSP0`, so two cores sharing one TSS would
/// switch stacks on the wrong core the moment a program ran on either. `ltr`
/// makes the descriptor busy, which is why the table carries one per core and
/// why "distinct bases" is the property to assert rather than "a TSS exists".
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
    case_check!(
        seen > 1,
        "no application processor is running, so the case is vacuous"
    );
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
fn table_lock_holds_across_cores(_info: &crate::boot::BootInfo) -> Result<(), String> {
    use core::sync::atomic::{AtomicU32, Ordering};
    static DONE: AtomicU32 = AtomicU32::new(0);
    static TOTAL: AtomicU32 = AtomicU32::new(0);
    const ROUNDS: u32 = 4000;

    fn stress_job() {
        for _ in 0..ROUNDS {
            crate::sched::with_table_public(|_| {
                TOTAL.fetch_add(1, Ordering::Relaxed);
            });
        }
        DONE.fetch_add(1, Ordering::Release);
    }

    let ready = crate::smp::ready_count();
    case_check!(
        ready > 0,
        "no application processor is ready, so the cross-core half of the lock \
         was never exercised (this case is vacuous on a single core)"
    );
    DONE.store(0, Ordering::Relaxed);
    TOTAL.store(0, Ordering::Relaxed);
    let mut all = [0u32; 8];
    let n = crate::smp::ids(&mut all);
    let boot = crate::smp::boot_id();
    let mut posted = 0;
    for id in &all[..n] {
        if *id != boot && crate::smp::pcpu_block(*id) != usize::MAX {
            crate::smp::post_job(*id, stress_job);
            posted += 1;
        }
    }
    crate::smp::wake_all();
    for _ in 0..ROUNDS {
        crate::sched::with_table_public(|_| {
            TOTAL.fetch_add(1, Ordering::Relaxed);
        });
    }
    // Generous bound on the event: the jobs are a few thousand short closures.
    let mut spins = 0u64;
    while DONE.load(Ordering::Acquire) < posted && spins < 400_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    let done = DONE.load(Ordering::Acquire);
    case_check!(
        done == posted,
        "an application processor did not finish its table loop, so the total \
         below would be short for a reason that is not the lock"
    );
    let want = (posted + 1) * ROUNDS;
    let got = TOTAL.load(Ordering::Acquire);
    case_check!(
        got == want,
        "increments were lost, so two cores were inside `with_table` at once"
    );
    println!(
        "{posted} core(s) plus the boot entered the table {want} times with no increment lost"
    );
    Ok(())
}
