//! The `test` command: the kernel's self-test sweep.
//!
//! Three stages, all of which have to pass for the command to succeed:
//!
//! 1. The host unit tests - the arch-independent core of the kernel (`cargo
//!    test --lib`) and xtask's own.
//! 2. The user test programs. `user/tests` is built, packed into an initramfs,
//!    and booted in QEMU without a disk: the test `/init` runs every `/bin/t-*`
//!    it finds, prints a
//!    `=== PASS`/`=== FAIL` verdict per program, and ends the machine with
//!    `poweroff -f`, which the kernel turns into QEMU's debug exit. The serial
//!    console is captured to a file and parsed here.
//! 3. Nothing from stage 2 lands in the image `cargo xtask run` boots: the
//!    test initramfs is a separate archive under the build directory, the boot
//!    disk is a virtual FAT QEMU synthesizes from a directory (`fat:`), and no
//!    root privileges are needed anywhere.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::arch::Arch;
use crate::qemu;
use crate::sweep;
use crate::tui::{self, Failure, Report};
use crate::utils;

/// What one sweep of one machine's arm produced.
///
/// The first three fields are what the detailed report reads; the last two are
/// what the gate's summary and the *next* run are built from - each lane's own
/// wall time (a count of programs does not say what a lane carried) and the
/// per-program costs (`deal_lanes`).
struct Guest {
    lanes: Vec<GuestLane>,
    log: String,
    costs: BTreeMap<String, u64>,
}

/// One lane's end state. `text` is the lane's own wire - a failure's tail is
/// read from *its* lane, not from the concatenation, where the last lines
/// belong to whichever guest stopped last.
struct GuestLane {
    index: usize,
    names: Vec<String>,
    text: String,
    status: Option<i32>,
    timed_out: bool,
    /// How long the lane had been silent when it was stopped (`timed_out` says
    /// it produced no verdict; this says *why*).
    quiet_ms: Option<u64>,
    millis: u64,
}

/// A machine's end-of-lane shape, in one value: the process exits that count as
/// a clean finish, and the marker that ends the poll for a machine that does not
/// leave on its own.
///
/// Both machines used to answer this through their own three functions - a
/// "clean exit", an "also clean", and a terminator list - kept in step by hand.
/// It is one rule now, and `lane_clean` is its only reader.
struct Machine {
    clean: &'static [Option<i32>],
    terminators: &'static [&'static str],
}

impl Machine {
    fn of(arch: Arch) -> Machine {
        match arch {
            // The kernel writes QEMU's debug exit.
            Arch::X86_64 => Machine {
                clean: &[Some(33)],
                terminators: &[],
            },
            // The runner prints `=== END`; QEMU may stay alive under the parked
            // kernel (no status) or PSCI SYSTEM_OFF may end it first (0). Both
            // are the same ending - a rule naming one would race the poll.
            Arch::Aarch64 => Machine {
                clean: &[None, Some(0)],
                terminators: &["=== END"],
            },
        }
    }

    fn lane_clean(&self, status: Option<i32>) -> bool {
        self.clean.contains(&status)
    }
}

/// Where the combined serial wire of one arm lands. The per-lane files stay
/// beside it under the arm's lane directories, which is where a failure that
/// is one machine's is read from.
fn combined_log(build_dir: &Path, arch: Arch) -> PathBuf {
    match arch {
        Arch::X86_64 => build_dir.join("test-serial.log"),
        Arch::Aarch64 => build_dir.join(format!("{}-test-serial.log", arch.name())),
    }
}

/// The host unit-test stage, started once beside the first sweep and joined at
/// its first report. `join` is idempotent: the run's error paths call it again
/// so a stage that was started is always waited for and its text always
/// prints, whoever failed first.
struct HostStage1 {
    handle: Option<std::thread::JoinHandle<Result<String>>>,
    started: Instant,
    joined: Option<Result<String, anyhow::Error>>,
    millis: u64,
    /// Print cargo's own text even on a pass; default prints the totals only.
    verbose: bool,
}

impl HostStage1 {
    fn start(verbose: bool) -> HostStage1 {
        HostStage1 {
            handle: Some(std::thread::spawn(run_unit_tests)),
            started: Instant::now(),
            joined: None,
            millis: 0,
            verbose,
        }
    }

    /// Wait the stage out, print its text, and cache the answer. The duration
    /// is the first join's, not the second call's.
    fn join(&mut self) -> Result<&String> {
        if self.joined.is_none() {
            self.millis = self.started.elapsed().as_millis() as u64;
            let joined = match self.handle.take() {
                Some(handle) => match handle.join() {
                    Ok(result) => result,
                    Err(_) => Err(anyhow::anyhow!(
                        "the host unit-test stage panicked; the sweeps' own \
                         verdicts are above"
                    )),
                },
                None => Ok(String::new()),
            };
            match &joined {
                // A passing stage is one line: the per-crate `test result:`
                // lines are what a reader scrolls past, and they are printed in
                // full only when something failed (or `--verbose` asked).
                Ok(text) if !self.verbose => {
                    let (passed, failed) = host_totals(text);
                    println!("host unit tests: {passed} passed, {failed} failed");
                }
                Ok(text) => print!("{text}"),
                Err(err) => eprintln!("{err}"),
            }
            self.joined = Some(joined);
        }
        // Cloned out rather than borrowed through two layers of `Option<Result>`:
        // `Result<&String, &Error>` cannot become `Result<&String, Error>`
        // without a clone, and the text is at most a few kilobytes.
        match self.joined.as_ref().unwrap() {
            Ok(text) => Ok(text),
            Err(err) => Err(clone_anyhow(err)),
        }
    }
}

/// Re-raise a cached `anyhow` error: the cached one is owned, and a second
/// reader of the stage's verdict needs its own value to return. `format!`
/// round-trips the display, which is all a caller of this stage does with it.
fn clone_anyhow(err: &anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("{err:#}")
}

/// What one arm of the command contributed to the overall verdict.
struct ArmOutcome {
    ok: bool,
    /// The failing test names, already machine-qualified by `run`.
    failures: Vec<String>,
}

/// The fifth structural check, and the first one that reads a *built image*
/// rather than a source tree: the kernel this sweep is about to boot must not
/// carry the boot-hang instrument, and the feature that does carry it must
/// still compile.
///
/// Two halves, because either alone is satisfiable by an accident. A byte scan
/// alone stays green while the instrument's body rots out of compiling - no
/// xtask command passes `--features heartbeat` (`Cargo.toml` says so), so
/// nothing in this repository builds that shape except this check. A compile
/// alone says nothing about the build being booted. Together they are the two
/// statements §7 R.9 now makes: an ordinary boot is silent, and the reading a
/// stalled boot needs is one build away.
///
/// The compile is a `cargo check`, not a build: a build would land an artifact
/// on the path the loader embeds, and the sweep's job is not to leave a second
/// kernel whose mtime lies about what a boot will see (`AGENTS.md` §5).
fn check_hang_instrument(kernel: &Path, arch: Arch) -> Result<()> {
    let _ = arch;
    let offset = crate::gates::hang_instrument_offset(kernel).map_err(|e| anyhow::anyhow!(e))?;
    if let Some(offset) = offset {
        bail!(
            "the {} kernel carries the boot-hang instrument at byte {offset}: a console printing \
             a table of every task slot every five seconds is not a machine anybody can use, so \
             `Cargo.toml`'s `heartbeat` feature is off in every ordinary build and this one has \
             it on. Silence it, or boot it deliberately to read a stall",
            kernel.display()
        );
    }
    let root = utils::project_root()?;
    let mut cmd = Command::new("cargo");
    cmd.args([
        "check",
        "-p",
        "mpos",
        "--target",
        arch.kernel_target(),
        "--features",
        "heartbeat",
    ])
    .current_dir(&root);
    run_captured(&mut cmd, "the boot-hang instrument's own build")?;
    Ok(())
}

/// The gate: the host unit tests once, then the same sweep on every machine
/// the command names. `--all-targets` (the default) names both; `--arch`
/// narrows the run to the one it names - and both shapes run the *same* flow
/// per machine, because a gate with two shapes is two gates neither of which
/// is maintained.
pub fn run(
    build_dir: &Path,
    profile: &str,
    targets: &[Arch],
    selection: sweep::Selection,
    tui: bool,
    verbose: bool,
) -> Result<()> {
    // The gate's own clock, from the first byte of output: each arm's report
    // quotes its own total, and a person times the whole command with a
    // stopwatch against the same number.
    let gate_started = Instant::now();
    check_target_gates()?;
    check_boot_openings()?;
    check_masked_mutex()?;
    check_fault_claim()?;
    check_syscall_inventory()?;
    check_citations()?;
    check_doc_budget()?;
    check_caller_obligations()?;
    check_forbidden_shapes()?;
    check_source_sizes()?;
    check_bug_registry()?;
    check_fuzz_targets_declared()?;

    // Stage 1 starts here and is *joined* at the first arm's report. The two
    // share no file - the host suite writes cargo's `target/`, the sweeps
    // write `build/` - so there is nothing to order between them, and until
    // this change the first sweep's machine was idle for the whole of stage 1
    // (3.1 s of a 28 s gate, measured 2026-10-21; `docs/notes/` §15.94). Its
    // output is captured rather than inherited: two threads writing into one
    // stream cut cargo's progress lines in half, and this log is read by a
    // person looking for the one line that failed.
    println!("Unit tests: the kernel and its leaf crates (host) - alongside the sweeps below");
    let mut stage1 = HostStage1::start(verbose);

    // `tests.toml`'s own rule, one question answered from the file rather than
    // from a built-program list: would a *plain* sweep stage this name? Both
    // §10.5 instruments must answer yes on both machines - they are exact
    // counts, not timings, so they belong in the gate - and the answer is what
    // the notes' group-membership claim rests on. The staged sets themselves
    // are decided by `select`, which each arm shares (`sweep::tests`). Same
    // `config` the selections below read.
    let config = sweep::load_config()?;
    for machine in [
        crate::config::Machine::X86_64,
        crate::config::Machine::Aarch64,
    ] {
        for instrument in ["t-ext4-mount", "t-diskbench", "t-netstats"] {
            if !sweep::in_default(machine, &config, instrument) {
                bail!(
                    "{instrument} is not in {machine:?}'s default sweep; §10.5's \
                     instrument only measures when its programs stage everywhere \
                     (see tests.toml's comment above the slow group)"
                );
            }
        }
    }

    let mut outcomes: Vec<(Arch, Result<ArmOutcome>)> = Vec::new();
    for (index, arch) in targets.iter().enumerate() {
        if targets.len() > 1 {
            println!(
                "\n  ── sweep target {} of {}: {} ──",
                index + 1,
                targets.len(),
                arch.name()
            );
        }
        let outcome = run_one(
            build_dir,
            profile,
            *arch,
            selection.clone(),
            index == 0,
            tui,
            verbose,
            &mut stage1,
            gate_started,
        );
        if let Err(err) = &outcome {
            eprintln!("self-test ({}): {err:#}", arch.name());
        }
        outcomes.push((*arch, outcome));
    }

    // The host stage's verdict is asked even when a sweep failed: both ran,
    // and a failure in one must not hide the other's answer. Its text landed
    // above the failing arm's report, so the sweeps' logs stay where a reader
    // looks for a tail and the verdicts stay last.
    let host_text = stage1.join();

    // The final line names the failing *tests*, not just the machines: a red
    // gate that says only "aarch64" sends its reader hunting through a log.
    let mut failed: Vec<String> = Vec::new();
    for (arch, outcome) in &outcomes {
        match outcome {
            Ok(arm) if arm.ok => {}
            Ok(arm) if arm.failures.is_empty() => {
                failed.push(format!("{} (no summary)", arch.name()))
            }
            Ok(arm) => failed.extend(
                arm.failures
                    .iter()
                    .map(|name| format!("{} {name}", arch.name())),
            ),
            Err(err) => failed.push(format!("{} ({err})", arch.name())),
        }
    }
    let host_ok = host_text.is_ok();
    if !host_ok {
        failed.push("host unit tests".to_string());
    }
    if failed.is_empty() {
        Ok(())
    } else {
        bail!("self-test failed on: {}", failed.join(", "))
    }
}

/// One machine's sweep: its test kernel, its payload, its lanes, its report.
///
/// The same function for both machines, by construction - the payload's
/// *channel* is the one thing the machines cannot share (the first machine's
/// boot archive is its root, the second's root is a disk it switches to), and
/// that difference lives in `stage` and in the lane's QEMU command alone.
#[allow(clippy::too_many_arguments)] // the arm's whole input surface, named
fn run_one(
    build_dir: &Path,
    profile: &str,
    arch: Arch,
    selection: sweep::Selection,
    quote_host: bool,
    tui: bool,
    verbose: bool,
    stage1: &mut HostStage1,
    gate_started: Instant,
) -> Result<ArmOutcome> {
    // The *test* build of the kernel, not the ordinary one: this sweep is what
    // the boot's suites exist for, and they are only in the image a
    // `--features selftest` build produces (`utils::build_test_kernel` says
    // why the two cannot be the same artifact).
    let kernel = utils::build_test_kernel(build_dir, profile, arch)?;
    check_hang_instrument(&kernel, arch)?;
    println!();
    let loader = utils::loader_path(profile, arch)?;

    let built = build_user_tests(arch)?;
    println!(
        "user tests ({}): {} programs built",
        arch.name(),
        built.len()
    );

    // Which of them this run boots is the configuration's answer; the group
    // refusal, the selection and the two lines under it are `sweep`'s, because
    // they are questions about `tests.toml` rather than about this machine.
    let config = sweep::load_config()?;
    // The declared-name check: every name in the file has to be answerable by
    // a program this arm built, or it is a stale entry. Both arms build the
    // same std suite since §15.11's last batch deleted the `no_std` one, so
    // the one question is the honest one on both.
    let names: Vec<String> = built.iter().map(|test| test.name.clone()).collect();
    let unmatched = config.unmatched(&names);
    if !unmatched.is_empty() {
        bail!(
            "tests.toml lists {}, which no built test program answers to",
            unmatched.join(", ")
        );
    }
    let plan = sweep::select(
        crate::config::Machine::from(arch),
        &config,
        &built,
        &selection,
    )?;

    // What is left is this arm's own: the payload's channel, the QEMU wiring
    // in `machine.toml`, and a verdict. The disk-counter word is decided here
    // (§10.5): armed only when *this* run stages the program that reads it
    // back - the same question the boot and its payload have to agree on.
    let skipped = plan.skipped.len();
    let staged: Vec<&UserTest> = plan.staged.into_iter().collect();
    if skipped > 0 && selection.only.is_empty() {
        println!(
            "user tests ({}): {skipped} of {} left out by tests.toml",
            arch.name(),
            built.len()
        );
    }
    let diskstat = diskstat_for_staged(staged.iter().map(|test| test.name.as_str()));
    // The runner's budgets are this run's answer, selected for this machine -
    // the same table `test-host` reads, from the same file. They ride the
    // lane's program list itself, one `<name>:<seconds>` entry each
    // (`budgeted_program_list` carries why that is the channel and not a table
    // of its own).
    let guest = match arch {
        Arch::X86_64 => {
            let tar = build_test_initramfs(build_dir, &staged)?;
            boot_archive_lanes(
                build_dir,
                profile,
                &tar,
                diskstat,
                &config,
                &staged,
                tui,
                selection.only.is_empty(),
            )?
        }
        Arch::Aarch64 => boot_disk_lanes(
            build_dir,
            &kernel,
            &loader,
            arch,
            diskstat,
            &config,
            &staged,
            tui,
            selection.only.is_empty(),
        )?,
    };

    // One report per arm, built once and rendered by one renderer: the plain
    // text here and the dashboard during the run cannot disagree about what
    // happened, because they read the same values.
    let total_millis = gate_started.elapsed().as_millis() as u64;
    let report = arm_report(
        arch,
        &staged,
        &guest,
        diskstat,
        total_millis,
        tui::previous_total(build_dir, arch.name()),
    );
    if quote_host {
        stage1.join()?;
    }
    print!("\n{}", tui::text(&report));
    if verbose {
        print!("{}", tui::verbose_lines(&report));
    }
    let ok = report.ok;
    if ok && selection.only.is_empty() {
        tui::record_total(build_dir, arch.name(), total_millis)?;
    }
    Ok(ArmOutcome {
        ok,
        failures: report
            .failures
            .iter()
            .map(|failure| failure.name.clone())
            .collect(),
    })
}

/// The host stage's own totals, summed out of cargo's `test result:` lines - one
/// per crate, and the line a reader scrolls past. The report quotes the sum
/// because the interesting number is "how many host tests ran", not which crate
/// they were in; a crate with no tests contributes a zero like any other.
fn host_totals(text: &str) -> (usize, usize) {
    let mut passed = 0usize;
    let mut failed = 0usize;
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("test result: ") else {
            continue;
        };
        let rest = rest
            .trim_start_matches("ok.")
            .trim_start_matches("FAILED.")
            .trim();
        for part in rest.split(';') {
            let mut words = part.split_whitespace();
            let (Some(count), Some(kind)) = (words.next(), words.next()) else {
                continue;
            };
            let Ok(count) = count.parse::<usize>() else {
                continue;
            };
            match kind {
                "passed" => passed += count,
                "failed" => failed += count,
                _ => {}
            }
        }
    }
    (passed, failed)
}

