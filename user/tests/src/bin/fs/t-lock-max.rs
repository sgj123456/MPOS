//! t-lock-max - the machine's file-lock table has a ceiling, and it answers
//! Linux's `ENOLCK` at it.
//!
//! Every `fcntl(F_SETLK)` on a range nobody holds adds a row to the one global
//! lock table, and a record lock belongs to the thread group - so one process
//! can walk non-overlapping one-byte ranges and grow the table without bound
//! until the panicking allocator ends the machine (§8.0). Linux's documented
//! interface is `RLIMIT_LOCKS`, but measured on a current host (7.3) even
//! `RLIMIT_LOCKS = {1, 1}` served three locks (`docs/notes/probes/`'s sibling
//! `build/locksprobe2/p.c`): the limit is not enforced, so there is no Linux
//! ceiling to copy. This kernel's cap is machine-wide and its refusal is
//! `ENOLCK` - "no locks available" - a named divergence.
//!
//! The program sets one-byte write locks on successive non-overlapping ranges
//! until the table refuses, requires `ENOLCK`, then unlocks one range and
//! requires the next lock to be accepted: the ceiling is a count, not a latch,
//! and a caller at it can always free a row.

use mpos_user_tests::Report;
use std::os::fd::AsRawFd;

const PATH: &str = "/tmp/t-lock-max.bin";
/// Twice the kernel's ceiling, so the refusal is reachable with room to spare
/// and a build without the cap runs off the end instead of stopping early.
const ATTEMPTS: usize = 8_192;

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn set_lock(fd: i32, kind: libc::c_int, start: i64, len: i64) -> i32 {
    let mut fl: libc::flock = unsafe { std::mem::zeroed() };
    fl.l_type = kind as i16;
    fl.l_whence = libc::SEEK_SET as i16;
    fl.l_start = start;
    fl.l_len = len;
    if unsafe { libc::fcntl(fd, libc::F_SETLK, &fl) } < 0 {
        last_errno()
    } else {
        0
    }
}

fn main() {
    println!("t-lock-max");
    let mut r = Report::new();

    let file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(PATH)
    {
        Ok(file) => file,
        Err(error) => {
            r.check(
                &format!("a file for the lock ranges opens ({error})"),
                false,
            );
            r.finish();
        }
    };
    let fd = file.as_raw_fd();

    let mut made = 0usize;
    let mut refusal = 0;
    for i in 0..ATTEMPTS {
        // One byte at an even offset: no two ranges overlap, so each call that
        // is served adds exactly one row.
        let error = set_lock(fd, libc::F_WRLCK, (i as i64) * 2, 1);
        if error == 0 {
            made += 1;
        } else {
            refusal = error;
            break;
        }
    }
    r.check(
        &format!("the machine refuses a new lock with ENOLCK (got {refusal}, made {made})"),
        refusal == libc::ENOLCK,
    );
    r.check(
        &format!("the ceiling is a store bound, not an early refusal (made {made})"),
        (4096..ATTEMPTS).contains(&made),
    );

    // The refusal must not latch: an unlock frees a row, and the next lock
    // then fits. This is the half a caller at the ceiling depends on.
    let freed = set_lock(fd, libc::F_UNLCK, 0, 1) == 0;
    let again = set_lock(fd, libc::F_WRLCK, (ATTEMPTS as i64) * 2, 1);
    r.check(
        &format!("an unlock makes room for the next lock (freed {freed}, again {again})"),
        freed && again == 0,
    );

    r.finish();
}
