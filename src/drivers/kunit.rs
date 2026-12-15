//! The block layer's boot self-test: what a device read costs the rest of the
//! machine, in the machine's own units.
//!
//! §10.5's last row is "interrupt-driven completions": while a device works, the
//! driver holds its port inside `crate::sync::irq::with` and the crate spins on
//! the used ring, so **nothing else on the machine runs and no timer fires while
//! it does**. §7.3 records that as the reason an AHCI wait had to be a *count* of
//! register reads rather than a tick deadline, and §10.6 measured the same shape
//! for the serial's transmit ("~5 ms of machine-wide stall") before giving it a
//! ring the device interrupts.
//!
//! What the row was missing was a magnitude, and measuring it took three
//! corrections - each of them a fact about the instrument rather than about the
//! machine, and each written down here because they are what makes the numbers
//! below mean what they say:
//!
//! * **A masked window defers ticks rather than losing them.** The PIT is
//!   periodic, so however many periods a mask spans, **one** interrupt is
//!   delivered when it ends. The first draft read 4 MiB pieces (0.75 ms each) and
//!   measured a perfect `3/3`: no piece ever spanned a period. So the window is
//!   one call, as wide as a single allocation can be, and the count only moves
//!   past the *second* period a mask spans - `m` periods masked cost `m - 1`
//!   ticks.
//! * **The call is not all mask.** A virtio transport proves the buffer reachable
//!   before it starts the device (`super::virtio::device_reaches`, which walks
//!   the buffer's pages) and that walk is guest CPU work *outside* the mask. This
//!   case times the same walk over the same buffer and predicts from the
//!   remainder, which is what keeps the claim about the device instead of about
//!   the walk.
//! * **The two machines' clocks do not answer the same question.** The x86_64
//!   counter is a pure *interrupt* count (`TICKS.fetch_add` in `tick`), so a mask
//!   is visible in it; the aarch64 counter **catches up** (its `tick` adds the
//!   periods the timer's own counter says have passed) so a mask cannot be seen
//!   there at all - measured: `10/10` across a 40 ms mask. That is the machine's
//!   fact rather than a defect of either, and it is why the loss is asserted where
//!   it can be observed and *reported* where it cannot.
//!
//! **Why here and not in a `t-` program.** A userland window around a block read
//! measures mostly the work *around* the device call - the devfs block window's
//! allocation and zeroing, the copy out to the caller's buffer - and those parts
//! are preemptible, so a sibling task runs during them. On a 32 MiB raw read that
//! is 30-50 % of the window, the same order as the freeze itself, and a window
//! that has to beat its own confounds by a factor is not a pin. The kernel sees
//! the two quantities separately: wall time from the TSC, ticks from the handler.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::boot::BootInfo;
use crate::case_check;
use crate::kunit::{Case, Phase, Suite};
use crate::println;

/// The suite this module contributes to the boot's self-tests.
pub const SUITE: Suite = Suite {
    name: "block",
    // `Scheduler`, not `Arch`: the claim below is about the *parked* wait, and
    // the driver can only park once the scheduler has adopted the boot context
    // (`virtio::blk::parks`). At `Arch` a 64 MiB read is the driver's
    // synchronous call by construction - masked for the device's whole latency -
    // so judging the mask there measures the host's disk speed, not the kernel
    // (2026-12-03: the same build read it in 12 ms on a warm host and 53 ms on a
    // cold one, and only the cold reading reddened the gate).
    phase: Phase::Scheduler,
    cases: &[Case {
        name: "what_a_read_costs_the_clock",
        run: what_a_read_costs_the_clock,
    }],
};

