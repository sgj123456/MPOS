//! t-mount-max - `/proc/sys/fs/mount-max` is the ceiling the next mount is
//! judged against, and reaching it is `ENOSPC`.
//!
//! Linux 4.9 added `fs.mount-max` for exactly the shape this program measures:
//! a local user could create bind mounts in a loop until the kernel ran out of
//! memory (the advisory behind the change names `MS_BIND`). This kernel's
//! mount table is a `Vec` the same way, so the ceiling is enforced in the table
//! and exposed under Linux's name and default (100 000).
//!
//! The program lowers the ceiling to *two mounts above what the namespace has
//! now*, so the third new mount is refused without creating five figures of
//! mountpoints under TCG. It reads the current count from `/proc/self/mounts`
//! rather than assuming the boot's own mounts, restores the original value in
//! every path, and unmounts what it made: a test that leaves a lowered ceiling
//! behind would fail the next program in the lane for the wrong reason.

use mpos_user_tests::Report;
use rustix::fs::{AtFlags, CWD, Mode, mkdirat, unlinkat};
use rustix::io::Errno;
use rustix::mount::{MountFlags, UnmountFlags, mount, unmount};

const MAX_FILE: &str = "/proc/sys/fs/mount-max";
const SRC: &str = "/tmp/t-mount-max_src";
const TARGETS: [&str; 3] = [
    "/tmp/t-mount-max_0",
    "/tmp/t-mount-max_1",
    "/tmp/t-mount-max_2",
];

fn read_count() -> Option<usize> {
    std::fs::read_to_string(MAX_FILE).ok()?.trim().parse().ok()
}

/// The mounts the namespace holds now: `/proc/self/mounts` has one line per
/// mount plus the root record, which is not an entry in the table.
fn current_mounts() -> usize {
    std::fs::read_to_string("/proc/self/mounts")
        .map(|text| text.lines().filter(|line| !line.is_empty()).count())
        .unwrap_or(0)
        .saturating_sub(1)
}

fn write_count(count: usize) -> bool {
    std::fs::write(MAX_FILE, format!("{count}\n")).is_ok()
}

fn main() {
    println!("t-mount-max");
    let mut r = Report::new();

    // A leftover from a programme that died before its cleanup: peel it first,
    // so the count this test reads is the boot's and not the fixture's.
    for target in TARGETS {
        let _ = unmount(target, UnmountFlags::empty());
        let _ = unlinkat(CWD, target, AtFlags::REMOVEDIR);
    }
    let _ = unlinkat(CWD, SRC, AtFlags::REMOVEDIR);

    let original = read_count();
    r.check(
        "mount-max reports a decimal ceiling",
        original.is_some_and(|count| count > 0),
    );
    let Some(original) = original else {
        r.finish();
    };
    r.check(
        "mount-max reports Linux's default on a fresh boot",
        original == 100_000,
    );

    let mounts = current_mounts();
    let ceiling = mounts + 2;
    let lowered = write_count(ceiling);
    r.check("the ceiling can be lowered", lowered);
    if !lowered {
        r.finish();
    }

    let made_source = mkdirat(CWD, SRC, Mode::from_raw_mode(0o755)).is_ok();
    let mut made = [false; 3];
    for (index, target) in TARGETS.iter().enumerate() {
        made[index] = mkdirat(CWD, *target, Mode::from_raw_mode(0o755)).is_ok();
    }
    r.check(
        "the bind source and targets are made",
        made_source && made.iter().all(|made| *made),
    );

    let first = mount(SRC, TARGETS[0], "none", MountFlags::BIND, None);
    let second = mount(SRC, TARGETS[1], "none", MountFlags::BIND, None);
    r.check(
        "two mounts below the ceiling succeed",
        first.is_ok() && second.is_ok(),
    );
    let third = mount(SRC, TARGETS[2], "none", MountFlags::BIND, None);
    r.check(
        "the next mount is refused with ENOSPC",
        third == Err(Errno::NOSPC),
    );
    // A ceiling below what is already mounted keeps the mounts alive and
    // refuses the next one - the same rule Linux's own `fs.mount-max` states.
    r.check(
        "mount-max still reports the configured ceiling",
        read_count() == Some(ceiling),
    );

    // Cleanup in every path: the lane's later programs share this namespace.
    for target in TARGETS {
        let _ = unmount(target, UnmountFlags::empty());
    }
    let restored = write_count(original);
    for target in TARGETS {
        let _ = unlinkat(CWD, target, AtFlags::REMOVEDIR);
    }
    let _ = unlinkat(CWD, SRC, AtFlags::REMOVEDIR);
    r.check("the original ceiling is restored", restored);

    r.finish();
}
