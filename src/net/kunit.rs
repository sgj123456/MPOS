//! The `net` suite: the read side's arrival arithmetic.
//!
//! A child of `net` and compiled only into a test build. It exists because the
//! defect it pins is **arithmetic** and nothing else here can see it: the edge
//! detector compares a socket's read number before and after each stack poll and
//! counts a *change* as one arrival, and the number used to be the receive
//! ring's occupancy - a level. A caller that drains a full ring between two
//! polls and a peer that refills it before the next leaves the occupancy at the
//! same number, so the sample showed no change, no arrival was counted, and the
//! edge never fired again.
//!
//! Two other shapes were tried for this pin and both were measured useless,
//! which is why this one is a boot suite:
//!
//!   * a `#[cfg(test)]` module here would never run - `crate::net` is compiled
//!     only for `target_os = "none"` (`src/lib.rs`), the trap `xtask`'s
//!     dead-host-test check exists to catch;
//!   * a `t-*` program, `t-epoll-socket-edge`, **passed on the unfixed
//!     kernel**: a userspace race over a 64 KiB ring under TCG cannot make an
//!     occupancy sample land on the same number twice, so it pinned nothing
//!     (`docs/notes/` §3.46).
//!
//! The machine counterfactual is the probe that found the defect: the same six
//! `epoll`+`EPOLLET` downloads read `MISSED=814` and froze three seconds out of
//! every six before this fix, and `MISSED=0` at a steady 52 MB/s after it.

use alloc::string::String;

use crate::case_check;
use crate::kunit::{Case, Phase, Suite};
use crate::net::read_number;
use smoltcp::socket::tcp;

/// The suite this module contributes to the boot's self-tests.
///
/// [`Phase::Ipc`] is the step the stack is up in: `flow.rs` brings the adapter
/// up and starts the service task before that point, and the arithmetic needs
/// nothing of either - it is here, and not earlier, only because the module it
/// reads is.
pub const SUITE: Suite = Suite {
    name: "net",
    phase: Phase::Ipc,
    cases: &[
        Case {
            name: "a_drain_and_a_refill_of_a_full_ring_is_an_arrival",
            run: drain_and_refill_is_an_arrival,
        },
        Case {
            name: "a_drain_alone_is_not_an_arrival",
            run: drain_alone_is_not_an_arrival,
        },
        Case {
            name: "the_read_number_never_goes_backwards",
            run: never_goes_backwards,
        },
        Case {
            name: "a_closed_unix_socket_leaves_no_registry_row",
            run: closed_unix_socket_leaves_no_registry_row,
        },
    ],
};

/// A unix socket's registry row is a resource the machine counts: a
/// `socket`/`close` loop must leave the table the size it found it.
///
/// The reading is the registry's own length. A user program cannot see it:
/// the id is internal, and the **inode number** `fstat` reports is
/// deliberately a different, monotonic number - Linux's `get_next_ino` shape,
/// measured in `probe_unix_sock_reuse.c` (three create/close rounds read
/// `257804, 257805, 257806`). That is why this pin is a boot suite and not a
/// `t-*` program: the row is invisible by design, and only the test kernel can
/// read the table (`docs/notes/` §8.0.52).
fn closed_unix_socket_leaves_no_registry_row(_boot: &crate::boot::BootInfo) -> Result<(), String> {
    // The next socket takes a slot no larger than the one just freed: the
    // lowest free row, or the row the push would have made.
    let first = crate::net::unix::alloc_for_test();
    let first_id = first.id();
    drop(first);
    let second = crate::net::unix::alloc_for_test();
    let second_id = second.id();
    drop(second);
    case_check!(
        second_id <= first_id,
        "a freed slot was not reused: the ids went {first_id} then {second_id}"
    );

    // Rounds of open/close leave the table where they found it. The
    // counterfactual is the unfixed shape: `alloc_in` pushed a row per socket
    // and `Drop` only set the old one to `None`, so this read `before + 64`.
    let before = crate::net::unix::registry_len_for_test();
    for _ in 0..64 {
        drop(crate::net::unix::alloc_for_test());
    }
    let after = crate::net::unix::registry_len_for_test();
    case_check!(
        after == before,
        "64 socket/close rounds grew the registry from {before} to {after} rows"
    );
    Ok(())
}

/// The ring the guest was running at 52-66 MB/s: `TCP_RX_BYTES`, 64 KiB.
const RING: u64 = 64 * 1024;