/// The drain's suite, beside [`SUITE`] at the scheduler's phase: its cases claim
/// the block mailbox and park, which needs the scheduler to have adopted the
/// boot context.
pub const DRAIN_SUITE: Suite = Suite {
    name: "blk-drain",
    phase: Phase::Scheduler,
    cases: &[
        Case {
            name: "a_ring_entry_nobody_retires_is_drained_by_the_next_reader",
            run: a_ring_entry_nobody_retires_is_drained_by_the_next_reader,
        },
        Case {
            name: "a_transfer_is_counted_when_it_is_submitted_and_when_it_is_retired",
            run: a_transfer_is_counted_when_it_is_submitted_and_when_it_is_retired,
        },
        Case {
            name: "a_flush_beside_a_read_keeps_the_ring_clean",
            run: a_flush_beside_a_read_keeps_the_ring_clean,
        },
    ],
};

/// A device read moves the submit/retire pair, and nothing is retired that was
/// never submitted.
///
/// R.9's remaining shape is a transfer "submitted and never retired", and the
/// heartbeat now prints the pair (`sched::task::note_blk_counts`). A counter
/// that no device call moves would say "no submits" during a stall whether or
/// not a transfer was in flight, so the pin is the movement itself, read across
/// one ordinary read: the submit rises, the retire rises, and the retire never
/// overtakes the submit. Both transports count through the same two functions,
/// so one case covers the machine it runs on.
fn a_transfer_is_counted_when_it_is_submitted_and_when_it_is_retired(
    _info: &BootInfo,
) -> Result<(), String> {
    let Some(dev) = super::virtio::selftest_device() else {
        return Err(String::from(
            "no virtio-blk instance was recorded for the suite",
        ));
    };
    let (submits, retires) = super::virtio::blk_counts();
    let mut buf = vec![0u8; 512];
    dev.read_at(512, &mut buf);
    let (submits_after, retires_after) = super::virtio::blk_counts();
    println!("count: submits {submits} -> {submits_after}, retires {retires} -> {retires_after}");
    case_check!(
        submits_after > submits,
        "the submits counter did not move across a device read"
    );
    case_check!(
        retires_after > retires,
        "the retires counter did not move across a device read"
    );
    case_check!(
        retires_after <= submits_after,
        "the device retired a request that was never submitted"
    );
    Ok(())
}

/// A completed ring entry whose submitter has gone must not wedge the device.
///
/// The wire named this one: `blk stall: me=10 token=1 peek=Some(0)` - a task
/// abandoned a transfer (claim given back by the holder-exited reclaim, ring
/// entry never popped), and every later transfer then waited for its own token
/// to reach a head that answered the abandoned one forever. The desktop boot's
/// udev stall, 2026-10-26. The drain (`drivers::virtio::drain_abandoned`) is
/// the fix: the next claimant pops the ownerless head before submitting.
///
/// The counterfactual is direct. The suite submits a real read through the
/// driver's own path and **stops before retiring it** - the mailbox released
/// the way a death mid-transfer leaves it, the entry completed and unpopped -
/// and then reads again through the ordinary [`BlockDev`] door. Without the
/// drain the second read's wait never sees its token and its retire spins
/// behind the abandoned head forever, which the gate reads as a hang; with it
/// the drain's line is on the wire and the read completes.
fn a_ring_entry_nobody_retires_is_drained_by_the_next_reader(
    _info: &BootInfo,
) -> Result<(), String> {
    let Some(dev) = super::virtio::selftest_device() else {
        return Err(String::from(
            "no virtio-blk instance was recorded for the suite",
        ));
    };
    // The control: the ordinary door answers block 1, and a second asking of
    // the same block answers the same bytes. This is the answer the wedge
    // must not change. (`read_at` is the trait's byte-offset door; block 1 is
    // byte 512.)
    const BLOCK1: u64 = 512;
    let mut first = vec![0u8; 512];
    dev.read_at(BLOCK1, &mut first);
    let mut control = vec![0u8; 512];
    dev.read_at(BLOCK1, &mut control);
    case_check!(
        first == control,
        "two plain reads of block 1 disagreed before anything was abandoned"
    );

    // The wedge: submit at the crate's level and stop there.
    let mut junk = vec![0u8; 512];
    let Some(token) = dev.selftest_submit_and_abandon(1, &mut junk) else {
        return Err(String::from(
            "the abandoned submission never completed - the device did not answer it",
        ));
    };
    println!("drain: abandoned token {token} at the ring's head");

    // The claim under test: the next reader completes despite the head, and
    // lands the same bytes a clean read answered.
    let mut after = vec![0u8; 512];
    dev.read_at(BLOCK1, &mut after);
    case_check!(
        after == first,
        "the read after an abandoned entry returned different bytes than the control read"
    );
    println!("drain: the next reader completed past the abandoned head");
    Ok(())
}