/// The structural check that belongs ahead of the compiler: a `#[cfg(test)]`
/// module whose file only a `target_os = "none"` build reaches has never run,
/// and nothing else in this pipeline would ever say so (`NOTES.md` §11.2 Step F,
/// the V-11 class). Cheap enough to run on every sweep - it reads `src/*.rs`
/// and matches attributes - and loud when it fires, because the alternative is
/// a test count that looks like coverage.
fn check_target_gates() -> Result<()> {
    println!("Target gates: every test module is one the host compiles");
    let dead = crate::gates::dead_host_tests(&utils::project_root()?)?;
    if dead.is_empty() {
        return Ok(());
    }
    for test in &dead {
        eprintln!(
            "  {}:{} is inside `{}`, which no host build compiles",
            test.file.display(),
            test.line,
            test.gated_by
        );
    }
    bail!(
        "{} test module(s) can never run; host-compile the file or move the pins \
         to a program that boots (NOTES.md §11.2 Step F)",
        dead.len()
    );
}

/// The third structural check: a critical section is a mask, not a lock, so a
/// `critical_section::Mutex` outside the two single-owner exceptions is the
/// cross-core aliasing shape the four-core port measured. Textual, like the
/// other two, and it runs on every sweep (`docs/notes/17-smp-deferral.md`).
fn check_masked_mutex() -> Result<()> {
    println!("Target gates: a critical section is a mask, not a lock");
    let found = crate::gates::masked_mutex_uses(&utils::project_root()?)?;
    if found.is_empty() {
        return Ok(());
    }
    for use_ in &found {
        eprintln!("  {}:{} {}", use_.file, use_.line, use_.text);
    }
    bail!(
        "{} use(s) of `critical_section::Mutex`; it masks this core and excludes \
         no other, so a datum two cores can reach through one aliases - use \
         `Locked`/`RefLock`/`SpinLock` (docs/notes/17-smp-deferral.md)",
        found.len()
    );
}

/// The fault entries' structural check: each takes the dump claim exactly once.
/// `b471c051` and `d76478e5` each added the call to the same two entries, so the
/// second call lost its own claim and halted the faulting core before it read
/// `ESR_EL1`: the report and the test build's record were unreachable, and a
/// stalled gate lane showed a core in the claim's `wfi` loop with nothing on the
/// wire (`docs/notes/17-smp-deferral.md`).
fn check_fault_claim() -> Result<()> {
    println!("Target gates: an aarch64 fault entry claims its report once");
    let claims = crate::gates::fault_claims(&utils::project_root()?)?;
    let mut wrong = 0;
    for claim in &claims {
        if claim.calls != 1 {
            eprintln!(
                "  arch/src/arch/aarch64/vectors.rs:{} {} takes {} claim(s)",
                claim.line, claim.entry, claim.calls
            );
            wrong += 1;
        }
    }
    if wrong > 0 {
        bail!(
            "{} fault entry(ies) do not take exactly one dump claim; the second \
             call loses its own claim and halts before the report \
             (docs/notes/17-smp-deferral.md)",
            wrong
        );
    }
    Ok(())
}

/// The other structural check, and the same kind of blindness: a test opening in
/// the boot's own code is a *word* - a command-line marker, a run-time feature
/// ask, an `M*` string - so nothing in the toolchain notices one coming back.
/// Seven files and a text match, which is cheap enough to run on every sweep
/// (`NOTES.md` §15.19 for the mechanism, §15.24 for the vocabulary).
fn check_boot_openings() -> Result<()> {
    println!("Target gates: the boot has no test opening");
    let openings = crate::gates::test_openings(&utils::project_root()?)?;
    if openings.is_empty() {
        return Ok(());
    }
    for opening in &openings {
        eprintln!(
            "  {}:{} {}: {}",
            opening.file, opening.line, opening.what, opening.code
        );
    }
    bail!(
        "{} test opening(s) in the boot's own code; whether a kernel carries tests \
         is the build's to say, not a word's or a run-time check's (NOTES.md §15.19)",
        openings.len()
    );
}

/// The fifth structural check: the documentation library has a ceiling.
///
/// A document library that only grows stops being read, and nothing in the
/// toolchain ever notices a `§N.M` section being appended to forever. The gate
/// and its reasoning are [`crate::gates::doc_budget`]'s; this is only the
/// report, which has to say what to *do* - an over-budget library with no named
/// exit is a rule people learn to work around.
fn check_doc_budget() -> Result<()> {
    println!("Target gates: the documentation library is within its budget");
    let over = crate::gates::doc_budget(&utils::project_root()?)?;
    if over.is_empty() {
        return Ok(());
    }
    for row in &over {
        eprintln!(
            "  {}: {} lines (ceiling {})",
            row.file, row.lines, row.ceiling
        );
        if let Some(bytes_ceiling) = row.byte_ceiling {
            eprintln!(
                "      and {} bytes (ceiling {bytes_ceiling}): a few long lines are \
                 still a wall of prose - compress the rows, keep the rules",
                row.bytes
            );
        }
    }
    bail!(
        "documentation is over budget; the honest answers are to cut a section that \
         repeats itself or records a measurement the code no longer has, to compress \
         a row to its symptom + rule + note pointer, to move a superseded section to \
         docs/notes/archive/, or to split a file that has outgrown its phase \
         (AGENTS.md \u{a7}7, `cargo xtask test`)"
    );
}

/// The sixth structural check: a comment may not carry a rule the compiler
/// could. The gate and its reasoning are
/// [`crate::gates::caller_obligations`]'s; this is the report, which says what
/// to do about one.
fn check_caller_obligations() -> Result<()> {
    println!("Target gates: comments do not carry caller obligations a type could");
    let found = crate::gates::caller_obligations(&utils::project_root()?)?;
    if found.len() <= crate::gates::CALLER_OBLIGATION_CEILING {
        if found.len() < crate::gates::CALLER_OBLIGATION_CEILING {
            println!(
                "  {} obligation(s), below the ceiling {} - lower \
                 CALLER_OBLIGATION_CEILING in xtask/src/gates.rs",
                found.len(),
                crate::gates::CALLER_OBLIGATION_CEILING
            );
        }
        return Ok(());
    }
    eprintln!(
        "  {} comment(s) state an obligation on their caller (ceiling {}):",
        found.len(),
        crate::gates::CALLER_OBLIGATION_CEILING
    );
    for row in found.iter().take(40) {
        eprintln!("    {}:{}  {}", row.file, row.line, row.text);
    }
    bail!(
        "a comment is carrying a rule the code could enforce; make it a type, a \
         refusal or a pin (the round of 2026-12-05 turned four this way), or \
         raise CALLER_OBLIGATION_CEILING in xtask/src/gates.rs in the same \
         commit with the measurement that says why a type cannot express it"
    );
}

/// A source file's size, measured in **code** rather than lines.
///
/// The policy is `docs/notes/11-architectural-debt.md` §11.1.11's: split by
/// responsibility, not by line count - so this check fails only past a ceiling
/// no single responsibility has reached, and *reports* the files between the
/// warn and the ceiling that are one responsibility by design. The reasoning
/// is [`crate::gates::source_sizes`]'s.
/// `docs/BUGS.md` is the one place a bug is looked up, so its rows have to stay
/// true: IDs unique, open rows anchored, and the anchor still naming the defect.
///
/// The alternative this replaces is the grep: 76 open-defect markers over 43
/// files, none of them saying which were already fixed.
fn check_bug_registry() -> Result<()> {
    println!("Target gates: the bug registry is one list, and its anchors are real");
    let (unanchored, stale, rows) = crate::gates::bug_registry(&utils::project_root()?)?;
    if unanchored.is_empty() && stale.is_empty() {
        println!("  {} bug row(s), every open one anchored", rows.len());
        return Ok(());
    }
    for row in &unanchored {
        eprintln!("  docs/BUGS.md:{}: {}", row.line, row.why);
        let _ = &row.id;
    }
    for row in &stale {
        eprintln!("  {} at {}:{} - {}", row.id, row.file, row.line, row.why);
    }
    bail!(
        "a bug row is not true: {} unanchored, {} stale. Fix the row or move it to \
         the Fixed section with the commit that closed it - a list read as the \
         answer to `what is broken` may not carry a pointer that lies",
        unanchored.len(),
        stale.len()
    );
}

fn check_source_sizes() -> Result<()> {
    println!("Target gates: a source file holds one responsibility, not several");
    let (over, warn) = crate::gates::source_sizes(&utils::project_root()?)?;
    for row in &warn {
        println!(
            "  {}: {} code lines (warn {}): one responsibility by design, or the \
             next file to split by it",
            row.file, row.code, row.ceiling
        );
    }
    if over.is_empty() {
        return Ok(());
    }
    for row in &over {
        eprintln!(
            "  {}: {} code lines (ceiling {}): split it by responsibility",
            row.file, row.code, row.ceiling
        );
    }
    bail!(
        "a source file holds more than one subsystem's concerns; split it by \
         responsibility - the shape `sched/runtime/`, `syscall/linux/fs/`, \
         `drivers/drm/` and `vfs/ext4/` were given - and see \
         docs/notes/11-architectural-debt.md §11.1.11 for why the count is code \
         and not lines"
    );
}

/// The three shapes `AGENTS.md` §3/§4 named that the tree must not spell
/// again, each with its own measurement behind it.
///
/// One report for all three because they share a shape - a line a reviewer has
/// to remember not to write - and one failing verdict because the answer is the
/// same for each: a `critical_section::Mutex` is the lock that hands a second
/// core the same `RefMut`, a tick-built deadline is the aarch64 freeze, and an
/// underscored pid is a door answering about the caller instead of its subject.
/// The gates and their reasoning are
/// [`crate::gates::critical_section_mutex`], [`crate::gates::tick_relative_deadlines`]
/// and [`crate::gates::unindexed_pid_binds`].
fn check_forbidden_shapes() -> Result<()> {
    println!("Target gates: the shapes three measured defects had cannot be spelled");
    let root = utils::project_root()?;
    let mut bad: Vec<&str> = Vec::new();
    for (what, found) in [
        (
            "critical_section::Mutex",
            crate::gates::critical_section_mutex(&root)?,
        ),
        (
            "tick-relative deadline",
            crate::gates::tick_relative_deadlines(&root)?,
        ),
        ("unindexed pid", crate::gates::unindexed_pid_binds(&root)?),
    ] {
        if found.is_empty() {
            continue;
        }
        eprintln!("  {} forbidden {} shape(s):", found.len(), what);
        for row in found.iter().take(40) {
            eprintln!("    {}:{}  {}", row.file, row.line, row.text);
        }
        bad.push(what);
    }
    if bad.is_empty() {
        return Ok(());
    }
    bail!(
        "a line spells a shape a measured defect had ({}): a cross-core lock is \
         Locked/RefLock, a wait's deadline is a since_boot_nanos instant, and a \
         pid is resolved rather than discarded - see AGENTS.md §3/§4 and the \
         gate's own doc for the measurement each guards",
        bad.join(", ")
    );
}

/// The fourth structural check, and the one this repository paid the most for:
/// a citation that names a directory git does not carry.
///
/// Measured 2026-11-28 before the repair: 613 distinct probe paths cited from
/// `src/`, `arch/`, `crates/`, `xtask/` and `user/`, and **430 of them no
/// longer existed on any disk** — `build/scratch/` was empty and 947 citations
/// named it. A comment reading "measured, see `build/scratch/bus/g.c`" is not
/// stale documentation; it is a sentence shaped like evidence that a reader
/// cannot tell from evidence, which is why the repair was to *keep* the probes
/// (`docs/notes/probes/`) rather than to delete the citations.
fn check_citations() -> Result<()> {
    println!("Target gates: every citation names a file the repository carries");
    let dangling = crate::gates::dangling_citations(&utils::project_root()?)?;
    if dangling.is_empty() {
        return Ok(());
    }
    for c in &dangling {
        eprintln!("  {}:{} cites `{}`", c.file, c.line, c.cited);
    }
    bail!(
        "{} citation(s) point into a directory git ignores - a probe that still \
         measures something is kept in docs/notes/probes/ and cited there, and one \
         whose number is already written down is cited by its `§N.M` section \
         (docs/notes/probes/README.md)",
        dangling.len()
    );
}

/// The third structural check, and the same species as the two above: a claim
/// in a document that nothing re-measures. `docs/uapi/` states the inventory's
/// invariant as "what matters is *arms = rows*: a syscall landing without a row
/// here is the review finding" - and on 2026-11-12 that sentence was false in
/// both directions (three arms with no row, two rows naming numbers that are not
/// syscalls). A document that says how it should be checked, beside a check
/// nobody runs, is how that happens.
///
/// It costs two file reads, so it belongs beside the other two: cheap enough for
/// every sweep, loud when it fires.
fn check_syscall_inventory() -> Result<()> {
    println!("Target gates: the syscall inventory covers every dispatch arm");
    let drift =
        crate::gates::syscall_inventory(&utils::project_root()?).map_err(|e| anyhow::anyhow!(e))?;
    if drift.is_empty() {
        return Ok(());
    }
    for item in &drift {
        eprintln!("  §{}: {}", item.section, item.what);
    }
    bail!(
        "{} row(s) of disagreement between the dispatch and docs/uapi/01-syscall-table.md; \
         a served call without a row is the review finding that document exists to make \
         (AGENTS.md §4, `cargo xtask test`)",
        drift.len()
    );
}

/// The fourth structural check, and the same species again: a file that looks
/// like a fuzz target and compiles never. A target is a `[[bin]]` - cargo
/// builds targets, not files - so a `fuzz_targets/foo.rs` with no block beside
/// it is coverage that does not exist, and the converse (a `[[bin]]` whose
/// `path` names nothing) stops the whole workspace building with a message
/// about a path rather than a shape.
///
/// Cheap by construction - two directory walks and one TOML scan - so it runs
/// beside the sweeps. The build-and-run half is [`run_fuzz_workspace`], which
/// spawns cargo and therefore lives with the other stage-1 invocations.
fn check_fuzz_targets_declared() -> Result<()> {
    println!("Target gates: every fuzz target file has a `[[bin]]` block");
    let drift = crate::gates::fuzz_targets_declared(&utils::project_root()?)
        .map_err(|e| anyhow::anyhow!(e))?;
    if drift.is_empty() {
        return Ok(());
    }
    for item in &drift {
        eprintln!("  {}", item.what);
    }
    bail!(
        "{} fuzz target(s) declared and on disk disagree; a file no `[[bin]]` names is \
         compiled by nothing (AGENTS.md §3 rule 2)",
        drift.len()
    );
}

/// The arch-independent kernel, tested on the host. `--target` is explicit
/// because the root `.cargo/config.toml` defaults every cargo command to the
/// bare-metal target, and the host tests are the opposite of that.
/// Every leaf crate under `crates/`, by package name.
///
/// The host unit tests are run one `-p` at a time because the root
/// `.cargo/config.toml` defaults every cargo command to a bare-metal target, and
/// `--workspace` would try to build the kernel for the host too. That makes this
/// list a place a test can disappear into: a leaf crate added without a line
/// here is compiled, but its tests never run, and the gate keeps reporting a
/// green number that silently means less than it did. `mpos-fdt` was in exactly
/// that state - eight tests, never run. [`tests::every_leaf_crate_is_tested`]
/// pins the list against the directory, so this is the last time.
///
/// The same list is walked twice: once for the unit tests and once for the
/// doctests, which `--doc` cannot be combined with `--lib` to reach (cargo
/// refuses to mix a documentation target with a target selection). A package
/// named here is therefore exercised as both, which is deliberate - a leaf
/// crate's doc examples are as much a pin as its `#[cfg(test)]` module.
const LEAF_CRATES: &[&str] = &[
    "mpos-err",
    "mpos-bootinfo",
    "mpos-vm",
    "mpos-abi",
    "mpos-date",
    "mpos-binfmt",
    "mpos-cred",
    "mpos-uts",
    "mpos-pidns",
    "mpos-timens",
    "mpos-userns",
    "mpos-seccomp",
    "mpos-blk",
    "mpos-pci",
    "mpos-term",
    "mpos-ahci",
    "mpos-nvme",
    "mpos-sdhci",
    "mpos-usb",
    "mpos-gpu",
    "mpos-irq",
    "mpos-evdev",
    "mpos-uinput",
    "mpos-fdt",
    "mpos-acpi",
    "mpos-link",
    "mpos-ext4",
    "mpos-contracts",
    "mpos-spin",
];

