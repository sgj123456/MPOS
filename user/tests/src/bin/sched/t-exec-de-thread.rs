//! t-exec-de-thread - an `exec` beside a sibling thread placing mappings must
//! end the sibling before it throws the old address space away.
//!
//! `exec` from any thread of a group ends the group's other threads first
//! (Linux's `de_thread`), and this kernel's `end_group_siblings` marks each one
//! `exited` and retires it from the scheduler. Retiring is not **stopping**: a
//! sibling that is running on another core keeps executing until its next tick,
//! and the exec then dropped the old `AddressSpace` (freeing the page tables it
//! is running on) and returned its frames. Measured on a 4-core one-test boot,
//! the guest stopped dead at a different point each run - inside `load_user`,
//! inside `write_arg_block`, inside the syscall gate's return - all of them
//! after the exec had already freed what the placer was still using
//! (`docs/notes/` §8.0.59).
//!
//! # The fix this pins
//!
//! The end and the teardown are two phases: mark the siblings, then park
//! **outside** the task-table lock until every marked sibling is off its core
//! (re-scanning for a sibling that made one more thread in the window), and only
//! then tear the old space down. `release_exited` also skips a task still on a
//! core - a task on a core has not finished running, and its memory is not the
//! reaper's to free yet.
//!
//! # The program
//!
//! Each round spawns a placer thread that maps and unmaps continuously (a
//! `MAP_SHARED` anonymous mapping, which builds a file between the address
//! choice and the table insert and so widens the window), sleeps a few
//! milliseconds, and `exec`s itself again. The final image answers the two
//! questions the old space's users would fail: its `/proc/self/maps` is a
//! partition, and a fresh mapping is served. A single-core machine serialises
//! the two, so the reading is the four-core sweep's.
//!
//! Counterfactual: with the wait removed, every run of the scratch probe hung
//! (4 of 4); with it, three consecutive 4-core runs passed and the image's
//! claims printed.

use mpos_user_tests::Report;
use std::ffi::CString;

/// How many `exec`s the run makes, each beside a fresh placer. The defect is a
/// race against the placer's placement loop, so more rounds are more chances;
/// three rounds already hung every run of the scratch probe on four cores.
const ROUNDS: u32 = 12;

/// The window a placer's mapping lives in, small enough to be cheap and large
/// enough that its loop is syscall-bound.
const LEN: usize = 64 * 1024;

/// Read `/proc/self/maps` and answer whether its ranges are ascending and
/// non-overlapping, with the number of range lines read.
fn maps_partition() -> (bool, usize) {
    let text = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let mut prev_end = 0u64;
    let mut lines = 0usize;
    let mut ok = true;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(range) = fields.next() else {
            continue;
        };
        let Some((start, end)) = range.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end)) = (u64::from_str_radix(start, 16), u64::from_str_radix(end, 16))
        else {
            continue;
        };
        lines += 1;
        if start >= end || start < prev_end {
            ok = false;
        }
        prev_end = end;
    }
    (ok && lines > 0, lines)
}

/// Whether a fresh private mapping is served and writable.
fn mapping_served() -> bool {
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            LEN,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return false;
    }
    unsafe {
        *(p as *mut u8) = 7;
        libc::munmap(p, LEN) == 0
    }
}

/// The placer: one mapping at a time, `MAP_SHARED` because its arm builds a
/// file between the address choice and the table insert and so is the longer
/// placement - the window the exec's teardown races.
fn placer() {
    loop {
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                LEN,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if p != libc::MAP_FAILED {
            unsafe {
                *(p as *mut u8) = 1;
                libc::munmap(p, LEN);
            }
        }
    }
}

/// Replace this image with a fresh one carrying `args`.
fn exec_self(args: &[CString]) {
    let exe = std::env::current_exe().unwrap_or_else(|_| "/bin/t-exec-de-thread".into());
    let path = CString::new(exe.as_os_str().as_encoded_bytes()).expect("a path without NUL");
    let mut argv: Vec<*const libc::c_char> = vec![path.as_ptr()];
    argv.extend(args.iter().map(|arg| arg.as_ptr()));
    argv.push(std::ptr::null());
    unsafe { libc::execv(path.as_ptr(), argv.as_ptr()) };
    // Only an `exec` that failed gets here.
    panic!(
        "exec of {} failed: {}",
        exe.display(),
        std::io::Error::last_os_error()
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let round: u32 = args
        .iter()
        .position(|arg| arg == "--round")
        .and_then(|at| args.get(at + 1))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);

    if round >= ROUNDS {
        // The final image: the old space was thrown away beside a placing
        // sibling `round` times, and the new image's own address space is what
        // the claim is about.
        let mut r = Report::new();
        let (partition, lines) = maps_partition();
        r.check(
            &format!("the exec'd image's maps is a partition ({lines} lines)"),
            partition,
        );
        r.check(
            "a mapping the exec'd image makes is served",
            mapping_served(),
        );
        r.finish();
    }

    // A fresh placer per image; the exec ends it, which is the act under test.
    std::thread::spawn(placer);
    // Longer than the spawn and shorter than a tick budget, so the exec lands
    // while the placer is in its loop rather than before it starts.
    std::thread::sleep(std::time::Duration::from_millis(5));

    // The round is the only state an `exec` keeps, so it rides the argv.
    let next = CString::new((round + 1).to_string()).expect("a number without NUL");
    exec_self(&[
        CString::new("--round").expect("a constant without NUL"),
        next,
    ]);
}
