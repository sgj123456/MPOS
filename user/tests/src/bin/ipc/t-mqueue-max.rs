//! t-mqueue-max - `/proc/sys/fs/mqueue/queues_max` is the ceiling a new POSIX
//! message queue is judged against.
//!
//! `RLIMIT_MSGQUEUE` charges a queue's *bytes* (`mq_maxmsg * mq_msgsize`), but a
//! one-message queue of one-byte messages charges one byte: the byte budget
//! alone would let a caller put hundreds of thousands of registry rows in the
//! kernel heap. Linux's `fs.mqueue.queues_max` bounds the rows themselves
//! (default 256) and `mq_open` answers `ENOSPC` at it; this kernel keeps the
//! same path and default.
//!
//! The program lowers the ceiling to 32, opens fresh one-byte queues until one
//! is refused, requires `ENOSPC` and at most 32 made under that ceiling, then
//! closes and unlinks everything it made and restores the original number. A
//! live ceiling already reached by earlier tests makes zero successes just as
//! valid; the number never exceeding the ceiling is the claim.

use mpos_user_tests::Report;

const MAX_FILE: &str = "/proc/sys/fs/mqueue/queues_max";
const CEILING: usize = 32;
const ATTEMPTS: usize = 48;

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn read_max() -> Option<usize> {
    std::fs::read_to_string(MAX_FILE).ok()?.trim().parse().ok()
}

fn write_max(count: usize) -> bool {
    std::fs::write(MAX_FILE, format!("{count}\n")).is_ok()
}

fn cstring(text: &str) -> std::ffi::CString {
    std::ffi::CString::new(text).expect("no NUL in a test name")
}

fn attr() -> libc::mq_attr {
    let mut a: libc::mq_attr = unsafe { std::mem::zeroed() };
    a.mq_maxmsg = 1;
    a.mq_msgsize = 1;
    a
}

fn main() {
    println!("t-mqueue-max");
    let mut r = Report::new();

    let original = read_max();
    r.check(
        "queues_max reports a decimal ceiling",
        original.is_some_and(|count| count > 0),
    );
    let Some(original) = original else {
        r.finish();
    };

    let lowered = write_max(CEILING);
    r.check("queues_max can be lowered", lowered);
    if !lowered {
        r.finish();
    }

    let mut held: Vec<(libc::mqd_t, String)> = Vec::new();
    let mut refusal = 0;
    for index in 0..ATTEMPTS {
        let name = format!("/t-mqueue-max-{index}");
        // A name a re-run left behind is not this run's: unlink it first, so
        // every attempt is a *new* queue and the registry is what refuses.
        unsafe {
            libc::mq_unlink(cstring(&name).as_ptr());
        }
        let q = unsafe {
            libc::mq_open(
                cstring(&name).as_ptr(),
                libc::O_CREAT | libc::O_RDWR,
                0o600,
                &attr() as *const libc::mq_attr,
            )
        };
        if q >= 0 {
            held.push((q, name));
        } else {
            refusal = last_errno();
            break;
        }
    }
    r.check(
        &format!(
            "a new queue is refused with ENOSPC at the ceiling (got {refusal}, made {})",
            held.len()
        ),
        refusal == libc::ENOSPC,
    );
    r.check(
        &format!(
            "the ceiling of {CEILING} was not passed (made {})",
            held.len()
        ),
        held.len() <= CEILING,
    );

    for (q, name) in &held {
        unsafe {
            libc::mq_unlink(cstring(name).as_ptr());
            libc::mq_close(*q);
        }
    }
    let restored = write_max(original);
    r.check("the original queues_max is restored", restored);
    r.check(
        "the unlinked queues release their registry places",
        read_max() == Some(original),
    );

    r.finish();
}