fn run_unit_tests() -> Result<String> {
    let root = utils::project_root()?;
    let mut text = String::new();

    text.push_str("Unit tests: the kernel and its leaf crates (host)\n");
    let mut cmd = Command::new("cargo");
    cmd.args([
        "test",
        "--lib",
        "--target",
        "x86_64-unknown-linux-gnu",
        "-p",
        "mpos",
    ]);
    for crate_name in LEAF_CRATES {
        cmd.arg("-p").arg(crate_name);
    }
    cmd.current_dir(&root);
    text.push_str(&run_captured(&mut cmd, "the kernel's host unit tests")?);

    // The doctests are the same contracts again, as the examples a reader of
    // the source meets: every fenced block in `src/` and `crates/*/src` is
    // compiled and run, so an example that has drifted from the function it
    // documents fails the gate instead of misinforming the next reader. They
    // are a second invocation because `--doc` cannot be combined with `--lib`,
    // and the package list is the host suite's own - a leaf crate added for the
    // unit tests is covered here too, and [`tests::every_leaf_crate_is_tested`]
    // keeps that list honest.
    text.push_str("Doc tests: the kernel and its leaf crates (host)\n");
    let mut cmd = Command::new("cargo");
    cmd.args([
        "test",
        "--doc",
        "--target",
        "x86_64-unknown-linux-gnu",
        "-p",
        "mpos",
    ]);
    for crate_name in LEAF_CRATES {
        cmd.arg("-p").arg(crate_name);
    }
    cmd.current_dir(&root);
    text.push_str(&run_captured(&mut cmd, "the kernel's host doctests")?);

    // The user suite's *host* (glibc) build: the same programs the sweeps build
    // for musl, compiled a second time against a different `libc`. The two
    // disagree about types - `pthread_t` is a pointer on musl and a `u64` on
    // glibc - so a `t-*` program can compile for the machine and not for the
    // `test-host` command's target. That happened twice (`t-close-range`,
    // `t-userfaultfd`) and both gates stayed green, because nothing built the
    // glibc half: `cargo xtask test-host` is where the break surfaced, and it is
    // not the gate. This makes the gate pay the one build that can see it.
    text.push_str("Build: the user suite for the host (glibc)\n");
    let mut cmd = Command::new("cargo");
    cmd.args([
        "build",
        "--target",
        "x86_64-unknown-linux-gnu",
        "-p",
        "mpos-user-tests",
    ])
    .current_dir(&root);
    text.push_str(&run_captured(&mut cmd, "the host user suite's build")?);

    // The fuzz workspace: its own workspace, so no stage of this gate has ever
    // built it, and on 2026-11-12 eight of its twenty-two targets had been
    // broken for a month without one red lane (`docs/notes/` §1.4's lesson in
    // its own shape, §3.29 for what running it then found).
    //
    // Two things are asked, because they are different claims and only the
    // second one costs anything: every declared target **builds**, and every
    // built target **survives its corpus**. The second is what found the ext4
    // defect - compiling had been the whole of what anyone checked, and the
    // first four hundred runs of a repaired target panicked.
    //
    // Instrumented (sancov) because the cost is the same 13 s as a plain build
    // and an uninstrumented libFuzzer run answers `exec/s: 0` with "no
    // interesting inputs" - a smoke test wearing a fuzz run's clothes. Corpus
    // directories are copied into `build/` first: libFuzzer appends to whatever
    // corpus it is given, and the repo's seeds are inputs, not scratch space.
    text.push_str("Build and run: the fuzz workspace (host)\n");
    text.push_str(&run_fuzz_workspace(&root)?);

    // The lints, ratcheted: every crate in the tree, measured against the
    // counts recorded in `xtask/src/clippy.rs`, and `cargo fmt --check` over
    // both workspaces. This is the step `AGENTS.md` §2 has always named and
    // nothing ever ran - `grep -rn clippy xtask/src/*.rs` answered nothing
    // until 2026-11-13, and the command was red on `src/net/socket.rs` when
    // anyone thought to ask.
    //
    // In stage 1 rather than in the cheap checks above because it spawns
    // cargo six times: a check that costs 8 s cold per machine arm is not one
    // that belongs ahead of the sweeps, and the artefacts it reads are the
    // ones the sweeps are building anyway. Warm, on a tree the gate has just
    // built, it is under a second per arm (measured 2026-11-13: 124-155 ms).
    text.push_str(&crate::clippy::gate(&root)?);
    text.push_str(&crate::clippy::check_formatting(&root)?);

    text.push_str("Unit tests: xtask\n");
    let mut cmd = Command::new("cargo");
    cmd.args([
        "test",
        "--target",
        "x86_64-unknown-linux-gnu",
        "-p",
        "mpos-xtask",
    ])
    .current_dir(&root);
    text.push_str(&run_captured(&mut cmd, "xtask's unit tests")?);

    Ok(text)
}

/// The one fuzz-workspace invocation, in the same shape as the host suite: it
/// is stage 1's, it is captured, and it refuses a non-zero exit.
///
/// `fuzz/` declares `[workspace]` of its own - the kernel's
/// `[build] target = x86_64-unknown-none` cannot link a libFuzzer binary - so
/// every command here passes `--target` and a `CARGO_TARGET_DIR` under
/// `build/`, which is also what keeps its artefacts out of the kernel's.
fn run_fuzz_workspace(root: &Path) -> Result<String> {
    const SANCOV: &str = "-Cpasses=sancov-module \
        -Cllvm-args=-sanitizer-coverage-level=4 \
        -Cllvm-args=-sanitizer-coverage-inline-8bit-counters \
        -Cllvm-args=-sanitizer-coverage-pc-table \
        -Cllvm-args=-sanitizer-coverage-trace-compares \
        -Cdebug-assertions=on";

    let fuzz = root.join("fuzz");
    let target_dir = root.join("build").join("fuzz-target");
    let scratch = root.join("build").join("fuzz-run");

    let mut cmd = Command::new("cargo");
    cmd.args(["build", "--bins", "--target", "x86_64-unknown-linux-gnu"])
        .current_dir(&fuzz)
        .env("CARGO_TARGET_DIR", &target_dir)
        .env("RUSTFLAGS", SANCOV);
    let mut text = run_captured(&mut cmd, "the fuzz workspace's build")?;

    // Where cargo put them. The triple level is cargo's own; the `debug/`
    // directly under `CARGO_TARGET_DIR` holds only bookkeeping.
    let bin_dir = target_dir.join("x86_64-unknown-linux-gnu").join("debug");

    // One entry per declared target, read from the manifest rather than from
    // the directory, so a target that failed to produce a binary is a failure
    // here instead of a name that quietly never ran.
    let manifest = fs::read_to_string(fuzz.join("Cargo.toml")).context("fuzz/Cargo.toml")?;
    let mut names: Vec<String> = Vec::new();
    for line in manifest.lines() {
        let Some(rest) = line.trim().strip_prefix("path = \"fuzz_targets/") else {
            continue;
        };
        let Some(name) = rest.strip_suffix(".rs\"") else {
            continue;
        };
        names.push(name.to_string());
    }
    names.sort();

    // The runs happen in `build/`, so a `crash-<hash>` or a grown corpus
    // lands there rather than in the tree the next person reviews.
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch).with_context(|| format!("{}", scratch.display()))?;

    let runs_dir = scratch.join("run");
    fs::create_dir_all(&runs_dir).with_context(|| format!("{}", runs_dir.display()))?;

    let mut seeded = 0usize;
    let mut smoke = 0usize;
    let mut failed: Vec<String> = Vec::new();
    for name in &names {
        let binary = bin_dir.join(name);
        if !binary.is_file() {
            failed.push(format!("{name}: the build produced no binary"));
            continue;
        }
        let seeds = fuzz.join("seeds").join(name);
        // A seeded target gets its corpus executed; the rest get a short bare
        // run, which reaches the empty and smallest inputs only. The two are
        // counted apart in the log because they are different claims, and a
        // count that mixed them would read as more coverage than there is.
        let (args, kind) = if seeds.is_dir() {
            let corpus = scratch.join("corpus").join(name);
            let _ = fs::remove_dir_all(&corpus);
            copy_dir(&seeds, &corpus)
                .with_context(|| format!("copying {} into build/", seeds.display()))?;
            seeded += 1;
            (
                vec!["-runs=0".to_string(), corpus.display().to_string()],
                "corpus",
            )
        } else {
            smoke += 1;
            (vec!["-runs=200".to_string()], "smoke")
        };
        let mut cmd = Command::new(&binary);
        cmd.args(&args).current_dir(&runs_dir);
        if let Err(e) = run_captured(&mut cmd, &format!("fuzz target {name} ({kind})")) {
            failed.push(format!("{name}: {e}"));
        }
    }

    text.push_str(&format!(
        "fuzz workspace: {} target(s) built; {seeded} corpus run(s), {smoke} smoke run(s)\n",
        names.len()
    ));
    if !failed.is_empty() {
        for f in &failed {
            text.push_str(&format!("  {f}\n"));
        }
        bail!(
            "{} of {} fuzz target(s) did not build or did not survive their input; a target \
             that cannot run is coverage the gate does not have (AGENTS.md §3 rule 2, \
             `docs/notes/` §3.29)",
            failed.len(),
            names.len()
        );
    }
    Ok(text)
}

/// A small recursive copy, for the seed corpora. `std` has no one-call version
/// and the trees are two or three files deep at most.
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("{}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("{}", from.display()))? {
        let entry = entry?;
        let path = entry.path();
        let dest = to.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &dest)?;
        } else {
            fs::copy(&path, &dest)
                .with_context(|| format!("{} -> {}", path.display(), dest.display()))?;
        }
    }
    Ok(())
}

/// Run `cmd` to completion, keeping its output for the caller to print when it
/// is ready, and refusing a non-zero exit with the last lines of that output.
///
/// The capture exists because stage 1 runs in a thread beside stage 2 (see
/// [`run_tests`]): the point is to keep the two streams from being written at
/// once, not to hide the output - the caller prints every byte of it, in order,
/// at the point where a reader would have expected it before the overlap.
fn run_captured(cmd: &mut Command, what: &str) -> Result<String> {
    let output = cmd
        .output()
        .with_context(|| format!("Failed to run {what}"))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        let tail: Vec<&str> = text.lines().rev().take(40).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        bail!("{what} failed:\n{}", tail.join("\n"));
    }
    Ok(text)
}

/// One user test program: its name (what appears on a verdict line) and the
/// built binary.
#[derive(Clone)]
pub(crate) struct UserTest {
    pub(crate) name: String,
    pub(crate) binary: PathBuf,
}

/// This machine stages a *path*: the binary is copied into the test initramfs
/// from where cargo left it. The name is the only part `sweep` needs, which is
/// what lets the choice of programs be one implementation.
impl sweep::TestProgram for UserTest {
    fn name(&self) -> &str {
        &self.name
    }
}

/// Builds the user test crate for `arch` and returns what it produced.
///
/// One build for both machines - the same crate, the same `src/bin`, the
/// machine's own musl target - because the two sweeps run the same suite
/// (§15.11's last batch deleted the `no_std` crate that used to split them).
/// What differs is only where the stage finds the bytes, which is the
/// caller's question and not this function's.
///
/// The walk is over the crate's own `src/bin`, not over the output directory:
/// the sources are the contract, and a source whose binary never appeared is
/// the one failure this must not stage around (`AGENTS.md` §5's trap). A file
/// beside the binary that cargo also writes - the `.d` dep-info - starts with
/// `t-` too, and staging one makes the runner exec a text file and report
/// `exit=127`, which reads like a broken program rather than a broken
/// payload - so a staged payload is the ELF magic, checked, not the name.
fn build_user_tests(arch: Arch) -> Result<Vec<UserTest>> {
    let root = utils::project_root()?;
    let mut cmd = Command::new("cargo");
    cmd.args([
        "build",
        "--release",
        "-p",
        "mpos-user-tests",
        "--target",
        arch.musl_target(),
    ])
    .current_dir(&root);
    utils::run_quiet(&mut cmd, "the user tests")?;

    let out = target_dir()?.join(format!("{}/release", arch.musl_target()));
    let mut tests = Vec::new();
    collect_user_tests(&root.join("user/tests/src/bin"), &out, &mut tests)?;
    tests.sort_by(|a, b| a.name.cmp(&b.name));
    if tests.is_empty() {
        bail!(
            "no {} test program was built under {} - the sweep would have \
             reported a green zero",
            arch.name(),
            out.display()
        );
    }
    Ok(tests)
}

/// Find every test program under `src_dir`, recursing into subdirectories,
/// and answer the one binary per source the build must have produced.
///
/// The walk covers subdirectories because the suite is grouped by subsystem
/// under `src/bin/` (one explicit `[[bin]]` per program), and the binary keeps
/// the file's name either way: that is what a `/bin/t-*` run and the verdict
/// line are keyed on.
pub(crate) fn collect_user_tests(
    src_dir: &Path,
    out_dir: &Path,
    tests: &mut Vec<UserTest>,
) -> Result<()> {
    for entry in
        fs::read_dir(src_dir).with_context(|| format!("Failed to read {}", src_dir.display()))?
    {
        let source = entry?.path();
        if source.is_dir() {
            collect_user_tests(&source, out_dir, tests)?;
            continue;
        }
        if source.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let name = source.file_stem().unwrap().to_string_lossy().to_string();
        let binary = out_dir.join(&name);
        if !binary.exists() {
            bail!("The build produced no binary for {name}");
        }
        let magic = fs::read(&binary)
            .with_context(|| format!("Failed to read the built binary for {name}"))?;
        if !magic.starts_with(b"\x7fELF") {
            bail!("The build produced no ELF for {name} - its payload is not a program");
        }
        tests.push(UserTest { name, binary });
    }
    Ok(())
}

fn target_dir() -> Result<PathBuf> {
    utils::target_dir()
}

/// Packs the test initramfs: the ordinary one (busybox and the Alpine
/// baselayout the tests read files from), with every test binary in `/bin` and
/// a `/init` that runs them instead of pivoting into a root filesystem.
///
/// The ordinary initramfs is built through the `initramfs` command - as a
/// subprocess of this executable, because that command knows how to take root
/// for its chroot step and hand the tree back; from here the archive is
/// unpacked as an ordinary user.
fn build_test_initramfs(build_dir: &Path, tests: &[&UserTest]) -> Result<PathBuf> {
    let self_exe = std::env::current_exe().context("Failed to find the xtask executable")?;
    // The base initramfs only needs the privileged `initramfs` command when it
    // is actually out of date - that command takes root for its `chroot` step,
    // and a fresh archive needs no such thing. Building it unconditionally
    // would demand a password even when there is nothing to rebuild.
    if crate::initramfs::needs_rebuild(build_dir, Arch::X86_64)? {
        let status = Command::new(&self_exe)
            .arg("initramfs")
            .status()
            .context("Failed to run the initramfs command")?;
        if !status.success() {
            bail!("The initramfs did not build");
        }
    }

    // The programs ride the archive's *tail*, not a repacked copy of the Alpine
    // tree: each staged binary is appended as its own ustar member after the
    // base archive's terminator. A second copy of the whole base would be paid
    // twice - once in host bytes, once in the guest's ramfs charge, whose limit
    // is a quarter of its RAM (§10.4) - and the x86_64 sweep's 2 GiB leaves
    // room for neither a doubled 70 MB nor the file `t-fill-ramfs` fills with.
    // The boot's tar reader recognizes a member by its `ustar` magic and stops
    // at anything else (`src/vfs/tar.rs`), so a tail written after the base's
    // data - with the base's zero-block terminator removed - is one stream to
    // it; the appended members carry the same `ustar` format and numeric-zero
    // owner/group the pack below always did. The runner
    // script still rides as its own member, written here rather than copied
    // from a staging tree.
    // §10.5's ext4 fixture rides only when this run stages the programs that
    // read it. It costs 80 MiB unpacked (the pattern file plus the filesystem's
    // own geometry), which the x86_64 sweep's ramfs budget - a quarter of its
    // 2 GiB (§10.4) - absorbs with room; a plain sweep pays it because both
    // instruments are in the default list, and a selection that left them out
    // (`--groups`, or a membership edit in tests.toml) leaves the tail alone.
    // The member is named absolutely because that is how the boot's tar reader
    // spells an absolute path; the disk arm's entry drops the slash for the
    // same guest answer from its own channel shape.
    let mut extra: Vec<(&str, PathBuf)> = Vec::new();
    if tests
        .iter()
        .any(|test| test.name == "t-ext4-mount" || test.name == "t-diskbench")
    {
        let image = crate::disk::build_ext4_image(build_dir)?;
        extra.push((DISKSTAT_FIXTURE_MEMBER, image));
    }
    let extra_refs: Vec<(&str, &Path)> = extra
        .iter()
        .map(|(name, path)| (*name, path.as_path()))
        .collect();
    let tar = build_dir.join("test-initramfs.tar");
    append_test_members(
        &crate::initramfs::archive_path(build_dir, Arch::X86_64),
        &tar,
        tests,
        &extra_refs,
    )?;

    let _ = fs::metadata(&tar)?.len();
    Ok(tar)
}