/// A `flush` beside a parked read must not touch the used ring the read is
/// waiting on.
///
/// `BlockDev::flush` used to call the crate's synchronous `flush` without
/// taking the mailbox claim. The crate's `flush` adds a two-descriptor chain
/// (`[req][resp]`) and pops the used head; beside a parked read it could pop
/// that read's token (`WrongToken`) and leave its own chain in the ring, which
/// the next submitter's `drain_abandoned` tried to recycle as a three-
/// descriptor read/write chain and panicked in `queue.rs:459` (`left: 2 right:
/// 3`). This case runs a reader loop and a flush loop together: every flush
/// must answer true, every read must return the control block, and both must
/// finish inside the bound.
fn a_flush_beside_a_read_keeps_the_ring_clean(_info: &BootInfo) -> Result<(), String> {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let Some(dev) = super::virtio::selftest_device() else {
        return Err(String::from(
            "no virtio-blk instance was recorded for the suite",
        ));
    };
    const BLOCK1: u64 = 512;
    let mut control = vec![0u8; 512];
    dev.read_at(BLOCK1, &mut control);

    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicUsize::new(0));
    let bad = Arc::new(AtomicUsize::new(0));
    let worker = Arc::clone(&dev);
    let control_for_reader = control.clone();
    let (stop_reader, done_reader, reads_reader, bad_reader) = (
        Arc::clone(&stop),
        Arc::clone(&done),
        Arc::clone(&reads),
        Arc::clone(&bad),
    );
    let _ = crate::sched::spawn(
        move || {
            while !stop_reader.load(Ordering::Acquire) {
                let mut buf = vec![0u8; 512];
                worker.read_at(BLOCK1, &mut buf);
                if buf != control_for_reader {
                    bad_reader.fetch_add(1, Ordering::AcqRel);
                }
                reads_reader.fetch_add(1, Ordering::AcqRel);
            }
            done_reader.store(true, Ordering::Release);
        },
        crate::sched::Priority::NORMAL,
    );
    let deadline = crate::hal::since_boot_nanos() + 5_000_000_000;
    crate::sched::block_until_nanos(|| reads.load(Ordering::Acquire) > 0, deadline);
    case_check!(
        reads.load(Ordering::Acquire) > 0,
        "the reader never made its first read"
    );

    let mut flush_failures = 0usize;
    for _ in 0..64 {
        if !dev.flush() {
            flush_failures += 1;
        }
    }
    stop.store(true, Ordering::Release);
    let deadline = crate::hal::since_boot_nanos() + 5_000_000_000;
    crate::sched::block_until_nanos(|| done.load(Ordering::Acquire), deadline);
    case_check!(
        done.load(Ordering::Acquire),
        "the reader did not finish after the flush loop stopped"
    );
    let n = reads.load(Ordering::Acquire);
    let wrong = bad.load(Ordering::Acquire);
    case_check!(
        flush_failures == 0,
        "{flush_failures} of 64 flushes failed beside a parked read"
    );
    case_check!(
        wrong == 0,
        "the reader saw {wrong} wrong block(s) across {n} reads"
    );
    println!("drain: 64 flushes beside {n} parked reads left the ring clean");
    Ok(())
}

/// One read's span, and the largest a single allocation can be (`mm::pframe`'s
/// `MAX_ORDER`, 2^14 pages, 64 MiB): the mask has to span several tick periods
/// before the count can lose any, so the span is as wide as the allocator allows.
/// A heap allocation this size goes out as one contiguous frame block, which is
/// what a driver may be handed whole ([`crate::blk::direct_map_run`]) - the boot
/// suite for the frame allocator already writes a block this size end to end.
const SPAN: usize = 64 * 1024 * 1024;

