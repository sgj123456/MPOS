//! The harness that runs the boot's self-tests, and the one place that lists them.
//!
//! The *vocabulary* is the library's (`mpos::kunit`): a suite is a `const` beside
//! the module it tests, so that `mm`'s can read `mm`'s private state, and this file
//! only assembles the list and drives it. That split is what let the suites move
//! into their modules without a registry: a `Suite` is a name, a phase and a slice
//! of cases, so `SUITES` below can name another module's `const` directly.
//!
//! This whole module exists only in a test build. The module is behind
//! `--features selftest`, and so is every call site in the two bodies, so a kernel
//! that ships compiles neither the suites nor this (`docs/NOTES.md` §15.20 says why
//! the switch is a cargo feature rather than a `--cfg`).
//!
//! A failing case does **not** stop the boot. The kernel's suites and the user
//! programs the sweep runs afterwards are the two halves of one gate, and ending
//! the machine at the first bad case would trade the second half's evidence - a
//! hundred programs' worth - for a tidier log. The harness's own line is the
//! verdict, and `xtask` asserts it beside the sweep's summary
//! (`xtask/src/selftest.rs`).

use mpos::boot::BootInfo;
// Re-exported so a body's call site reads `kunit::reached(kunit::Phase::Heap, …)`
// and names the harness it is talking to, rather than reaching past it into the
// library for the vocabulary.
pub(crate) use mpos::kunit::{Case, Phase, Suite};
use mpos::println;

use super::report;

/// Every suite, in the one place that names them.
///
/// A list rather than a linker-section registry: the kernel has no
/// `distributed_slice`-shaped dependency, and adding one to carry a dozen entries
/// would be a mechanism larger than what it carries. This is also the file a
/// reader opens to answer "what does a test boot actually check", which a registry
/// assembled at link time would not give them.
pub(crate) const SUITES: &[Suite] = &[
    mpos::mm::kunit::SUITE,
    // The allocator's refusal path again, one phase later: it is the first step
    // whose console gathers a line into a `Vec`, so it is the first step where a
    // print under the heap borrow can re-enter the allocator. `docs/notes/` §4ae.
    mpos::mm::kunit::LATE_SUITE,
    mpos::sched::kunit::SUITE,
    #[cfg(target_arch = "x86_64")]
    mpos::smp_kunit::SUITE,
    #[cfg(target_arch = "aarch64")]
    mpos::smp_kunit::PORTABLE_SUITE,
    mpos::vfs::kunit::SUITE,
    mpos::syscall::kunit::SUITE,
    mpos::syscall::kunit::IPC_SUITE,
    // The network stack's, at the same phase: the read side's arrival number is
    // the one part of an `EPOLLET` edge that can be checked with no wire and no
    // clock, and it is the shape a fast transfer broke (`docs/notes/` §3.46).
    mpos::net::kunit::SUITE,
    // The trap reporter's words: six exception vectors share one door, and the
    // table that names them is pure, so it needs nothing of the machine but the
    // allocator an answer's message uses (`docs/notes/` §6.158).
    mpos::kernel_services::kunit::SUITE,
    // The block layer's, which needs the devices the boot step before this one
    // registered (§10.5's last row is about what a read costs the machine).
    mpos::drivers::kunit::SUITE,
    // The block ring's abandoned-entry drain, one phase later: its case claims
    // the mailbox and parks, which needs the scheduler's boot context.
    mpos::drivers::kunit::DRAIN_SUITE,
    // The MMIO claim wait's rules, which pin the shape a lost wake wedged the
    // aarch64 boot with (`docs/notes/` §7 R.9). `Mailbox` needs no device, so
    // the case runs on either machine.
    mpos::drivers::virtio::mmio::kunit::SUITE,
    // The display's, which is the one suite that cannot run where the devices are
    // probed: the card's owner is a task, so the card is up a step later
    // (`Phase::Display`) and nowhere before it.
    mpos::drivers::drm::kunit::SUITE,
    // The boot's own, and the last: the canary at the bottom of the boot stack,
    // which no subsystem's suite can carry because the check it drives is the
    // wiring layer's own (`src/board/report.rs`), and which wants to run once
    // everything above it has been through the stack.
    report::SUITE,
    #[cfg(target_arch = "x86_64")]
    Suite {
        name: "arch",
        phase: Phase::Arch,
        cases: &[
            Case {
                name: "clock_breaks_registers",
                run: super::suites::check_arch_clock,
            },
            Case {
                name: "page_tables_and_spaces",
                run: super::suites::check_arch_pages,
            },
        ],
    },
    #[cfg(target_arch = "aarch64")]
    Suite {
        name: "arch",
        phase: Phase::ConsoleInput,
        cases: &[Case {
            name: "console_receive",
            run: super::suites::check_console_rx,
        }],
    },
    #[cfg(target_arch = "x86_64")]
    Suite {
        name: "arch",
        phase: Phase::ConsoleTx,
        cases: &[Case {
            name: "console_line_is_level",
            run: super::suites::check_console_line_is_level,
        }],
    },
    #[cfg(target_arch = "aarch64")]
    Suite {
        name: "arch",
        phase: Phase::ConsoleTx,
        cases: &[
            Case {
                name: "console_transmit",
                run: super::suites::check_serial_tx,
            },
            Case {
                name: "console_stall_is_bounded",
                run: super::suites::check_console_stall_is_bounded,
            },
        ],
    },
    // The boot's device step, read back: what the probe registered, on either
    // machine (`src/board/suites.rs`).
    super::suites::SUITE,
];

/// How many cases have answered, so far.
static TALLY: mpos_spin::Locked<(usize, usize)> = mpos_spin::Locked::new((0, 0));

/// Run the suites that belong to `phase`, and report at [`Phase::Done`].
///
/// Called by the machine's own `init` at the boot steps it knows about, because
/// the prerequisite is the machine's knowledge: this function is told *when*, and
/// decides only *what*.
pub(crate) fn reached(phase: Phase, info: &BootInfo) {
    for suite in SUITES.iter().filter(|suite| suite.phase == phase) {
        for case in suite.cases {
            let name = alloc::format!("{}.{}", suite.name, case.name);
            // The last case named is the one the machine stopped inside: a
            // kunit case that corrupts state and dies before its verdict leaves
            // no other trace in the serial log.
            println!("mpos-kunit: {name} BEGIN");
            match (case.run)(info) {
                Ok(()) => {
                    println!("mpos-kunit: {name} OK");
                    count(true);
                }
                Err(reason) => {
                    println!("mpos-kunit: {name} FAILED: {reason}");
                    count(false);
                }
            }
        }
    }
    if phase == Phase::Done {
        finish();
    }
}

/// Add one case's answer to the tally.
fn count(passed: bool) {
    TALLY.with_mut(|tally| {
        if passed {
            tally.0 += 1;
        } else {
            tally.1 += 1;
        }
    });
}

/// The harness's own verdict, in the shape `xtask` asserts on.
///
/// One line, and it is the line that makes "the suites all ran" a claim rather
/// than a hope: a suite that silently never ran leaves its cases out of the count,
/// and the count is asserted from outside.
fn finish() {
    let (passed, failed) = TALLY.with(|t| *t);
    println!("mpos-kunit: {passed} passed, {failed} failed");
}