/// One ustar header block: the shape `src/vfs/tar.rs` parses, spelled here
/// because the writer and the reader must agree on it byte for byte.
fn ustar_header(name: &str, mode: u32, size: u64) -> [u8; 512] {
    let mut h = [0u8; 512];
    // The name fits - every test program is `/bin/t-<word>` - but refuse to
    // silently truncate it rather than mis-stage a payload.
    assert!(name.len() < 100, "member name too long for ustar: {name}");
    // A plain fn item borrows the buffer mutably on each call and gives the
    // borrow back; a closure captured one borrow for its whole life, which is
    // how the first draft built a header whose every field was zero.
    fn field<const N: usize>(h: &mut [u8; N], at: usize, text: &str) {
        let bytes = text.as_bytes();
        h[at..at + bytes.len()].copy_from_slice(bytes);
        // Fixed-width octal fields are zero-padded by their format below; text
        // fields get a NUL terminator and nothing else, which every reader
        // accepts.
        h[at + bytes.len()] = b'\0';
    }
    field(&mut h, 0, name);
    let mode_text = format!("{mode:07o}");
    field(&mut h, 100, &mode_text);
    field(&mut h, 108, "0000000"); // uid
    field(&mut h, 116, "0000000"); // gid
    let size_text = format!("{size:011o}");
    field(&mut h, 124, &size_text);
    field(&mut h, 136, "00000000000"); // mtime 0
    field(&mut h, 148, ""); // chksum placeholder: eight spaces below
    h[148..156].fill(b' ');
    // typeflag: regular file.
    h[156] = b'0';
    field(&mut h, 157, ""); // linkname
    field(&mut h, 257, "ustar");
    h[262] = b'\0';
    field(&mut h, 263, "00"); // version
    write_checksum(&mut h);
    h
}

/// Fill a header block's chksum field the way every tar reader verifies it:
/// the sum of the whole block *with the eight checksum bytes themselves read
/// as spaces*. Shared by the writer above and the rename below, because a
/// checksum computed over the old field is wrong in exactly one byte-group
/// and GNU tar calls the result "does not look like a tar archive".
fn write_checksum(block: &mut [u8]) {
    block[148..156].fill(b' ');
    let sum: u32 = block.iter().map(|&b| b as u32).sum();
    let digits = format!("{sum:07o}\0");
    block[148..156].copy_from_slice(digits.as_bytes());
}

/// One tar octal field: ASCII-octal digits, terminated by NUL or whitespace,
/// accepted left-padded or not. `src/vfs/tar.rs`'s rule, copied verbatim so the
/// writer here and the reader in the kernel agree on every byte they parse.
fn octal(field: &[u8]) -> Option<u64> {
    let text = core::str::from_utf8(field).ok()?;
    let text = text.trim_end_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    let text = text.trim_start();
    if text.is_empty() {
        return None;
    }
    u64::from_str_radix(text, 8).ok()
}

/// Walk `bytes` as a ustar stream, calling `at_header` with each header block.
///
/// The same walk `src/vfs/tar.rs` makes: a header block, then its data rounded
/// up to 512; two all-zero blocks end it; a block that is neither parses no
/// further. Shared by the rename below and by any future tail edit so the two
/// readers of this format cannot drift from each other.
fn for_each_header(bytes: &mut [u8], mut at_header: impl FnMut(&mut [u8]) -> bool) {
    let mut at = 0usize;
    while at + 512 <= bytes.len() {
        let header = &mut bytes[at..at + 512];
        if header.iter().all(|&b| b == 0) {
            return; // the terminator
        }

        // A member whose size field cannot be parsed stops the walk rather
        // than letting it land mid-data and read a payload block as a header.
        let Some(size) = octal(&header[124..136]) else {
            return;
        };
        let done = at_header(header);
        if done {
            return;
        }
        // The reader's own rule (`src/vfs/tar.rs`): the data is `size` bytes,
        // rounded up to a block.
        at += 512 + (size as usize).div_ceil(512) * 512;
    }
}

/// Rewrite the base archive's `./init` header's name field to `./init.boot`.
///
/// A name-only edit: the checksum covers the header with its chksum field read
/// as spaces, so recomputing it here is the whole of the work. Anything that
/// parses the result - GNU `tar`, this kernel's reader - sees the same bytes
/// under a different name. Answers whether the rename happened.
fn rename_root_init(bytes: &mut [u8]) -> bool {
    let mut renamed = false;
    for_each_header(bytes, |header| {
        if header[156] != b'0' {
            return false; // keep walking; only regular files can collide
        }
        // The name is a C string: byte-for-byte the six characters and their
        // terminator, which a `starts_with` would answer for `./initial` too.
        if header[..7] == *b"./init\0" {
            // "./init.boot" is eleven bytes and the field holds a hundred, so
            // one copy does it - writing byte 11 by hand left byte 10's `t`
            // out of place and renamed nothing while claiming it did.
            header[0..11].copy_from_slice(b"./init.boot");
            header[11] = 0;
            write_checksum(header);
            renamed = true;
            return true; // one /init; stop the walk
        }
        false
    });
    renamed
}

/// Write `base` plus one ustar member per staged program into `out`.
///
/// The base archive is copied unchanged and its trailing zero blocks are kept:
/// `src/vfs/tar.rs` stops at two consecutive all-zero blocks, so the appended
/// members simply continue the walk. Two final zero blocks close the stream,
/// which is also what a GNU `tar -tvf` answers when asked to list the result.
/// `extra` rides after the programs as plain members — the ext4 fixture's path
/// and bytes — so one archive carries everything the test boot reads.
fn append_test_members(
    base: &Path,
    out: &Path,
    tests: &[&UserTest],
    extra: &[(&str, &Path)],
) -> Result<()> {
    use std::io::{BufWriter, Write};
    let mut w = BufWriter::new(
        fs::File::create(out).with_context(|| format!("Failed to create {}", out.display()))?,
    );
    let mut base_bytes =
        fs::read(base).with_context(|| format!("Failed to read {}", base.display()))?;
    if !rename_root_init(&mut base_bytes) {
        bail!(
            "the base initramfs carries no ./init to move aside; rebuild it \
             (`cargo xtask initramfs`) before staging programs"
        );
    }
    // The base's own end-of-archive pair is dropped: the tail continues the
    // same member stream, and one terminator closes the whole thing below.
    while base_bytes.ends_with(&[0u8; 512]) {
        base_bytes.truncate(base_bytes.len() - 512);
    }
    w.write_all(&base_bytes)?;
    // The base's own `/init` - the switch-root script the *session* boot runs -
    // is moved aside in the copy below, because `src/vfs/tar.rs` refuses a
    // second regular file of the same name outright (`Exists` stops the unpack,
    // and the boot treats a stopped unpack as a broken archive). Renaming it to
    // `init.boot` keeps it inspectable on the payload while leaving `/init` free
    // for the runner, which is the one member whose bytes changed since the old
    // staging tree overwrote it. Programs ride after both.
    let init = TEST_INIT.as_bytes();
    let header = ustar_header("./init", 0o755, init.len() as u64);
    w.write_all(&header)?;
    w.write_all(init)?;
    w.write_all(&vec![0u8; (512 - init.len() % 512) % 512])?;
    for test in tests {
        let bytes =
            fs::read(&test.binary).with_context(|| format!("Failed to stage {}", test.name))?;
        let header = ustar_header(&format!("./bin/{}", test.name), 0o755, bytes.len() as u64);
        w.write_all(&header)?;
        w.write_all(&bytes)?;
        let pad = (512 - bytes.len() % 512) % 512;
        w.write_all(&vec![0u8; pad])?;
    }
    for (name, path) in extra {
        let bytes = fs::read(path).with_context(|| format!("Failed to stage {name}"))?;
        let header = ustar_header(name, 0o644, bytes.len() as u64);
        w.write_all(&header)?;
        w.write_all(&bytes)?;
        let pad = (512 - bytes.len() % 512) % 512;
        w.write_all(&vec![0u8; pad])?;
    }
    w.write_all(&[0u8; 1024])?;
    w.flush()?;
    Ok(())
}

/// ... of the test initramfs. busybox is driven by absolute path
/// because the archive's applet links are the only ones it has; every program
/// matching `/bin/t-*` is a test, and `poweroff -f` is what ends the run -
/// the kernel answers `reboot(RB_POWER_OFF)` with QEMU's debug exit.
///
/// Which programs are in `/bin` at all *is* the test selection: the guest has
/// no opinion about which tests it runs, it runs what it was given, so
/// `tests.toml` decides the sweep simply by deciding what is staged here. A
/// sweep with more than one lane then narrows it once more per guest through
/// `mpos.tests=` on that lane's command line, which is the same "runs what it
/// was given" rule one level down.
///
/// Both machines run this one script. The second machine stages the same
/// programs onto its *disk* rather than into the archive (its boot pivots onto
/// a root filesystem, so that is where a payload has to sit), but the runner,
/// the protocol and the selection are one implementation - which is why this
/// constant is readable from `disk` rather than private to this file.
pub(crate) const TEST_INIT: &str = r#"#!/bin/sh
# mpos self-test: run every test program in /bin, then end the machine.

/bin/busybox mount -t proc     proc     /proc
/bin/busybox mount -t sysfs    sysfs    /sys
/bin/busybox mount -t devtmpfs devtmpfs /dev
/bin/busybox mount -t tmpfs    tmpfs    /tmp

# /dev/pts is a filesystem of its own, not a directory devtmpfs hands out:
# an unmounted one leaves /dev/pts/<n> absent, so a pty test opens its slave
# as EBADF and then blocks for ever on a master nobody writes to. Linux's
# init mounts it here, and so does this one.
/bin/busybox mount -t devpts devpts /dev/pts

# The host share, mounted where the runner's payload reads it. The *kernel*
# does not mount it - a mount belongs to the owner of the tree it lands on, and
# on this machine that is this runner (the distribution's initramfs script
# mounts the same share on the root it promotes, which is why the mount here is
# allowed to fail: on that machine the share is already there, and a second
# mount over the same point is either the same device twice or an honest
# refusal this script has nothing to do about). An empty source is this
# kernel's spelling for "the share the bus exported", so no tag is copied here.
/bin/busybox mkdir -p /mnt/share
/bin/busybox mount -t 9p '' /mnt/share || echo "test init: no host share to mount"

# The socket tests talk to QEMU's user-network stack, which only answers at
# its fixed addresses once the interface is up and carries the address slirp
# expects of the guest. The kernel brings eth0 up with that address and route
# already; the commands run for the boot that does not have them, and
# `|| true` keeps one that does from failing on the "File exists" the
# netlink write side now honestly answers.
/bin/busybox ip link set eth0 up || true
/bin/busybox ip addr add 10.0.2.15/24 dev eth0 || true
/bin/busybox ip route add default via 10.0.2.2 || true

# musl's resolver asks 127.0.0.1 when /etc/resolv.conf is absent - a socket
# nothing in this machine answers, so every lookup ends `Try again` and
# t-stdresolve fails 0/20. The address QEMU's user-mode network *does*
# answer is 10.0.2.3, which forwards to the host's own resolver; the test
# boot has no rootfs to carry the file, so it is written here.
echo "nameserver 10.0.2.3" > /etc/resolv.conf

pass=0
fail=0
# One program's budget, in seconds, rides the program list itself: an entry is
# `<name>:<seconds>`. The built-in below is the answer for an entry the harness
# did not budget - a hand boot that edits `mpos.tests`, or a program the list
# somehow misses. It is the shipped `tests.toml` value, which is why the pin in
# this file's tests compares it against `config::DEFAULT_TEST_TIMEOUT_SECS`.
#
# Why a program needs one at all: a test that blocks on something the machine
# does not answer used to hold the lane until its 900-second deadline, and every
# program staged after it never ran. Killing it at its own budget keeps the
# failure named (`=== FAIL <name> timeout=Ns`) and lets the rest of the lane
# answer, which is the difference between one red test and a sweep that says
# nothing.
#
# **Why the budget rides the list and not a table of its own** - the shape this
# had first: a line-at-a-time `read` loop over `<name> <seconds>` lines makes
# busybox's ash ask the kernel for one `read(2)` per *byte*, and in this guest each of those is a 9P
# `Tread` whose reply buffer is 128 KiB (`src/vfs/p9.rs`'s `call()`). Measured
# 2026-10-27 on the x86_64 arm with the code unchanged and only the table's
# content differing, 215 programs green both runs: **64.2 s of sweep against
# 9.6 s**, i.e. ~1.5 s added to every program. The list is parsed once per boot
# already, so the budgets cost no reads at all.
TEST_TIMEOUT=120
# t-stdargs is the one test that pins the argument vector itself: it wants
# argv to be exactly `t-stdargs one two three`, and the bare word is
# load-bearing - a path there ("/bin/t-stdargs") is a different argv[0]
# than the PATH lookup a shell hands it. Everything else runs as-is.
#
# busybox's `timeout` answers 128+signal when it had to kill the program; with
# `-s KILL` that is 137, which is what tells a timeout apart from a program's
# own non-zero exit. The process group is not widened: the suite's own forked
# children are its to wait for, and the sweep's lane deadline still bounds a
# leak.
run_test() {
    name=${1##*/}
    secs=${2:-$TEST_TIMEOUT}
    # A budget that is not a number must not reach `timeout ''`: the applet then
    # refuses the number and the program never runs. A list entry without
    # `:seconds` lands here too - `${entry#*:}` is then the name itself.
    case "$secs" in
        ''|*[!0-9]*) secs=$TEST_TIMEOUT ;;
    esac
    echo "=== RUN $name"
    if [ "$name" = "t-stdargs" ]; then
        (cd /bin && PATH=/bin /bin/busybox timeout -s KILL "$secs" t-stdargs one two three)
    else
        /bin/busybox timeout -s KILL "$secs" "$1"
    fi
    rc=$?
    if [ "$rc" -eq 0 ]; then
        echo "=== PASS $name"
        pass=$((pass + 1))
    elif [ "$rc" -eq 137 ]; then
        echo "=== FAIL $name timeout=${secs}s"
        fail=$((fail + 1))
    else
        echo "=== FAIL $name exit=$rc"
        fail=$((fail + 1))
    fi
}

# Which programs this boot runs, and each one's budget. A sweep with more than
# one lane hands each guest its own subset, and the list travels on one of two
# channels: the kernel command line (`mpos.tests=t-a:120,t-b:300,...`) on the
# machine whose payload is the boot archive itself, and - below the word, which
# wins - a `mpos.tests` file on the host share for the machine whose payload is
# a disk it boots. The file is why the second machine's lane media can be
# cached at all: the medium carries the *whole* payload, its stamp names nothing
# about which lane boots it, and the deal - re-dealt from fresh cost
# measurements on every run - moves only a file the next boot reads. A boot with
# neither the word nor the file runs everything staged, which is one lane and
# also what a hand boot of a test image does. The list is read here, in the
# runner, and not by the kernel: whether a machine runs tests is the image's
# to say (`docs/notes/` §15.19), and this only chooses among programs the
# image already carries.
#
# Each entry is `<name>:<seconds>`, and the budget rides the list because the
# list is the one thing already read once per boot - a separate budget file
# made the runner re-read and re-scan a table for every program (the `TEST_TIMEOUT`
# block above carries that measurement). An entry without `:seconds` is still a
# program to run: `run_test` falls back to the built-in for it.
want=""
for word in $(cat /proc/cmdline); do
    case "$word" in
        mpos.tests=*) want=$(echo "${word#mpos.tests=}" | tr ',' ' ') ;;
    esac
done
if [ -z "$want" ] && [ -f /mnt/share/mpos.tests ]; then
    want=$(cat /mnt/share/mpos.tests | tr ',' ' ')