/// The shape the defect is, and the counterfactual in one case.
///
/// Three instants of a saturated transfer, and the number each one reports:
///
///   1. the ring is full - `read_bytes` 0, `queued` 64 KiB;
///   2. the application takes 4 KiB out - `read_bytes` 4 KiB, `queued` 60 KiB;
///   3. the peer refills it - `read_bytes` 4 KiB, `queued` 64 KiB.
///
/// The **occupancy** at instant 1 and instant 3 is the same 64 KiB, so a sample
/// of it sees no change between them and counts no arrival - and an arrival is
/// exactly what happened, because the application made room and the peer used
/// it. The cumulative sum reads 64 KiB, 64 KiB, 68 KiB: the drain alone moves
/// nothing (case 2), the arrival moves it (case 3). `docs/notes/` §3.46.
fn drain_and_refill_is_an_arrival(_boot: &crate::boot::BootInfo) -> Result<(), String> {
    let state = tcp::State::Established;
    // The three instants, each as the pair the number is built from. The
    // occupancy is written out beside the cumulative sum on purpose: the
    // *counterfactual* is the first column, and a case that did not compute it
    // could not show that a sample of it sees no change.
    let (read0, queued0) = (0u64, RING);
    let (read1, queued1) = (4096u64, RING - 4096);
    let (read2, queued2) = (4096u64, RING);
    let full = read_number(read0, queued0, state);
    let drained = read_number(read1, queued1, state);
    let refilled = read_number(read2, queued2, state);

    // The counterfactual, computed rather than asserted about: the formula this
    // fix replaced, spelled out. If a later reader wants to know *why* a level
    // sample could not count this, this line is the answer - and it is the line
    // the reverted kernel fails on, because with it `full` and `refilled` would
    // be `old`'s two values.
    let old = |queued: u64| (queued << 16) | ((state as u64) << 4);
    case_check!(
        old(queued0) == old(queued2),
        "this case does not describe the defect: the old number went {} -> {}, so a \
         level sample would have seen the arrival",
        old(queued0),
        old(queued2)
    );
    // The drain is not an arrival: the same number, because the bytes moved
    // from the ring into the application and the sum is what both halves add
    // up to. This is the half that makes the number cumulative rather than a
    // level - a level would have fallen here and risen back, and a comparison
    // that only looks at the endpoints would call that no change.
    case_check!(
        drained == full,
        "a drain of 4096 bytes moved the read number from {full} to {drained}; \
         draining is not an arrival"
    );
    // The refill is one, and it is visible *because* the drain left the number
    // where it was.
    case_check!(
        refilled > full,
        "a peer refilling the 4096 bytes the application made room for left the \
         read number at {refilled}, not above the {full} it was before - this is \
         the missed edge itself"
    );
    Ok(())
}

/// A drain with no arrival after it moves nothing.
///
/// The other side of the same rule, and the one that keeps the fix from being
/// "count every poll": a socket the application empties and no peer refills is
/// **not** an arrival, and a kernel that reported one would wake an
/// edge-triggered reader for nothing - which is the spurious wake Linux does not
/// send. Measured on Linux 7.3.6 in the sibling table (`docs/notes/` §3.44): a
/// peer draining its *send* window moves the write side only and reports nothing
/// for `EPOLLIN|EPOLLET`.
fn drain_alone_is_not_an_arrival(_boot: &crate::boot::BootInfo) -> Result<(), String> {
    let state = tcp::State::Established;
    let full = read_number(0, RING, state);
    let empty = read_number(RING, 0, state);
    case_check!(
        empty == full,
        "a full drain with nothing arriving moved the read number from {full} to \
         {empty}; only an arrival may move it"
    );
    Ok(())
}

/// Every step a transfer can take leaves the number where it was or above it.
///
/// The property the edge detector actually relies on: `record_arrivals` counts a
/// change in *either* direction as one arrival, so a number that could fall would
/// report an arrival for a drain and then report the real arrival as another -
/// two edges for one. It must therefore be monotonic, which the sum is because
/// neither term ever decreases.
fn never_goes_backwards(_boot: &crate::boot::BootInfo) -> Result<(), String> {
    let state = tcp::State::Established;
    let mut last = read_number(0, 0, state);
    // A transfer's own shape: the ring fills in steps, the application takes
    // bites out of it, and the peer keeps filling - the two interleaved.
    let mut read_bytes = 0u64;
    let mut queued = 0u64;
    for step in 0..64u64 {
        if step % 2 == 0 {
            // An arrival: the peer puts bytes in, bounded by the ring.
            queued = (queued + 4096).min(RING);
        } else {
            // A drain: the application takes a bite, bounded by what is there.
            let bite = queued.min(1024);
            queued -= bite;
            read_bytes += bite;
        }
        let now = read_number(read_bytes, queued, state);
        case_check!(
            now >= last,
            "step {step} (read {read_bytes}, queued {queued}) took the read number \
             from {last} down to {now}"
        );
        last = now;
    }
    Ok(())
}