/// The control window's length: three ticks, so a swallowed tick is most of the
/// window rather than its edge.
const WINDOW_NS: u64 = 3 * (1_000_000_000 / crate::hal::TICK_HZ as u64);

/// What one reachability walk over [`SPAN`] may cost. Measured on the way here at
/// 701 µs on a TCG aarch64 (≈0.04 µs a page, 16 KiB of page tables walked per
/// MiB) and tens of microseconds under KVM, so this is a hundredfold margin: what
/// it refuses is a walk that has stopped being per *page*, which is the shape
/// that would make the wide path's own precondition expensive.
const WALK_BUDGET_NS: u64 = 8_000_000;

/// One measured window: the wall time it covered, and the ticks the clock
/// delivered inside it against the ticks that wall time allowed.
struct Elapsed {
    ns: u64,
    delivered: i64,
    expected: i64,
}

impl Elapsed {
    /// Measure from `ns0`/`ticks0`, both read at the window's *start*, so the
    /// window is whatever happened between the two snapshots - and nothing else.
    fn since(ns0: u64, ticks0: u64) -> Elapsed {
        let ns = crate::hal::since_boot_nanos() - ns0;
        let delivered = (crate::hal::ticks() - ticks0) as i64;
        let expected = (ns / (1_000_000_000 / crate::hal::TICK_HZ as u64)) as i64;
        Elapsed {
            ns,
            delivered,
            expected,
        }
    }

    /// How many ticks the window's own wall time allowed and the clock did not
    /// deliver. One is the edge - a tick can be pending when the window opens and
    /// delivered as it closes - and most of a window is the machine being held.
    fn lost(&self) -> i64 {
        self.expected - self.delivered
    }
}

/// Whether this machine's clock can see a masked window at all.
///
/// Both machines say yes now, and for the same reason: their wall clocks read a
/// free-running counter (aarch64's `CNTPCT_EL0`, x86_64's HPET main counter)
/// rather than counting delivered interrupts. Before the x86 port had the HPET,
/// `since_boot_nanos` interpolated the TSC *within* the current tick and clamped
/// the fraction at a whole tick, so a masked window was invisible to the clock
/// and this claim could not fire on the first machine - which is exactly what an
/// honest time source changes. The per-disk filter below is the other half: a
/// polled transport (AHCI, NVMe) holds its registers inside one critical section
/// for the command's latency by design, so only a transport that says it waits
/// unmasked is asked to prove it.
#[cfg(target_arch = "x86_64")]
fn clock_sees_the_mask() -> bool {
    true
}

/// See the x86_64 body: the second machine reads `CNTPCT_EL0` directly (always),
/// so its clock has always seen a mask.
#[cfg(not(target_arch = "x86_64"))]
fn clock_sees_the_mask() -> bool {
    true
}