fi
if [ -n "$want" ]; then
    for entry in $want; do
        name=${entry%%:*}
        secs=${entry#*:}
        run_test "/bin/$name" "$secs"
    done
else
    for t in /bin/t-*; do
        run_test "$t" "$TEST_TIMEOUT"
    done
fi
echo "=== SUMMARY pass=$pass fail=$fail"
echo "=== END"
/bin/busybox poweroff -f
"#;

/// The boot word that arms §10.5's disk-counter protocol, with its leading
/// space: empty when the run does not stage the instrument. The kernel reads
/// this exact word (`src/board/flow.rs`'s `DISKSTAT_WORD`), and the two files
/// cannot share one definition - xtask is a host binary and the kernel is the
/// thing booted - so [`tests::the_diskstat_word_matches_the_kernels_constant`]
/// pins them against each other instead.
const DISKSTAT_ON: &str = " mpos.diskstat";

/// The program list one lane's boot reads, each entry carrying its own budget:
/// `<name>:<seconds>`, comma separated - the shape and the channel [`TEST_INIT`]
/// already parses (`mpos.tests=` on the kernel command line, or a `mpos.tests`
/// file on the share, for the machine whose payload is a disk).
///
/// **Why the budget rides the list rather than a table of its own**, which is
/// the shape this had first: the runner looked each program up in a second
/// share file with a `while read` loop, and busybox's ash asks the kernel for
/// one `read(2)` per *byte* - 3448 of them per program against a table of one
/// line per staged program here. In this guest every one of those is a 9P
/// `Tread` (one virtio round trip, one in flight) whose reply buffer is a fresh
/// `PROPOSED_MSIZE` - 128 KiB - allocation in `src/vfs/p9.rs`'s `call()`.
/// Measured 2026-10-27 on the x86_64 arm, same code, only the table's content
/// differing, 215 programs green in both runs: **64.2 s of sweep against
/// 9.6 s**, i.e. ~1.5 s added to every program and the gate's lane budget undone.
/// The list is parsed once per boot already, so budgets on it cost no reads.
///
/// Every program a lane was dealt is written by name rather than only the
/// overrides, so the guest never has to reproduce the precedence rule in
/// [`crate::config::TestConfig::timeout_secs`]; a name the list somehow misses
/// (a hand boot that edits it) gets [`TEST_INIT`]'s built-in.
fn budgeted_program_list(
    names: &[String],
    config: &crate::config::TestConfig,
    machine: crate::config::Machine,
) -> String {
    names
        .iter()
        .map(|name| format!("{}:{}", name, config.timeout_secs(machine, name)))
        .collect::<Vec<_>>()
        .join(",")
}

/// Where §10.5's ext4 fixture lands inside either machine's payload - the same
/// path on both machines, which is what lets `t-ext4-mount` open one name here
/// regardless of whose sweep it is in. The x86_64 ramfs unpack turns the member
/// `/dev-sda-fs.img` into exactly this file (a leading slash is how its reader
/// names an absolute path); the aarch64 medium stages the bytes under the same
/// name because an ext4 tree is already rooted - the same guest answer from two
/// channel shapes.
///
/// **At the root, and deliberately not under `/dev`**, which is where the first
/// draft put it. Both boots mount a `devtmpfs` over `/dev` - the x86_64 runner's
/// script does it (and the second machine's initramfs chain before it) - so a
/// payload file unpacked into `/dev` is shadowed the moment that mount lands.
/// Measured on the pair's first gate run: the harness staged the fixture and both
/// programs reported it missing (`ENOENT`), because the bytes existed in the
/// payload and in nobody's `/dev`. The root is not a mountpoint on either
/// machine.
const DISKSTAT_FIXTURE_MEMBER: &str = "/dev-sda-fs.img";

/// The fixture's name as a *disk* entry: the member above without the absolute
/// slash, spelled out rather than derived so
/// [`tests::both_payload_channels_lay_the_fixture_at_one_path`] compares two
/// literals instead of a value against itself. Both arms push through this one
/// constant.
const DISKSTAT_FIXTURE_ENTRY: &str = "dev-sda-fs.img";

/// §10.5's disk-counter protocol: the boot word, armed when this run's staged
/// set actually contains `t-diskbench`.
///
/// The arming is a *boot word* (`mpos.diskstat` on the kernel command line), and
/// this is the only place that decides whether to put it there - asked of the
/// *staged list itself*, which both arms have by the time they write a boot
/// line, and which the fixture staging above reads the same question from. The
/// pairing is what makes it honest: a boot armed while nothing reads the
/// counters back is a machine whose `uname` answers a private shape for no
/// reason. A name moved out of the default group in `tests.toml` leaves the
/// staged set, un-arms the sweep with no other edit, and drops the 80 MiB
/// fixture with it: the instrument leaves no half-state behind.
///
/// The `staged` iterator yields whatever shape the arm keeps its names in.
fn diskstat_for_staged<'a>(mut staged: impl Iterator<Item = &'a str>) -> &'static str {
    if staged.any(|name| name == "t-diskbench") {
        DISKSTAT_ON
    } else {
        ""
    }
}

/// How many guests one sweep boots at once: one per host core, up to six.
///
/// `MPOS_TEST_LANES` overrides it outright (`1` is the sweep this command ran
/// before lanes existed, and it is what a host with one core and no KVM gets).
///
/// The ceiling is a measurement (2026-10-21, `docs/notes/` §15.94), taken with
/// the waits of §15.93 in place and the costs of §15.94's own table in hand -
/// the same 192 programs, the whole command, warm:
///
/// | lanes | gate |
/// |---|---|
/// | 1 | 28.15 s (serial, the §15.93 measurement) |
/// | 4 | 8.13 s |
/// | 6 | 6.45 s |
///
/// Past six the *fixed* parts of every lane take over: a guest's own boot
/// (2.1 s - OVMF plus unpacking the 91 MiB archive) and `t-udpblock`'s 3.2 s,
/// which waits on §10.5's ARP-release window by design (`src/net/socket.rs`'s
/// `DRAIN_WAIT_MS`) and cannot be shortened. One per core rather than a flat
/// six because a lane is a whole machine (a vCPU, and `machine.toml`'s memory
/// as its ceiling): a container with two cores gets two, and the sweep is
/// sleep-bound enough that fewer lanes cost time rather than hanging.
fn lane_count(staged: usize) -> usize {
    let asked = std::env::var("MPOS_TEST_LANES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|cores| cores.get())
                .unwrap_or(1)
                .min(6)
        });
    lane_count_in(asked, staged)
}

/// What a requested count turns into. Three rules, and the third is the one a
/// person meets: a sweep cannot boot *no* machine (`0` is a typo for the serial
/// sweep, not for a run with nothing in it), and it cannot boot more lanes than
/// it has programs - a lane with nothing in it boots a machine to run none.
fn lane_count_in(asked: usize, staged: usize) -> usize {
    asked.clamp(1, staged.max(1))
}

/// How many cores lane `index` boots.
///
/// Every lane stays one core *except lane 0*, which boots the machine
/// `machine.toml` names for `cargo xtask run` (the status board's "what a
/// person is booted into"). The split is deliberate:
///
/// * a lane of one core is the machine the whole suite was pinned and measured
///   on, so a program's own verdict does not change meaning because the host had
///   a spare CPU (`docs/notes/` §15.54);
/// * and lane 0 is the *only* machine that can catch a multi-core defect, which
///   the one-core sweep structurally cannot see. Measured 2026-12-08: the
///   mask-only placement rule in `may_run_on` wedged two of three four-core
///   `cargo xtask run` boots and stranded a task on the virtio-blk mailbox,
///   while `cargo xtask test` was green because every lane was one core
///   (`docs/notes/` §6.213). A gate that never boots what a person boots cannot
///   report on it.
///
/// The count is a *floor* question, not a preference: a program that needs one
/// core still gets a correct answer on four (the suite's own `t-procstat`
/// asserts the core number is in the affinity set rather than a literal), and
/// the deal already keeps lane 0's program count ordinary. A lane whose machine
/// cannot start that many cores is the architecture's own business - the second
/// machine boots four as the first does.
fn lane_cpus(index: usize) -> u32 {
    if index == 0 { DEFAULT_LANE_CPUS } else { 1 }
}

/// The core count lane 0 boots when nothing overrides it: four, QEMU's own
/// `machine.toml` value on this host, so the gate's multi-core machine is the
/// one a session boots rather than a number invented here.
const DEFAULT_LANE_CPUS: u32 = 4;

/// Deal the staged programs across `lanes` lanes, heaviest first, each to the
/// lane that is carrying the least.
///
/// A *count* deal is not a balance. Measured on the first lane sweep
/// (2026-10-21, `docs/notes/` §15.94): forty-eight programs each, and the lanes
/// took 8.95 s, 4.32 s, 6.95 s and 6.59 s, because the costs are not spread by
/// the alphabet - `t-udpblock` waits on §10.5's ARP-release window *by design*
/// and `t-waitid`/`t-wait-eintr`/`t-wait4` each wait on §15.93's budget, and
/// three of those four landed in one lane. Longest-processing-time first is
/// what a *measured* cost turns into an even split (the same 192 programs would
/// then cost 4.96/4.99/5.00/4.97 s in the model beside that measurement).
///
/// The costs are the previous run's, read from [`cost_path`] and written by the
/// run that measured them, so nothing here is a host's number written into the
/// tree: a program the table does not name costs nothing and is dealt last,
/// which puts it on the least-loaded lane - the deal is always a partition, and
/// a stale hint can only make it less even, never wrong.
fn deal_lanes(names: &[&str], costs: &BTreeMap<String, u64>, lanes: usize) -> Vec<Vec<String>> {
    let mut order: Vec<(&str, u64)> = names
        .iter()
        .map(|name| (*name, cost_of(costs, name)))
        .collect();
    // Heaviest first, and by name inside a weight so the deal is a function of
    // the staged set and the table rather than of the order they were read in.
    order.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0)));

    let mut dealt: Vec<Vec<String>> = (0..lanes).map(|_| Vec::new()).collect();
    let mut load = vec![0u64; lanes];
    for (name, cost) in order {
        // Load first, and the lane's *count* as the tie-break. With a table the
        // count never decides anything a cost has not already decided; without
        // one (the first sweep on a tree) every cost is zero and the count is
        // what keeps the deal even instead of pouring everything into lane 0.
        let lane = (0..lanes)
            .min_by_key(|lane| (load[*lane], dealt[*lane].len()))
            .expect("a sweep has at least one lane");
        load[lane] += cost;
        dealt[lane].push(name.to_string());
    }
    dealt
}

/// The least a program is charged, measured or not: the poll's own beat
/// (`qemu::capture_many` reads each lane's log every 20 ms).
///
/// A window shorter than the beat reads as zero milliseconds, and zero is not
/// what a program costs - every one of them is a fork, an exec, its own lines
/// on the wire and its exit. Charging the resolution is both the honest lower
/// bound and what keeps the deal even: measured on 2026-10-21, 71 of 192
/// programs came out at zero, and with a zero weight every one of them was
/// dealt to whichever lane the table called free - the run that measured this
/// put 96 programs in one lane and one in another. The total is unaffected
/// (16625 ms of measured work either way); what the floor buys is the *shape*
/// (§15.94).
const COST_FLOOR_MS: u64 = 20;

/// What a program weighs in the deal: what the last run measured it at, or the
/// floor - for a name the table does not know as much as for one it calls
/// free.
fn cost_of(costs: &BTreeMap<String, u64>, name: &str) -> u64 {
    costs
        .get(name)
        .copied()
        .unwrap_or(COST_FLOOR_MS)
        .max(COST_FLOOR_MS)
}

/// Where the sweep keeps what each program cost it, one `name<TAB>ms` per line.
///
/// Written by every green run and read by the next one, and it is the *only*
/// consumer of the numbers: a program's own verdict never reads this file. That
/// is what keeps a hint from becoming a contract - deleting it costs a less
/// even deal, not a different sweep.
fn cost_path(build_dir: &Path, arch: Arch) -> PathBuf {
    build_dir.join(format!("test-costs-{}.tsv", arch.name()))
}

/// The cost table, or an empty one when there is none yet (the first sweep on a
/// tree, or one whose file was removed). A line that does not parse is skipped
/// rather than fatal for the same reason: this is a hint, and a hint that has
/// gone bad must not be able to fail a sweep.
fn read_costs(build_dir: &Path, arch: Arch) -> BTreeMap<String, u64> {
    let Ok(text) = fs::read_to_string(cost_path(build_dir, arch)) else {
        return BTreeMap::new();
    };
    text.lines()
        .filter_map(|line| {
            let (name, millis) = line.split_once('\t')?;
            Some((name.trim().to_string(), millis.trim().parse().ok()?))
        })
        .collect()
}

/// The staged programs a sweep did not time, named.
///
/// A run that timed fewer programs than it staged leaves the cost table alone
/// (its costs are the costs of a run that lost a program), and the *next* run
/// therefore still deals from the table that has no entry for them. The count
/// says that much; the names say where to look. A program goes untimed when its
/// `=== RUN` line never arrives as a line of its own - a diagnostic printed
/// without a trailing newline glues it to the instrument before it, and the poll
/// only records lines that start with `=== ` (`docs/notes/` §15.98, which is
/// the reading this report was made to name).
fn untimed<S: AsRef<str>>(names: &[S], measured: &BTreeMap<String, u64>) -> Vec<String> {
    names
        .iter()
        .filter(|name| !measured.contains_key(name.as_ref()))
        .map(|name| name.as_ref().to_string())
        .collect()
}

fn write_costs(build_dir: &Path, arch: Arch, costs: &BTreeMap<String, u64>) -> Result<()> {
    let mut text = String::new();
    for (name, millis) in costs {
        text.push_str(&format!("{name}\t{millis}\n"));
    }
    let path = cost_path(build_dir, arch);
    fs::write(&path, text).with_context(|| format!("Failed to write {}", path.display()))
}

/// What each program cost its lane, out of the lines the poll marked.
///
/// The protocol's own pair: `=== RUN <name>` opens a window, `=== PASS <name>`
/// or `=== FAIL <name>` closes it. A window still open at the end is dropped -
/// a program that never answered has no cost worth dealing by - and re-running
/// a program inside one lane would keep the last window, which is the one whose
/// verdict the sweep read.
fn measure_costs(progress: &[(u64, String)]) -> BTreeMap<String, u64> {
    let mut costs = BTreeMap::new();
    let mut open: Option<(String, u64)> = None;
    for (millis, line) in progress {
        if let Some(name) = line.strip_prefix("=== RUN ") {
            open = Some((name.trim().to_string(), *millis));
            continue;
        }
        if !line.starts_with("=== PASS ") && !line.starts_with("=== FAIL ") {
            continue;
        }
        if let Some((name, started)) = open.take() {
            costs.insert(name, millis.saturating_sub(started));
        }
    }
    costs
}

/// The sweep's own summary line, summed over lanes that each printed one.
///
/// `None` when any lane printed no summary: a lane that did not reach the end
/// of its programs is not a lane whose passes can be added to the others', and
/// answering a total anyway would be the one thing the sweep must never do -
/// report a green number for a run that did not happen. The caller turns the
/// `None` into a failed run.
#[cfg(test)]
fn combined_summary(lanes: &[String]) -> Option<String> {
    let (mut pass, mut fail) = (0u64, 0u64);
    for lane in lanes {
        let summary = sweep::verdict(lane).summary?;
        let field = |key: &str| {
            summary
                .split_whitespace()
                .find_map(|word| word.strip_prefix(key))
                .and_then(|value| value.parse::<u64>().ok())
        };
        pass += field("pass=")?;
        fail += field("fail=")?;
    }
    Some(format!("pass={pass} fail={fail}"))
}

/// Put `from` at `to` without a second copy when the filesystem allows it.
///
/// The tar one sweep stages is tens of megabytes and every lane boots the same
/// one; QEMU only reads it. A hard link is the whole copy, and on a filesystem
/// that refuses one (a different mount, a FAT directory) the copy is what the
/// single-lane sweep always did.
fn link_or_copy(from: &Path, to: &Path) -> Result<()> {
    if fs::hard_link(from, to).is_ok() {
        return Ok(());
    }
    fs::copy(from, to)
        .map(|_| ())
        .with_context(|| format!("Failed to stage {} at {}", from.display(), to.display()))
}

/// One lane's assembled boot: the directory its artefacts live in, the QEMU
/// command the poll will spawn, and the wire it will write.
struct LaneJob {
    command: Command,
    log: PathBuf,
}

/// The lane deal both machines' sweeps share: the measured costs, the split,
/// and the two lines that explain it.
///
/// One function because the question is the machine's only in the costs it
/// reads; the split itself is `deal_lanes`, which does not know a payload from
/// an architecture. The two arms used to carry byte-identical copies of this.
fn plan_lanes(build_dir: &Path, arch: Arch, names: &[&str]) -> Vec<Vec<String>> {
    let costs = read_costs(build_dir, arch);
    let dealt = deal_lanes(names, &costs, lane_count(names.len()));
    println!(
        "test {}: {} program(s) over {} lane(s), dealt from {} measured cost(s)",
        arch.name(),
        names.len(),
        dealt.len(),
        costs.len()
    );
    dealt
}

/// Spawn one lane's QEMU and hand its command to the poll.
///
/// The two arms differ in the *arguments* they build, never in how a lane is
/// started: one QEMU process, its stderr inherited so a machine that refuses to
/// start says so, its stdout quiet because the wire is a file.
fn push_lane(arch: Arch, _index: usize, args: Vec<String>, log: PathBuf, jobs: &mut Vec<LaneJob>) {
    let mut command = Command::new(arch.qemu_binary());
    command.args(&args);
    command.stdout(std::process::Stdio::null());
    command.stderr(std::process::Stdio::inherit());
    jobs.push(LaneJob { command, log });
}

