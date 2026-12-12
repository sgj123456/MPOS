//! t-file-max - the machine-wide open-file ceiling and the per-process hard
//! `RLIMIT_NOFILE` are two doors onto the same store, and both refuse at their
//! edges instead of letting a loop fill the kernel heap.
//!
//! Linux's `fs.file-max` is the machine's bound on live open file descriptions
//! (`struct file` objects), and `fs.nr_open` is the largest hard
//! `RLIMIT_NOFILE` a process may set. This kernel answers both under those
//! names: `file-max` is 65 536 here and `RLIMIT_NOFILE`'s hard default is
//! 262 144, because its allocator stops the machine on pressure rather than
//! the OOM killer reclaiming.
//!
//! The program lowers `file-max` to two above the machine's current count,
//! opens `/dev/null` three times and requires the third to answer **`ENFILE`**
//! (Linux's "open file table full", distinct from the per-process `EMFILE`),
//! then restores the number in every path. It also reads the hard rlimit,
//! requires it to be at the kernel's new ceiling, and requires a `setrlimit`
//! that tries to lift it back above to be `EPERM` - even for root, which is how
//! Linux answers a hard row past `fs.nr_open`.

use mpos_user_tests::Report;
use std::io::{Read, Seek, SeekFrom};

const FILE_MAX: &str = "/proc/sys/fs/file-max";
const FILE_NR: &str = "/proc/sys/fs/file-nr";

fn read_max() -> Option<usize> {
    std::fs::read_to_string(FILE_MAX).ok()?.trim().parse().ok()
}

fn write_max(count: usize) -> bool {
    std::fs::write(FILE_MAX, format!("{count}\n")).is_ok()
}

fn read_live(nr: &mut std::fs::File) -> Option<usize> {
    nr.seek(SeekFrom::Start(0)).ok()?;
    let mut text = String::new();
    nr.read_to_string(&mut text).ok()?;
    text.split_whitespace().next()?.parse().ok()
}

fn main() {
    println!("t-file-max");
    let mut r = Report::new();

    let original = read_max();
    r.check(
        "file-max reports a decimal ceiling",
        original.is_some_and(|count| count > 0),
    );
    let Some(original) = original else {
        r.finish();
    };
    let Ok(mut nr) = std::fs::File::open(FILE_NR) else {
        r.check("file-nr opens for the live count", false);
        r.finish();
    };
    let Some(active) = read_live(&mut nr) else {
        r.check("file-nr reports the live description count", false);
        r.finish();
    };
    r.check(
        "file-nr names at least the standard three of this process",
        active >= 3,
    );

    // Two above the current count: two opens fit, the third is the ceiling.
    let ceiling = active + 2;
    let lowered = write_max(ceiling);
    r.check("file-max can be lowered", lowered);
    if !lowered {
        r.finish();
    }

    let first = std::fs::File::open("/dev/null");
    let after_first = read_live(&mut nr);
    let second = std::fs::File::open("/dev/null");
    let after_second = read_live(&mut nr);
    r.check(
        "two opens below the machine ceiling succeed",
        first.is_ok() && second.is_ok(),
    );
    r.check(
        "each open adds exactly one live description",
        after_first == Some(active + 1) && after_second == Some(active + 2),
    );
    let third = std::fs::File::open("/dev/null");
    let third_errno = third
        .as_ref()
        .err()
        .and_then(|e| e.raw_os_error())
        .unwrap_or(0);
    r.check(
        &format!("the next open is refused with ENFILE (got {third_errno})"),
        third_errno == libc::ENFILE,
    );
    r.check(
        "a refused open leaves the live count where it was",
        read_live(&mut nr) == Some(active + 2),
    );
    drop(first);
    drop(second);
    r.check(
        "file-max still reports the configured ceiling",
        read_max() == Some(ceiling),
    );

    let restored = write_max(original);
    r.check("the original file-max is restored", restored);

    // The per-process half: the hard row is at the kernel's ceiling and cannot
    // be lifted past it, root or not.
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    let got = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0;
    r.check(
        "RLIMIT_NOFILE reports the kernel's hard ceiling",
        got && limit.rlim_max == 262_144,
    );
    if got {
        let mut over = libc::rlimit {
            rlim_cur: 1_048_576,
            rlim_max: 1_048_576,
        };
        let refused = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &over) };
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        r.check(
            "a hard RLIMIT_NOFILE past fs.nr_open is refused with EPERM",
            refused == -1 && errno == libc::EPERM,
        );
        // The ceiling itself is still settable, and the old pair comes back.
        over.rlim_cur = 262_144;
        over.rlim_max = 262_144;
        let at_ceiling = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &over) } == 0;
        r.check("the hard ceiling itself can be raised to", at_ceiling);
        let back = libc::rlimit {
            rlim_cur: limit.rlim_cur,
            rlim_max: limit.rlim_max,
        };
        let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &back) };
    }

    r.finish();
}
