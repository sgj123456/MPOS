//! t-fork-answer - the number `fork` answers must name the child it made.
//!
//! `fork`'s answer is the child's pid **in the caller's namespace**, which is
//! the number a `wait` reports and a `kill` accepts. Inside a pid namespace
//! that number is not the scheduler's slot - and the two ranges overlap, which
//! is what made a door that converted the answer twice hand out a live task's
//! number: the second conversion read the number as a slot, found the task at
//! that slot, and answered *its* number. The parent's `waitpid` for the child
//! it had just made then resolved a stranger and answered `ECHILD` - measured
//! as `round 6: fork=6 waitpid=-1 errno=No child process`, where 6 was a live
//! task's number and the child's own number was 14 (`docs/notes/` §8.0.58).
//!
//! # The rounds
//!
//! The loop runs as pid **1 of a fresh pid namespace**, where numbers start at
//! 1 and the machine's slot numbers are just above them. The caller's own slot
//! is one of those slots; the round whose child number equals it is the round
//! the double conversion cannot survive, and every run reaches it inside
//! [`ROUNDS`] - the table is `MAX_TASKS` (256) wide, so no slot number is past
//! the loop's 300. The parent outside the namespace collects the exit status.
//!
//! # The answer read after the child ended
//!
//! The second claim waits for a child that is certainly gone: the exit pass
//! gives back its memory and descriptors, while the slot and its numbers stay
//! until a wait takes the death record. The wait's **answer** is built after
//! that take (which reaps), so the number it reports is the record's
//! (`Retired::numbers`) - a door that answered from the live table alone would
//! report the slot.
//!
//! # Doors
//!
//! `libc::fork`/`waitpid` (the raw calls this kernel's ABI is written against;
//! `rustix` binds no `fork`), `rustix::thread::unshare_unsafe` for the
//! namespace, and `std::thread::sleep` for the window the second claim needs.
//! The child leaves through the raw `exit` syscall: a forked `std` child that
//! ran the inherited atexit list would flush the parent's stdout a second time.

use mpos_user_tests::Report;
use rustix::thread::{UnshareFlags, unshare_unsafe};

/// Rounds in the fresh namespace. `MAX_TASKS` is 256, so the child numbers
/// 2..=301 contain the caller's own slot and every other live slot number.
const ROUNDS: usize = 300;

/// Leave without running the inherited atexit list.
fn raw_exit(code: i32) -> ! {
    unsafe { libc::syscall(libc::SYS_exit, code as libc::c_long) };
    loop {
        core::hint::spin_loop();
    }
}

/// Fork a child that ends at once and collect it; answers how many of `rounds`
/// answers failed to name the child they made.
fn fork_and_reap(rounds: usize) -> usize {
    let mut bad = 0;
    for _ in 0..rounds {
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            raw_exit(0);
        }
        if pid < 0 {
            bad += 1;
            break;
        }
        let mut status = 0;
        if unsafe { libc::waitpid(pid, &mut status, 0) } != pid {
            bad += 1;
        }
    }
    bad
}

fn main() {
    let mut r = Report::new();

    // The answer read after the child has certainly ended, in the namespace
    // this program already has: the child exits at once and the sleep is far
    // longer than its exit, so the number no longer names a live task.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        raw_exit(0);
    }
    // A fork that was refused is not this claim's subject: waiting on `-1`
    // would take any child, and on a group number would park.
    let got = if pid < 0 {
        pid
    } else {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) }
    };
    r.check(
        &format!("a child that ended before the wait is still collectable ({got} of {pid})"),
        got == pid,
    );

    // The whole loop as pid 1 of a fresh namespace, where the numbers start at
    // 1 and the loop's range contains the caller's own slot number.
    let unshared = unsafe { unshare_unsafe(UnshareFlags::NEWPID) }.is_ok();
    r.check("a fresh pid namespace is made", unshared);
    if unshared {
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            raw_exit(fork_and_reap(ROUNDS) as i32);
        }
        let code = if pid < 0 {
            pid
        } else {
            let mut status = 0;
            let got = unsafe { libc::waitpid(pid, &mut status, 0) };
            if got == pid && libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                -1
            }
        };
        r.check(
            &format!("every fork answer names the child it made ({ROUNDS} rounds, {code} bad)"),
            code == 0,
        );
    }

    r.finish();
}