/// Boots the test initramfs in QEMU - one machine per lane - and answers the
/// combined exit status, the whole wire in lane order, and the summary summed
/// over the lanes.
///
/// The boot disk is QEMU's virtual FAT: the loader and the test initramfs are
/// served out of a plain directory, so no image needs creating and no privilege
/// is needed to write it. **Everything a machine writes is that machine's own**:
/// its ESP directory, its firmware variable store (OVMF writes it at boot), its
/// SATA image (the path `machine_args` derives from the ESP's directory), its
/// 9p share and the console socket inside it, and its serial file. The one
/// shared byte range is the tar, hard-linked and read-only, because a second
/// copy of tens of megabytes is paid once per lane for nothing.
#[allow(clippy::too_many_arguments)] // the payload path plus the run's selections
fn boot_archive_lanes(
    build_dir: &Path,
    profile: &str,
    tar: &Path,
    diskstat: &str,
    config: &crate::config::TestConfig,
    staged: &[&UserTest],
    tui: bool,
    learn_costs: bool,
) -> Result<Guest> {
    let names: Vec<&str> = staged.iter().map(|test| test.name.as_str()).collect();
    let dealt = plan_lanes(build_dir, Arch::X86_64, &names);
    let loader = utils::loader_path(profile, Arch::X86_64)?;

    let mut jobs: Vec<LaneJob> = Vec::with_capacity(dealt.len());
    for (index, lane_names) in dealt.iter().enumerate() {
        let dir = build_dir.join(format!("test-lane-x86_64-{index}"));
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        let esp = dir.join("esp");
        fs::create_dir_all(esp.join("EFI/BOOT"))?;
        fs::copy(&loader, esp.join("EFI/BOOT/BOOTX64.EFI"))?;
        link_or_copy(tar, &esp.join("initramfs.tar"))?;
        // `console=ttyS0` makes the serial wire this boot's only console, so
        // every line the harness reads is the whole of what the machine said -
        // there is no second console to be missing it on.
        //
        // `mpos.tests=` is the lane's program list, each entry `<name>:<seconds>`
        // - the budget rides the list because the list is the one thing the
        // runner already reads once per boot (`budgeted_program_list` carries the
        // measurement that made a second table the wrong shape). The *runner*
        // reads it out of `/proc/cmdline`; the kernel does not read it, and the
        // rule that whether a machine runs tests is the image's to say (§15.19)
        // is untouched - this word only chooses among programs the image already
        // carries, which is what makes a lane a second guest of one sweep rather
        // than a second sweep.
        let entries = budgeted_program_list(lane_names, config, crate::config::Machine::X86_64);
        fs::write(
            esp.join("mpos.cmdline"),
            format!("console=ttyS0{diskstat} mpos.tests={entries}\n"),
        )?;

        // Per lane, in the order the reasons matter:
        //  * the firmware's variable store - OVMF writes it;
        //  * the SATA disk - laid fresh before every sweep because the suite
        //    writes to it (`t-ahci` a sector, §10.5's pair a whole filesystem)
        //    and "known state" has to mean this run's;
        //  * the 9p share and its console socket - `machine_args` binds the
        //    socket inside the share, so a second QEMU fails the bind before
        //    its guest boots;
        //  * the serial file the verdict is read from.
        let (firmware, vars) = qemu::write_firmware_vars(&dir, Arch::X86_64)?;
        crate::disk::reset_sata_image(&dir)?;
        // The NVMe namespace is laid fresh for the same reason: `t-nvme`
        // writes sectors and claims what is around them.
        crate::disk::reset_nvme_image(&dir)?;
        // And the eMMC card, for `t-sd`'s own writes.
        crate::disk::reset_sd_image(&dir)?;
        let share = utils::lay_p9_share(&dir.join("9p-share"))?;
        let log = dir.join("serial.log");
        let esp = esp.canonicalize()?;

        let mut config = crate::config::QemuConfig::load_default(Arch::X86_64)?;
        // A test boot never needs the host vsock bus, and claiming `guest-cid=3`
        // collides with any VM already running on this host - a second lane
        // included: a second guest claiming a live CID aborts QEMU before the
        // guest starts (`docs/notes/` §13.28). Leave it off here; `run` keeps it.
        config.vsock = false;
        // The core count is `lane_cpus`' answer on this arm as on the other: one
        // core per lane except lane 0, which boots the multi-core machine a
        // session boots so a placement defect cannot pass a gate that never
        // boots one (`docs/notes/` §6.213).
        config.cpus = std::env::var("MPOS_CPUS")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| lane_cpus(index));
        // And the card is the 2D one, whatever `machine.toml` ships. The GL card
        // is what a human boots (`docs/notes/` §7.4), but *this* boot cannot
        // carry it: measured 2026-10-14, the guest half is green and QEMU then
        // dies after the guest wrote its debug exit, SIGSEGV inside the host's
        // own `libgallium` under `egl_cleanup`. A host Mesa teardown crash is
        // not a refusal this kernel could answer, and no run on that card could
        // ever read exit 33. What the suite claims about the card is
        // card-conditional already (`t-virtgpu`), so this pins the same claims.
        config.gpu = "virtio-gpu-pci".to_string();
        let args = qemu::machine_args(
            &config,
            &firmware.code,
            &vars,
            qemu::Boot::Esp(esp),
            &qemu::Console::File(log.display().to_string()),
            &share,
        );
        // `isa-debug-exit` - the port the kernel writes its verdict to - comes
        // with every machine `machine_args` builds.
        push_lane(Arch::X86_64, index, args, log, &mut jobs);
    }

    run_lanes(
        build_dir,
        Arch::X86_64,
        names,
        dealt,
        jobs,
        tui,
        learn_costs,
    )
}

/// Boots the second machine's sweep - one disk medium per lane - through the
/// same lane machinery the first machine's boot runs.
///
/// The payload's channel is the one thing the two machines cannot share: this
/// boot switches root, so its programs and its runner ride the *disk* the lane
/// lays for itself, each lane's medium carrying the full payload with the
/// lane's own `mpos.tests=` word choosing among it. Everything the medium
/// names lands in the lane's own directory - the image, the SATA disk its
/// programs write, the pattern image `check_blk` reads - because two lanes
/// writing one backing file would be one lane's writes in the other's claims.
/// The shared inputs stay shared: the initramfs the medium unpacks is the one
/// archive `build/` already built.
#[allow(clippy::too_many_arguments)] // two paths plus the run's selections
fn boot_disk_lanes(
    build_dir: &Path,
    kernel: &Path,
    loader: &Path,
    arch: Arch,
    diskstat: &str,
    config: &crate::config::TestConfig,
    staged: &[&UserTest],
    tui: bool,
    learn_costs: bool,
) -> Result<Guest> {
    let names: Vec<&str> = staged.iter().map(|test| test.name.as_str()).collect();
    let dealt = plan_lanes(build_dir, arch, &names);

    // The runner is the *shared* one, and it lands at `/sbin/init` because
    // that is the disk's pid-1 chain: the shared initramfs script execs it
    // after the switch on both machines. No in-tree applet farm - the disk's
    // root is the archive the shared `initramfs` pipeline builds, with the
    // full farm laid on top (`sweep_medium`).
    let mut entries: Vec<(&str, &[u8])> = vec![("sbin/init", TEST_INIT.as_bytes())];
    let mut program_bytes: Vec<(String, Vec<u8>)> = Vec::with_capacity(staged.len());
    for test in staged {
        let bytes =
            fs::read(&test.binary).with_context(|| format!("Failed to stage {}", test.name))?;
        program_bytes.push((format!("bin/{}", test.name), bytes));
    }
    for (name, bytes) in &program_bytes {
        entries.push((name.as_str(), bytes.as_slice()));
    }

    // §10.5's fixture rides only when the programs that read it are staged: a
    // sweep without them does not pay 80 MiB of root partition for an image
    // nothing opens. With them, the medium grows to carry it - `mkfs.ext4`
    // answers "no blocks" rather than a warning when the tree overflows the
    // size, and a sweep that dies in the builder reads as a build failure.
    let mut disk_bytes = SWEEP_DISK_BYTES;
    let mut fixture: Option<Vec<u8>> = None;
    if staged
        .iter()
        .any(|test| test.name == "t-ext4-mount" || test.name == "t-diskbench")
    {
        let image = crate::disk::build_ext4_image(build_dir)?;
        let bytes = fs::read(&image)
            .with_context(|| format!("Failed to read the ext4 fixture {}", image.display()))?;
        disk_bytes += bytes.len() as u64 + 16 * 1024 * 1024;
        fixture = Some(bytes);
    }
    let mut entry_bytes: Vec<(String, Vec<u8>)> = Vec::new();
    if let Some(bytes) = &fixture {
        // The same path as the first machine's archive member, without the
        // leading slash: a disk entry is named from the root already. Both
        // channels land it at one guest path, which is what lets one program
        // read either machine (`both_payload_channels_lay_the_fixture_at_one_path`).
        entry_bytes.push((DISKSTAT_FIXTURE_ENTRY.to_string(), bytes.clone()));
        entries.push((
            DISKSTAT_FIXTURE_ENTRY,
            entry_bytes.last().expect("just pushed").1.as_slice(),
        ));
    }

    // The root the kernel is told to switch to, and the consoles it is told
    // it has: both come from the machine's own configuration.
    let rootfs = crate::config::RootfsConfig::load(
        &utils::project_root()?.join(crate::paths::ROOTFS_CONFIG),
        arch,
    )?;
    // The firmware pair, read once; each lane copies the writable store into
    // its own directory, because AAVMF writes it at every boot and two lanes
    // writing one file is one lane's boot state in the other's machine.
    let (firmware, vars0) = qemu::write_firmware_vars(build_dir, arch)?;

    // The command line names the boot, not the lane: which of the staged
    // programs a lane runs rides that lane's own 9p share (`mpos.tests`, read
    // by the shared runner above the mount it already makes). Baking the list
    // in would re-deal the deal into every run's image fingerprint.
    let cmdline = format!(
        "console={} mpos.selftest root={} rootfstype={}{}\n",
        rootfs.serial_port, rootfs.root_device, rootfs.filesystem, diskstat
    );
    // **One** medium, shared by every lane. What goes into it depends only on
    // the payload and the command line above, both identical across lanes;
    // building one per lane was six copies of the same 250 MB image on every
    // cold gate. Each lane boots it through `snapshot=on` (`qemu`'s test arm),
    // so the writes a guest makes land in that lane's private overlay and never
    // in the shared base.
    let medium = crate::disk::sweep_medium(
        build_dir,
        build_dir,
        arch,
        &crate::disk::Boot {
            kernel,
            loader,
            entries: &entries,
            disk_bytes,
            cmdline: &cmdline,
        },
    )?;

    let mut jobs: Vec<LaneJob> = Vec::with_capacity(dealt.len());
    for (index, lane_names) in dealt.iter().enumerate() {
        let dir = build_dir.join(format!("test-lane-{}-{index}", arch.name()));
        fs::create_dir_all(&dir)?;
        // A tree that ran the previous layout still carries a per-lane copy of
        // the medium here; it is shared in `build/` now and nothing reads this
        // one. Drop it (and its staging) instead of paying for six stale
        // 250 MB images beside the logs.
        crate::disk::remove_legacy_lane_medium(&dir, arch);
        // The lane keeps its directory rather than starting clean: the serial log
        // is refreshed (a new run's wire, not the last one's tail) and the
        // firmware variables are copied fresh (AAVMF writes them at every boot,
        // which is why they cannot be one shared file), while the SATA and
        // block-pattern images below are laid fresh in place. The boot medium
        // itself is not here at all any more - it is one file in `build/`,
        // shared by every lane and written through a snapshot.
        let log = dir.join("serial.log");
        let _ = fs::remove_file(&log);
        let vars = dir.join(arch.firmware_vars());
        fs::copy(&vars0, &vars)
            .with_context(|| format!("Failed to stage the firmware vars at {}", vars.display()))?;
        // This lane's private writable disks. The boot medium is shared (above)
        // and written through a snapshot; the SATA disk the programs write and
        // the block pattern a check reads have no snapshot, so they stay beside
        // this lane and are laid fresh here - `images_dir` below points the
        // wiring at them.
        crate::disk::ensure_pattern_image(&dir, arch)?;
        crate::disk::reset_sata_image(&dir)?;

        let share = utils::lay_p9_share(&dir.join("9p-share"))?;
        // The lane's program list, on the one channel the runner reads it from,
        // each entry carrying that program's budget (`<name>:<seconds>`; see
        // `budgeted_program_list` for why the budget rides the list and not a
        // table of its own). It names this lane's subset - and because a budget
        // is a property of the program, the number a lane times a program out
        // at is the same whichever lane dealt it.
        let list = budgeted_program_list(lane_names, config, crate::config::Machine::from(arch));
        fs::write(share.join("mpos.tests"), list)
            .with_context(|| "Failed to stage the lane's program list")?;
        // A test boot never needs the host vsock bus, and every lane claiming
        // the same CID aborts QEMU before its guest starts (`docs/notes/`
        // §13.28) - the same rule the first machine's lanes run under.
        let mut config = crate::config::QemuConfig::load_default(arch)?;
        config.vsock = false;
        // The core count is the sweep's, not the host file's.
        // `machine.toml`'s `qemu.cpus` is what `cargo xtask run` boots a person
        // into, and a lane that inherited it would change the machine the
        // whole suite measures whenever somebody edits that line - a sweep on a
        // four-core guest is not the sweep this suite was pinned on, and the
        // boot's own four-core probes (`smp::*`) say what they need to boot at
        // four, not that every lane must. Measured 2026-12-07: with the second
        // machine's lanes inheriting `qemu.cpus = 4`, every aarch64 lane was a
        // four-core boot, and the first-machine arm (which already said one)
        // and this one were no longer measuring the same machine.
        // `MPOS_CPUS` overrides the sweep's one for a measurement that is about
        // the second core itself (the mask-only ladder): the four-core boot a
        // person gets from `machine.toml` can then be the boot a rung measures
        // without making it the boot every lane measures.
        config.cpus = std::env::var("MPOS_CPUS")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(1);
        // The three disk classes and the USB keyboard ride on PCI here, so
        // their backing files are laid before the lane starts, as the first
        // machine's arm does (`docs/notes/` §15.40/§15.48/§15.51).
        crate::disk::reset_nvme_image(&dir)?;
        crate::disk::reset_sd_image(&dir)?;
        let args = qemu::boot_args(
            arch,
            &config,
            &firmware,
            &vars,
            &medium,
            &dir,
            &qemu::Console::File(log.display().to_string()),
            &share,
            true,
        )?;
        push_lane(arch, index, args, log, &mut jobs);
    }

    run_lanes(build_dir, arch, names, dealt, jobs, tui, learn_costs)
}

/// The half of a lane sweep both machines run: one poll over every lane's
/// QEMU, the live dashboard, the per-program costs, and the verdicts read off
/// the wires. The machines' answers differ in exactly two places, and both
/// are this machine's own constants: the exit that says a lane ended the way
/// its protocol ends, and the path its combined wire lands at.
fn run_lanes(
    build_dir: &Path,
    arch: Arch,
    names: Vec<&str>,
    dealt: Vec<Vec<String>>,
    jobs: Vec<LaneJob>,
    tui: bool,
    learn_costs: bool,
) -> Result<Guest> {
    // One loop for all the lanes (`qemu::capture_many`), one sweep-wide
    // deadline, and the machine's own end-of-run shape (`Machine`). The
    // operator's dashboard runs here too: it gets one `LaneTick` per poll, and
    // `q` in it raises the cancel flag the poll checks.
    let machine = Machine::of(arch);
    let timeout = Duration::from_secs(test_timeout_secs());
    let totals: Vec<usize> = dealt.iter().map(|lane| lane.len()).collect();
    let lane_logs: Vec<PathBuf> = jobs.iter().map(|job| job.log.clone()).collect();
    let mut dashboard = tui::Dashboard::start(tui, arch.name(), totals, lane_logs.clone());
    let cancel = dashboard.cancel();
    let polls: Vec<(Command, PathBuf)> =
        jobs.into_iter().map(|job| (job.command, job.log)).collect();
    let captured = qemu::capture_many(
        polls,
        machine.terminators,
        &["=== "],
        timeout,
        &cancel,
        &mut |ticks| dashboard.tick(ticks),
    )?;
    drop(dashboard);

    let mut measured: BTreeMap<String, u64> = BTreeMap::new();
    for lane in &captured {
        measured.extend(measure_costs(&lane.progress));
    }

    let lanes: Vec<GuestLane> = dealt
        .iter()
        .zip(captured)
        .zip(lane_logs.clone())
        .enumerate()
        .map(|(index, ((names, lane), _log))| GuestLane {
            index,
            names: names.clone(),
            text: lane.log,
            status: lane.status,
            timed_out: lane.timed_out,
            quiet_ms: lane.quiet_ms,
            millis: lane.lane_ms,
        })
        .collect();

    // A lane that ran out of time names its own log: the tail a reader needs is
    // that lane's, and the sweep-wide deadline cannot say which one hung.
    if let Some(lane) = lanes.iter().find(|lane| lane.timed_out) {
        // Two ways a lane produces no verdict, and the difference is the whole
        // reading: a lane that stopped *writing* has hung, and one that only ran
        // past the deadline is slow. The first is stopped in a minute by
        // `capture_many`'s quiet rule (`MPOS_TEST_QUIET`), so a rung of a
        // bisect costs a minute rather than the budget - measured 2026-12-07:
        // the mask-only stop held every rung for its full 2400 s while the log
        // had not grown by a byte.
        let quiet = qemu::quiet_limit_for_display();
        if let Some(quiet_ms) = lane.quiet_ms {
            bail!(
                "lane {} ({} programs) said nothing at all for {} ms and was stopped; the quiet \
                 limit is {} s (`MPOS_TEST_QUIET`); its serial output is at {}",
                lane.index,
                lane.names.len(),
                quiet_ms,
                quiet.as_secs(),
                lane_logs[lane.index].display()
            );
        }
        bail!(
            "lane {} ({} programs) did not finish within {}s; its serial output is at {}",
            lane.index,
            lane.names.len(),
            timeout.as_secs(),
            lane_logs[lane.index].display()
        );
    }

    // Only a run that measured every staged program teaches the next deal; a
    // red run's costs are a broken run's costs and leave the old table alone.
    // A run asked for specific programs (`cargo xtask test t-x`) is not the
    // sweep: its one or two costs would replace the table every later deal
    // reads. Only a full sweep teaches it.
    if learn_costs && measured.len() == names.len() {
        write_costs(build_dir, arch, &measured)?;
    } else if !measured.is_empty() {
        let lost = untimed(&names, &measured);
        println!(
            "test {}: {} of {} programs timed; cost table kept ({})",
            arch.name(),
            measured.len(),
            names.len(),
            lost.join(" ")
        );
    }

    let text: String = lanes
        .iter()
        .map(|lane| {
            format!(
                "--- lane {}: {} programs ---\n{}",
                lane.index,
                lane.names.len(),
                lane.text
            )
        })
        .collect::<Vec<String>>()
        .join("\n");
    // The one stable path every reader knows for this machine's arm
    // (`xtask/README.md`): the sweep's whole wire, lane by lane.
    fs::write(combined_log(build_dir, arch), &text)?;
    Ok(Guest {
        lanes,
        log: text,
        costs: measured,
    })
}