/// What a device read costs the machine that is waiting for it.
fn what_a_read_costs_the_clock(_info: &BootInfo) -> Result<(), String> {
    let disks = crate::blk::disks();
    if disks.is_empty() {
        return Err(String::from("no block device is registered"));
    }

    // ---- the control: the machine running freely for one window ----
    //
    // Nothing is masked here, so every tick the wall time allows is delivered
    // *when* it is due. This is the instrument's own soundness rather than the
    // machine's answer, and it is what makes a shortfall below the read's doing.
    let c0 = crate::hal::since_boot_nanos();
    let ct0 = crate::hal::ticks();
    while crate::hal::since_boot_nanos() - c0 < WINDOW_NS {
        core::hint::spin_loop();
    }
    let control = Elapsed::since(c0, ct0);
    println!(
        "block: {} ms of spinning delivered {}/{} ticks",
        control.ns / 1_000_000,
        control.delivered,
        control.expected
    );
    case_check!(
        control.lost() <= 1,
        "a {} ms spin lost {} of its {} ticks: the clock cannot be this case's instrument",
        control.ns / 1_000_000,
        control.lost(),
        control.expected
    );

    // A buffer once for every disk measured: the allocation and its zeroing are
    // work outside every window by construction.
    let mut buf = vec![0u8; SPAN];

    // The reachability walk a virtio transport does before it hands the buffer
    // over, timed on the same buffer so the read's window can be corrected for
    // it: the walk is work *before* the mask, so its ticks arrive on time.
    let w0 = crate::hal::since_boot_nanos();
    let reachable = super::virtio::device_reaches(&buf);
    let walk_ns = crate::hal::since_boot_nanos() - w0;
    let tick_ns = 1_000_000_000 / crate::hal::TICK_HZ as u64;
    println!(
        "block: the reachability walk over a {} MiB buffer takes {} us (reachable {reachable})",
        SPAN / (1024 * 1024),
        walk_ns / 1_000
    );
    case_check!(
        walk_ns <= WALK_BUDGET_NS,
        "the reachability walk over {SPAN} bytes took {} us, over the {WALK_BUDGET_NS} ns \
         budget: the wide path's precondition has stopped being a per-page check",
        walk_ns / 1_000
    );

    // ---- every disk the machine has, one call each ----
    //
    // Not just the boot disk: the two transports this kernel drives share the
    // trait and the wait, so a machine with both measures both, and the answers
    // are collected rather than returned on the first - one disk's figure is not
    // a reason to leave the other unmeasured.
    let mut failures: Vec<String> = Vec::new();
    for disk in &disks {
        let name = &disk.name;
        let cap = disk.dev.capacity_sectors() * 512;
        if cap < SPAN as u64 {
            println!("block: {name} holds {cap} bytes, under the {SPAN}-byte span: not measured");
            continue;
        }
        let t0 = crate::hal::since_boot_nanos();
        let k0 = crate::hal::ticks();
        disk.dev.read_at(0, &mut buf);
        let read = Elapsed::since(t0, k0);

        // The mask's own wall time, and what the clock should lose for it. Zero
        // for a device that answers inside a period - which is every call this
        // machine's filesystem makes (a run is 64 KiB), and why this row has no
        // number behind it on this machine.
        let mask_ns = read.ns.saturating_sub(walk_ns);
        let predicted = (mask_ns / tick_ns).saturating_sub(1) as i64;
        println!(
            "block: {name}: one {} MiB read over {} ms ({} ms of it masked) delivered {}/{} \
             ticks; a mask that long costs {predicted}",
            SPAN / (1024 * 1024),
            read.ns / 1_000_000,
            mask_ns / 1_000_000,
            read.delivered,
            read.expected
        );

        // The row's pin, flipped with the completion interrupt (see
        // [`clock_sees_the_mask`]): a read no longer holds the machine for the
        // device's own latency — the transfer submits non-blocking, waits
        // unmasked for the completion line, and retires — so the loss is at
        // most the submit/retire window's edge, the same bound the control
        // above takes. That bound is only the driver's to meet where it parks
        // at all; [`crate::drivers::virtio::blk::parks`] is asked so a context
        // without a task reports instead of judging. The counterfactual is exact and lives one flag away:
        // with the completion line unarmed, the transfer spins masked for the
        // whole device call and `lost` climbs to `predicted`, firing this
        // claim. The history this replaced — a case asserting the mask *costs*
        // what the device latency says — is §10.5's own table, and the
        // negative-loss guard's story is in the git log of this file.
        if clock_sees_the_mask()
            && disk.dev.waits_unmasked()
            && crate::drivers::virtio::blk::parks()
            && read.lost() > 1
        {
            failures.push(format!(
                "{name}: a {} ms device read ({} ms of it masked) held the machine \
                 for {} ticks - completions are interrupt-driven, and the mask \
                 should be the submit/retire edge alone",
                read.ns / 1_000_000,
                mask_ns / 1_000_000,
                read.lost(),
            ));
        }
    }

    match failures.first() {
        Some(why) => Err(why.clone()),
        None => Ok(()),
    }
}