/// How long the guest may run before the harness gives up on it. TCG is slow;
/// KVM is not. `MPOS_TEST_TIMEOUT` overrides, in seconds.
const DEFAULT_TIMEOUT_SECS: u64 = 900;

fn test_timeout_secs() -> u64 {
    std::env::var("MPOS_TEST_TIMEOUT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
}

/// The image size a disk sweep asks for. It is not a fixed number because the
/// payload moves: the std-side programs are ~57 MB today (measured: `mkfs.ext4`
/// answering `无法为 ext2 文件系统分配块` at 64 MiB once §15.11's migration put
/// the instruments on this machine too), and the tree also carries the archive's
/// own busybox/applet farm under `/bin`. This is its number plus room, rather
/// than one every boot pays for - a sweep that overflows its root reads as a
/// build failure, not as a full disk.
const SWEEP_DISK_BYTES: u64 = 96 * 1024 * 1024;

/// The last `count` lines of a lane's wire, for a failure's tail.
fn tail_lines(text: &str, count: usize) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    lines
        .iter()
        .skip(lines.len().saturating_sub(count))
        .map(|line| line.to_string())
        .collect()
}

/// One arm's report, as a value.
///
/// Every claim the gate makes is checked here and becomes a [`Failure`]: each
/// staged program has a verdict, every lane ended the way its machine ends,
/// the runner printed its summary, and the kernel's own suites ran clean. The
/// instrument lines (§10.5's disk counters, §10.4's netstats) are collected as
/// notes when the run asked for them - a run armed for an instrument that left
/// no reading behind is itself a failure, because a green sweep that lost the
/// numbers would read as a measured one.
fn arm_report(
    arch: Arch,
    staged: &[&UserTest],
    guest: &Guest,
    diskstat: &str,
    total_millis: u64,
    previous_millis: Option<u64>,
) -> Report {
    let machine = Machine::of(arch);
    let verdict = sweep::verdict(&guest.log);
    let mut failures: Vec<Failure> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    // The runner sets the machine up before it runs anything (it makes `/tmp`);
    // a setup that failed makes every "failure" below a statement about the
    // harness, not the kernel. It is still a failure - just a named one.
    if let Some(line) = verdict.setup_failed {
        failures.push(Failure {
            name: "runner".into(),
            lane: None,
            reason: format!("could not set the machine up: {line}"),
            tail: Vec::new(),
        });
    }

    // Each staged program: pass, or a named failure with its lane and the
    // program's own last line. A test that never printed `=== PASS` failed,
    // whether it crashed, hung or never ran.
    for test in staged {
        if verdict.passed.contains(&test.name.as_str()) {
            continue;
        }
        let lane = guest
            .lanes
            .iter()
            .find(|lane| lane.text.contains(&format!("=== FAIL {}", test.name)));
        let reason = lane
            .and_then(|lane| {
                lane.text
                    .lines()
                    .find(|line| line.starts_with(&format!("=== FAIL {}", test.name)))
                    .map(|line| line.trim().to_string())
            })
            .unwrap_or_else(|| "no verdict printed for it".to_string());
        failures.push(Failure {
            name: test.name.clone(),
            lane: lane.map(|lane| lane.index),
            reason,
            tail: lane
                .map(|lane| tail_lines(&lane.text, 6))
                .unwrap_or_default(),
        });
    }

    // A lane that ended any other way than its machine ends a clean run.
    for lane in &guest.lanes {
        if !lane.timed_out && machine.lane_clean(lane.status) {
            continue;
        }
        failures.push(Failure {
            name: format!("lane {}", lane.index),
            lane: Some(lane.index),
            reason: if lane.timed_out {
                "timed out".to_string()
            } else {
                format!("ended with {:?}", lane.status)
            },
            tail: tail_lines(&lane.text, 8),
        });
    }

    // The kernel's own suites, which ran before any program did: the line has
    // to be there, and it has to say zero failed.
    let kunit = verdict.kunit;
    if kunit
        .map(|kunit| kunit.failed != 0 || kunit.passed == 0)
        .unwrap_or(true)
    {
        failures.push(Failure {
            name: "mpos-kunit".into(),
            lane: None,
            reason: match kunit {
                Some(kunit) => format!("{} passed, {} failed", kunit.passed, kunit.failed),
                None => "the kernel printed no mpos-kunit line".into(),
            },
            tail: Vec::new(),
        });
    }

    // §10.5's counters and §10.4's netstats, when this run was built for them.
    if !diskstat.is_empty() {
        let readings = sweep::diskstat_readings(&guest.log);
        if readings.is_empty() {
            failures.push(Failure {
                name: "t-diskbench".into(),
                lane: None,
                reason: "armed for the disk-counter protocol but left no DISKSTAT line".into(),
                tail: Vec::new(),
            });
        }
        for (disk, cold, warm) in readings {
            notes.push(format!("diskstat {disk}: cold={cold} warm={warm}"));
        }
        for (disk, calls, blocks) in sweep::bootdisk_readings(&guest.log) {
            notes.push(format!(
                "diskstat {disk} (boot disk): bootcold={calls} of {blocks} blocks"
            ));
        }
        for (disk, calls, blocks) in sweep::sparedisk_readings(&guest.log) {
            notes.push(format!(
                "diskstat {disk} (spare disk): sparecold={calls} of {blocks} blocks"
            ));
        }
    }
    if staged.iter().any(|test| test.name == "t-netstats") {
        match sweep::netstat_readings(&guest.log).first() {
            Some((tx, rate, hits, misses)) => notes.push(format!(
                "netstat tx={tx} datagrams_per_sec={rate} pool={hits}:{misses}"
            )),
            None => failures.push(Failure {
                name: "t-netstats".into(),
                lane: None,
                reason: "staged but its NETSTAT line never reached the log".into(),
                tail: Vec::new(),
            }),
        }
    }

    let lanes: Vec<tui::LaneLine> = guest
        .lanes
        .iter()
        .map(|lane| tui::LaneLine {
            index: lane.index,
            programs: lane.names.len(),
            millis: lane.millis,
            ok: machine.lane_clean(lane.status) && !lane.timed_out,
            heaviest: lane
                .names
                .iter()
                .filter_map(|name| guest.costs.get(name).map(|ms| (name.clone(), *ms)))
                .max_by_key(|(_, millis)| *millis),
        })
        .collect();

    // A payload and a run that disagree about how many verdicts came back is
    // not a partial pass either way.
    if verdict.passed.len() != staged.len() && verdict.failed.is_empty() {
        failures.push(Failure {
            name: "verdict count".into(),
            lane: None,
            reason: format!(
                "{} program(s) staged, {} verdict(s) in the log",
                staged.len(),
                verdict.passed.len()
            ),
            tail: Vec::new(),
        });
    }

    let ok = failures.is_empty() && verdict.summary.is_some();
    Report {
        machine: arch.name().to_string(),
        lanes,
        failed: verdict.failed.len(),
        kunit: kunit.map(|kunit| (kunit.passed, kunit.failed)),
        verdict: verdict.summary.map(|summary| summary.to_string()),
        failures,
        slowest: tui::slowest_list(&guest.costs, 10),
        notes,
        total_millis,
        previous_millis,
        ok,
    }
}

/// The gap names among `gaps` that `built` does not carry.
///
/// Split from the `TestConfig` lookup so the rule can be tested without a file:
/// the shipped file's own group is one name long today, and a rule that can
/// only be exercised by a non-empty file would have no test on the day the
/// file is right.
#[cfg(test)]
fn missing_programs(gaps: &[(&str, &str)], built: &[String]) -> Vec<String> {
    gaps.iter()
        .filter(|(_, test)| !built.iter().any(|name| name == test))
        .map(|(_, test)| test.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use std::collections::BTreeMap;

    use super::{
        DISKSTAT_FIXTURE_ENTRY, DISKSTAT_FIXTURE_MEMBER, DISKSTAT_ON, Guest, GuestLane,
        LEAF_CRATES, UserTest, append_test_members, arm_report, ustar_header,
    };
    use crate::arch::Arch;
    use crate::tui;

    /// The tail-staging writer's own format claims, against the host `tar`:
    /// the checksum rule both readers enforce ("sum with the chksum field read
    /// as spaces"), the rename that moves the base's `/init` aside so the
    /// runner can take the name back without the unpack's duplicate-file
    /// refusal, and the stream GNU tar lists as exactly the members the boot
    /// will unpack - the moved-aside script, the runner, the staged program,
    /// once each. Pinned through `append_test_members` itself rather than its
    /// parts, because the parts agreeing with each other is how the first
    /// draft shipped a header every byte of which was zero.
    #[test]
    fn the_tail_staging_writes_a_stream_both_readers_agree_on() {
        let dir = std::env::temp_dir().join("mpos-tail-staging-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // A base archive of one `/init` member plus its terminator - the shape
        // the pipeline's output has in miniature.
        let mut base = Vec::new();
        base.extend_from_slice(&ustar_header("./init", 0o755, 4));
        base.extend_from_slice(b"boot");
        base.resize(base.len().div_ceil(512) * 512, 0);
        base.extend_from_slice(&[0u8; 1024]);
        let base_path = dir.join("base.tar");
        fs::write(&base_path, &base).unwrap();

        let program = dir.join("t-one");
        fs::write(&program, b"ELF-bytes").unwrap();
        let staged = [UserTest {
            name: "t-one".to_string(),
            binary: program,
        }];
        let tests: Vec<&UserTest> = staged.iter().collect();

        let out = dir.join("tail.tar");
        append_test_members(&base_path, &out, &tests, &[]).unwrap();

        let listed = std::process::Command::new("tar")
            .args(["-tvf"])
            .arg(&out)
            .output()
            .expect("tar -tvf");
        assert!(
            listed.status.success(),
            "{}",
            String::from_utf8_lossy(&listed.stderr)
        );
        let text = String::from_utf8(listed.stdout).unwrap();
        assert!(
            text.contains("./init.boot"),
            "the moved-aside init lists under its new name: {text}"
        );
        assert!(
            text.contains("./init"),
            "the runner takes the name back: {text}"
        );
        assert!(text.contains("./bin/t-one"), "the staged program: {text}");
        assert_eq!(
            text.matches("./init.boot").count(),
            1,
            "exactly one rename, not a loop over the stream: {text}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A gap whose program the payload does not build is a claim nothing in the
    /// sweep can check: there is no program to leave out, so the entry would sit
    /// in the file looking measured for ever. The rule is exercised on a list
    /// that *has* gaps, because a test must not need the file to be wrong to
    /// run - and on the repository's own file, whose list is one name long today
    /// (`t-arch-prctl`) and may be empty again the day the second machine grows
    /// the call.
    #[test]
    fn a_named_gap_has_to_be_a_program_the_payload_builds() {
        let gaps = [
            (crate::config::GAP_GROUP, "t-gone"),
            (crate::config::GAP_GROUP, "t-here"),
        ];
        let built = ["t-here".to_string(), "t-openat".to_string()];
        assert_eq!(
            super::missing_programs(&gaps, &built),
            vec!["t-gone".to_string()]
        );
        assert!(
            super::missing_programs(&gaps, &["t-here".to_string(), "t-gone".to_string()])
                .is_empty()
        );

        // And the repository's own file: the group exists and every gap it names
        // is a program the payload carries. The payload is what `cargo` builds,
        // which a unit test does not run; what it can check is that the arm's
        // validation is consistent with the file it reads, and empty - the
        // healthy answer - is a state this asserts as a property, not a count.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask sits under the repository root");
        let config =
            crate::config::TestConfig::load(&root.join(crate::paths::TESTS_CONFIG)).unwrap();
        let machine = crate::config::Machine::Aarch64;
        assert!(
            config
                .group_names(machine)
                .contains(&crate::config::GAP_GROUP),
            "the second machine's gap group has to be there, empty or not"
        );
        let gaps: Vec<(&str, &str)> = config
            .machine_tests(machine)
            .into_iter()
            .map(|(group, test)| (group, test))
            .collect();
        let built: Vec<String> = gaps.iter().map(|(_, test)| test.to_string()).collect();
        assert!(
            super::missing_programs(&gaps, &built).is_empty(),
            "every gap the file names is a program the payload builds"
        );
    }

    /// The aarch64 user programs are built by cargo, so the two facts the loader
    /// insists on have to be in the root `.cargo/config.toml`
    /// for that target, and neither shows up as a compile error when it is
    /// missing - a static flag dropped links a program the loader refuses, and a
    /// linker dropped fails at the link step with an option the host `ld` does not
    /// know. The x86_64 block carries the same shape for the same reason; this
    /// pins the aarch64 one until the sweep that builds these programs is the
    /// thing that would notice (`NOTES.md` §13.5).
    #[test]
    fn the_aarch64_user_programs_are_declared_static_and_linked_by_rust_lld() {
        const HEADER: &str = "[target.aarch64-unknown-linux-musl]";
        let config = std::fs::read_to_string(
            crate::utils::project_root()
                .unwrap()
                .join(".cargo/config.toml"),
        )
        .expect("the root .cargo/config.toml must be readable");
        // The target's own table: from its header to the next table. Taking the
        // slice rather than searching the whole file is what keeps the x86_64
        // block's identical flags from answering for the aarch64 one.
        let start = config
            .find(HEADER)
            .expect("the aarch64 musl target must be declared")
            + HEADER.len();
        let rest = &config[start..];
        let block = rest.split("\n[").next().unwrap();

        assert!(
            block.contains("+crt-static"),
            "the aarch64 user programs must be static: the loader has no \
             PT_INTERP support.\n{block}"
        );
        assert!(
            block.contains("linker=rust-lld"),
            "the aarch64 link must name rust-lld: the host `ld` rejects the \
             `--fix-cortex-a53-843419` rustc passes for this target.\n{block}"
        );
    }

    /// The disk-counter boot word is one string with two readers: this file
    /// puts it on a sweep's command line, and `src/board/flow.rs` compares the
    /// command line against its own constant. A drift between them is an
    /// instrument that silently never arms - the sweep boots un-armed,
    /// `t-diskbench` finds no protocol, and its claims go red for a reason
    /// that reads like the kernel's fault. So the pair is pinned here, where
    /// both halves are just text.
    #[test]
    fn the_diskstat_word_matches_the_kernels_constant() {
        let flow = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask has a parent directory")
            .join("src/board/flow.rs");
        let text = fs::read_to_string(&flow).expect("the boot flow is readable");
        let declared = text
            .lines()
            .find_map(|line| line.strip_prefix("pub const DISKSTAT_WORD: &str = "))
            .and_then(|rest| rest.trim_end().strip_suffix(';'))
            .expect("flow.rs declares DISKSTAT_WORD as a plain literal");
        assert_eq!(
            declared.trim_matches('"'),
            DISKSTAT_ON.trim(),
            "the sweep's arming word and the boot's reading word diverged"
        );
    }

    /// The fixture's two payload spellings are one guest path, and the rule is
    /// the channels' own: an archive member names itself absolutely (the
    /// ramfs unpacker takes the leading slash as the path), a disk entry names
    /// itself from a root that already exists. Both must land at exactly
    /// `/dev-sda-fs.img` or `t-ext4-mount` opens a name that exists on one
    /// machine and not the other - the same program passing one sweep and
    /// failing its twin for a reason that reads like the kernel's fault.
    ///
    /// The path's own rule is asserted here too: *not* under `/dev`, because
    /// both boots mount a `devtmpfs` over that directory and a payload there is
    /// shadowed (measured - see the constant's comment). This is the cheap half
    /// of that mistake: both programs hard-code the same name, so a harness that
    /// moved the file would fail their opens rather than silently testing a
    /// different one.
    #[test]
    fn both_payload_channels_lay_the_fixture_at_one_path() {
        assert!(
            DISKSTAT_FIXTURE_MEMBER.starts_with("/dev-"),
            "the member is an absolute path at the root, and not under /dev"
        );
        assert!(
            !DISKSTAT_FIXTURE_ENTRY.starts_with('/'),
            "a disk entry must not carry the absolute slash"
        );
        assert_eq!(
            format!("/{DISKSTAT_FIXTURE_ENTRY}"),
            DISKSTAT_FIXTURE_MEMBER,
            "the two spellings drifted apart"
        );
    }

    /// A lane deal is a *partition*: every staged program in exactly one lane,
    /// because the sweep's verdict is "every staged program printed PASS" and a
    /// name dealt twice runs twice (a second 3.2 s `t-udpblock` on a lane that
    /// already had one) while a name dealt nowhere is a program the report then
    /// refuses. The evenness is the other half: with one lane per program the
    /// deal is the identity, and the lanes differ by at most one program
    /// otherwise - which is the whole balancing policy (§15.94).
    #[test]
    fn the_lane_deal_is_a_partition_and_stays_even() {
        let names: Vec<String> = (0..10).map(|n| format!("t-{n:02}")).collect();
        let refs: Vec<&str> = names.iter().map(|n| n.as_str()).collect();

        let no_costs = std::collections::BTreeMap::new();
        for lanes in 1..=5 {
            let dealt = super::deal_lanes(&refs, &no_costs, lanes);
            assert_eq!(dealt.len(), lanes);
            let mut all: Vec<&str> = dealt.iter().flatten().map(|n| n.as_str()).collect();
            all.sort_unstable();
            let mut want = refs.clone();
            want.sort_unstable();
            assert_eq!(all, want, "lanes={lanes} is not a partition");
            let longest = dealt.iter().map(|lane| lane.len()).max().unwrap();
            let shortest = dealt.iter().map(|lane| lane.len()).min().unwrap();
            assert!(
                longest - shortest <= 1,
                "lanes={lanes} dealt {shortest}..{longest}"
            );
        }

        // One lane per program is the identity: the deal must not reorder a set
        // it can hand out whole, because the report names lanes in a fixed order
        // and a test's position in a lane is its staged position.
        let dealt = super::deal_lanes(&refs, &no_costs, refs.len());
        for (index, name) in refs.iter().enumerate() {
            assert_eq!(dealt[index], vec![name.to_string()]);
        }
    }

    /// The lane count's own clamp: a requested number that would boot a machine
    /// to run nothing, or none at all, is answered with the nearest count that
    /// is a sweep.
    #[test]
    fn the_lane_count_never_asks_for_a_machine_with_nothing_to_do() {
        assert_eq!(super::lane_count_in(0, 192), 1, "zero is the serial sweep");
        assert_eq!(super::lane_count_in(6, 192), 6);
        assert_eq!(
            super::lane_count_in(64, 3),
            3,
            "no more lanes than programs"
        );
        assert_eq!(
            super::lane_count_in(6, 0),
            1,
            "an empty payload is still one"
        );
    }

    /// One lane boots the machine a session boots, and the rest stay one core.
    ///
    /// The claim is about *which* lane and *why*: lane 0 is the multi-core
    /// machine because it is the only place a placement defect can be caught by
    /// the gate at all (`docs/notes/` §6.213), and every other lane is one core
    /// because that is the machine the suite's verdicts were measured on. A
    /// sweep whose every lane was four cores would change what every program's
    /// verdict means; one whose every lane was one core cannot see the defect
    /// this test exists beside.
    #[test]
    fn only_the_first_lane_boots_a_multi_core_machine() {
        assert_eq!(
            super::lane_cpus(0),
            4,
            "lane 0 is the machine `cargo xtask run` boots"
        );
        for lane in 1..8 {
            assert_eq!(
                super::lane_cpus(lane),
                1,
                "lane {lane} is the one-core machine the suite was measured on"
            );
        }
    }

    /// The report's stage-1 numbers are cargo's own `test result:` lines summed
    /// across crates - one line per crate, which is what a person scrolls past -
    /// and a `FAILED` line is counted rather than skipped.
    #[test]
    fn the_host_stage_totals_are_the_sum_of_its_crates() {
        let text = "\
running 586 tests
test result: ok. 586 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.15s
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
test result: ok. 130 passed; 0 failed; 3 ignored; 0 measured; 0 filtered out; finished in 0.40s
";
        assert_eq!(super::host_totals(text), (716, 0));
        let red =
            "test result: FAILED. 129 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out";
        assert_eq!(super::host_totals(red), (129, 1));
        assert_eq!(super::host_totals("nothing here"), (0, 0));
    }

    /// A program the table calls free is charged the poll's beat rather than
    /// nothing: its window was shorter than the measurement's own resolution,
    /// not free, and a zero weight is what let one lane be dealt 96 programs
    /// while another got one (§15.94).
    #[test]
    fn a_program_the_table_calls_free_is_charged_the_polls_beat() {
        let costs: std::collections::BTreeMap<String, u64> = [("t-free", 0u64), ("t-known", 120)]
            .into_iter()
            .map(|(name, millis)| (name.to_string(), millis))
            .collect();
        assert_eq!(super::cost_of(&costs, "t-free"), super::COST_FLOOR_MS);
        assert_eq!(super::cost_of(&costs, "t-unknown"), super::COST_FLOOR_MS);
        assert_eq!(super::cost_of(&costs, "t-known"), 120);
        assert!(
            super::COST_FLOOR_MS > 0,
            "the floor is what makes a pile impossible"
        );
    }

    /// A deal with measured costs in hand is a *balance*, and that is the whole
    /// point of keeping them: the count deal gave every lane the same number of
    /// programs and lanes that differed by two to one (measured, §15.94). The
    /// weights here are the shape the sweep actually has - one design-bound
    /// outlier and a wide middle - and the claim is the one LPT makes: two
    /// lanes of 600 ms each rather than 800/400.
    #[test]
    fn the_deal_follows_the_measured_costs() {
        let names = ["t-slow", "t-a", "t-b", "t-c", "t-d"];
        let costs: std::collections::BTreeMap<String, u64> = [
            ("t-slow", 400u64),
            ("t-a", 200),
            ("t-b", 200),
            ("t-c", 200),
            ("t-d", 200),
        ]
        .into_iter()
        .map(|(name, millis)| (name.to_string(), millis))
        .collect();

        let dealt = super::deal_lanes(&names, &costs, 2);
        let load = |lane: &[String]| lane.iter().map(|name| costs[name]).sum::<u64>();
        assert_eq!(
            (load(&dealt[0]), load(&dealt[1])),
            (600, 600),
            "the deal is not balanced: {dealt:?}"
        );
        // The outlier is what a count deal got wrong, so it is the one thing
        // this deals first and alone.
        assert!(dealt[0].contains(&"t-slow".to_string()));
        assert!(!dealt[1].contains(&"t-slow".to_string()));

        // And a name the table does not know is dealt as the cheapest there is:
        // it lands on whichever lane is carrying the least, never on a lane the
        // table already knows to be full.
        let unknown = ["t-slow", "t-new", "t-a"];
        let dealt = super::deal_lanes(&unknown, &costs, 2);
        assert!(dealt[0].contains(&"t-slow".to_string()));
        assert_eq!(dealt[1], vec!["t-a".to_string(), "t-new".to_string()]);
    }

    /// A program's cost is the window between its `=== RUN` and its verdict,
    /// read off the lines the poll marked. The pin is the protocol's edge: a
    /// program that never answered has no cost (dealing by a window still open
    /// would measure the machine's did-not-finish), and the marks that are not
    /// the pair are ignored.
    #[test]
    fn a_program_costs_the_time_between_its_run_and_its_verdict() {
        let progress: Vec<(u64, String)> = [
            (100, "=== RUN t-a"),
            (200, "ok:    something"),
            (360, "=== PASS t-a"),
            (400, "=== RUN t-b"),
            (410, "=== SUMMARY pass=1 fail=0"),
        ]
        .into_iter()
        .map(|(millis, line)| (millis, line.to_string()))
        .collect();
        let costs = super::measure_costs(&progress);
        assert_eq!(costs.get("t-a"), Some(&260));
        assert_eq!(costs.get("t-b"), None, "an open window has no cost");
        assert_eq!(costs.len(), 1);
    }

    /// The cost table is a hint, and a hint has to be unable to fail a sweep:
    /// it round-trips through the file the next run reads, and a line that does
    /// not parse is skipped rather than taking the table (or the run) with it.
    #[test]
    fn the_cost_table_round_trips_and_a_broken_line_is_ignored() {
        let dir = std::env::temp_dir().join("mpos-cost-table-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let costs: std::collections::BTreeMap<String, u64> = [("t-b", 250u64), ("t-a", 40)]
            .into_iter()
            .map(|(n, m)| (n.to_string(), m))
            .collect();
        super::write_costs(&dir, crate::arch::Arch::X86_64, &costs).unwrap();
        assert_eq!(super::read_costs(&dir, crate::arch::Arch::X86_64), costs);

        let path = super::cost_path(&dir, crate::arch::Arch::X86_64);
        fs::write(&path, "t-a\t40\nt-b\tnot-a-number\n").unwrap();
        let read = super::read_costs(&dir, crate::arch::Arch::X86_64);
        assert_eq!(read.len(), 1, "the broken line is skipped: {read:?}");
        assert_eq!(read.get("t-a"), Some(&40));

        // No file at all is the first sweep on a tree: an empty hint, not a
        // failure.
        fs::remove_file(&path).unwrap();
        assert!(super::read_costs(&dir, crate::arch::Arch::X86_64).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A shortfall names its programs, not only its size: the count alone leaves
    /// a reader grepping six lane logs for the name, and the program that goes
    /// missing is the one the *next* deal still weighs with a stale cost. The
    /// case this exists for is a `=== RUN` glued to the previous line by a
    /// diagnostic that was printed without its newline (`docs/notes/` §15.98).
    #[test]
    fn an_untimed_program_is_named_not_only_counted() {
        let names: Vec<String> = ["t-a", "t-glued", "t-c"]
            .iter()
            .map(|name| name.to_string())
            .collect();
        let measured: std::collections::BTreeMap<String, u64> = [("t-a", 40u64), ("t-c", 60u64)]
            .into_iter()
            .map(|(name, millis)| (name.to_string(), millis))
            .collect();
        assert_eq!(
            super::untimed(&names, &measured),
            vec!["t-glued".to_string()]
        );
        let every: std::collections::BTreeMap<String, u64> =
            names.iter().map(|name| (name.clone(), 0u64)).collect();
        assert!(
            super::untimed(&names, &every).is_empty(),
            "a run that timed every program names none"
        );
    }

    /// The summed summary is what a reader sees for the whole sweep, so it has
    /// to be the sum and it has to refuse a lane that never reached the end: a
    /// lane without its own summary contributed *nothing*, and answering a total
    /// anyway is the one failure the sweep must not have (a green number for a
    /// run that did not happen).
    #[test]
    fn the_summary_of_a_lane_sweep_is_the_sum_of_its_lanes() {
        let one = "t-a\n=== SUMMARY pass=3 fail=0\n=== END\n".to_string();
        let two = "t-b\n=== SUMMARY pass=2 fail=1\n=== END\n".to_string();
        assert_eq!(
            super::combined_summary(&[one.clone(), two]).as_deref(),
            Some("pass=5 fail=1")
        );
        assert_eq!(
            super::combined_summary(&[one.clone()]).as_deref(),
            Some("pass=3 fail=0")
        );

        // A lane that died before its summary is not silence to add up.
        let cut = "t-c\n=== RUN t-c\nok: something\n".to_string();
        assert_eq!(super::combined_summary(&[one, cut]), None);
        assert_eq!(
            super::combined_summary(&[]),
            Some("pass=0 fail=0".to_string())
        );
    }

    /// The runner is where a lane's program list is read, and the word is the
    /// harness's own: `mpos.tests=` comes off the kernel command line from the
    /// *script*, never from the kernel, because whether a machine runs tests is
    /// the image's to say (§15.19). Pinned as text because the script is text:
    /// a word the harness writes and the script does not read is a lane that
    /// runs everything (four times the sweep, in four guests) and reports a
    /// green number for each.
    #[test]
    fn the_runner_reads_the_lane_word_and_falls_back_to_every_program() {
        let init = super::TEST_INIT;
        assert!(
            init.contains("mpos.tests="),
            "the runner has to know the lane word the harness writes"
        );
        assert!(
            init.contains("cat /proc/cmdline"),
            "the word reaches the runner through /proc/cmdline"
        );
        assert!(
            init.contains("for t in /bin/t-*"),
            "a boot with no lane word still runs what it was given"
        );
    }

    /// A program that blocks must cost its own budget, not the lane's 900
    /// seconds and every program behind it. Pinned as text because the runner
    /// is text: the three parts that make it work are the budget arriving with
    /// the list entry, the `timeout` wrapping the invocation itself, and the
    /// verdict that names the timeout instead of a bare non-zero exit.
    #[test]
    fn the_runner_times_each_program_out_and_carries_on() {
        let init = super::TEST_INIT;
        for needle in [
            // The budget rides the program list's own entry (`<name>:<secs>`),
            // which is the list the runner already reads once per boot.
            "name=${entry%%:*}",
            "secs=${entry#*:}",
            "/bin/busybox timeout -s KILL",
            "=== FAIL $name timeout=",
        ] {
            assert!(
                init.contains(needle),
                "the runner lost `{needle}`; a stuck program would hold its lane again"
            );
        }
        // The timeout has to wrap both shapes `run_test` invokes - the plain
        // program and `t-stdargs`' `cd /bin` form - or one of them keeps the
        // old unbounded behaviour.
        assert_eq!(
            init.matches("/bin/busybox timeout -s KILL").count(),
            2,
            "the budget must wrap every invocation shape"
        );
        // The hand-boot fallback and the harness's built-in must be one number:
        // a guest booted without a share would otherwise use a different budget
        // from the same file's answer.
        assert!(
            init.contains(&format!(
                "TEST_TIMEOUT={}",
                crate::config::DEFAULT_TEST_TIMEOUT_SECS
            )),
            "the runner's fallback budget drifted from the harness default"
        );
        // A budget that came back empty or unparsed must not reach `timeout ''`:
        // the applet then refuses the number and the program never runs.
        assert!(
            init.contains("''|*[!0-9]*) secs=$TEST_TIMEOUT"),
            "the runner lost its empty-budget fallback"
        );
        // And the budget must not go back to a second file the runner re-reads
        // per program: `while read` is the shape that cost every program ~1.5 s
        // (measured 2026-10-27; `budgeted_program_list`'s header carries it).
        for absent in ["mpos.test-timeouts", "budget_for"] {
            assert!(
                !init.contains(absent),
                "the runner re-reads a budget table per program (`{absent}`); that is the O(programs x bytes) scan again"
            );
        }
    }

    /// The program list carries each program's budget, so the guest never has
    /// to reproduce `TestConfig`'s precedence rule - and never has to re-read
    /// and re-scan a table of its own (`budgeted_program_list`'s header carries
    /// the measurement that made the table the wrong shape).
    #[test]
    fn the_program_list_carries_each_programs_budget() {
        let path = std::env::temp_dir()
            .join("mpos-selftest-budgets")
            .join("tests.toml");
        fs::create_dir_all(path.parent().expect("a config path has a parent")).unwrap();
        fs::write(&path, "[default]\ntimeout = 90\ntimeouts = [\"t-b=300\"]\n").unwrap();
        let config = crate::config::TestConfig::load(&path).unwrap();
        let names = vec!["t-a".to_string(), "t-b".to_string(), "t-c".to_string()];
        assert_eq!(
            super::budgeted_program_list(&names, &config, crate::config::Machine::X86_64),
            "t-a:90,t-b:300,t-c:90"
        );
    }

    /// A leaf crate whose tests nothing runs.
    ///
    /// The counterfactual is not hypothetical: `mpos-fdt` sat with eight tests
    /// that no gate had ever executed, because `run_unit_tests` names every
    /// crate by hand and a new one is a line nobody remembers to add. The
    /// failure mode is the one this front end is built to refuse - a run that
    /// reports a green number while sweeping less than it says - so the list is
    /// pinned against the directory it is supposed to mirror.
    #[test]
    fn every_leaf_crate_is_tested() {
        // `CARGO_MANIFEST_DIR` is this crate's directory at compile time, so the
        // walk needs no working-directory assumption the way `utils` does.
        let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask has a parent directory")
            .join("crates");

        let mut on_disk: Vec<String> = fs::read_dir(&crates)
            .expect("the crates directory must be readable")
            .map(|entry| entry.expect("a crates entry must be readable").path())
            .map(|dir| fs::read_to_string(dir.join("Cargo.toml")).expect("a leaf Cargo.toml"))
            .map(|toml| {
                toml.lines()
                    .find_map(|line| line.strip_prefix("name = "))
                    .expect("a leaf Cargo.toml names its package")
                    .trim_matches('"')
                    .to_string()
            })
            .collect();
        on_disk.sort();

        let mut listed: Vec<&str> = LEAF_CRATES.to_vec();
        listed.sort();

        assert_eq!(
            listed,
            on_disk,
            "the host unit tests name {} crates but {} exist under crates/: a \
             leaf crate left out of `LEAF_CRATES` is compiled and never tested",
            listed.len(),
            on_disk.len()
        );
    }
    #[test]
    fn a_failed_program_is_named_with_its_lane_and_last_line() {
        let staged = UserTest {
            name: "t-broken".into(),
            binary: std::path::PathBuf::new(),
        };
        let guest = Guest {
            lanes: vec![GuestLane {
                index: 0,
                names: vec!["t-broken".into()],
                text: "=== RUN t-broken\n=== FAIL t-broken exit=1\n".into(),
                status: Some(33),
                timed_out: false,
                quiet_ms: None,
                millis: 1200,
            }],
            log: "mpos-kunit: 53 passed, 0 failed\n=== RUN t-broken\n=== FAIL t-broken exit=1\n=== SUMMARY pass=0 fail=1\n".into(),
            costs: BTreeMap::new(),
        };
        let report = arm_report(Arch::X86_64, &[&staged], &guest, "", 1200, None);
        assert!(!report.ok);
        let text = tui::text(&report);
        assert!(
            text.contains("t-broken")
                && text.contains("lane 0")
                && text.contains("=== FAIL t-broken"),
            "the failure block must name the program, its lane and its last line:\n{text}"
        );
        assert!(
            !text.contains("=== PASS"),
            "a passing claim must not ride along:\n{text}"
        );
    }
}
