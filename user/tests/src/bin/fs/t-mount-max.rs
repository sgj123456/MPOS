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

    // ---- The machine's own mount store ----
    //
    // `fs.mount-max` bounds ONE namespace, every namespace has a table, and a
    // namespace copy carries every record - so the per-namespace number is a
    // multiplier, not the machine's bound. `mount-bytes` is the read-only
    // usage companion and `mount-max-bytes` the ceiling. The reads make both
    // directions visible without this test knowing the kernel's record size:
    // a mount must move the store and an unmount must put it back exactly.
    // Writing the ceiling to zero is the refusal's own shape (ENOMEM, Linux's
    // answer when a mount copy cannot allocate), and a write above the
    // built-in bound is refused so the budget cannot be raised out of the way.
    const BUDGET: &str = "/proc/sys/fs/mount-max-bytes";
    const USED: &str = "/proc/sys/fs/mount-bytes";
    let read_number = |path: &str| {
        std::fs::read_to_string(path)
            .ok()?
            .trim()
            .parse::<usize>()
            .ok()
    };
    let default = read_number(BUDGET);
    r.check(
        "the machine's mount budget reports its default",
        default == Some(64 << 20),
    );
    let used_before = read_number(USED);
    r.check(
        "and the store reports what the boot holds",
        used_before.is_some_and(|used| used > 0),
    );

    // Its own paths, peeled first: the section above has already removed its
    // source and targets, and a leftover from a programme that died before its
    // cleanup must not make this section's fixture fail.
    const BSRC: &str = "/tmp/t-mount-max_budget_src";
    const BTARGET: &str = "/tmp/t-mount-max_budget_0";
    let _ = unmount(BTARGET, UnmountFlags::empty());
    let _ = unlinkat(CWD, BTARGET, AtFlags::REMOVEDIR);
    let _ = unlinkat(CWD, BSRC, AtFlags::REMOVEDIR);

    let remade = mkdirat(CWD, BSRC, Mode::from_raw_mode(0o755)).is_ok()
        && mkdirat(CWD, BTARGET, Mode::from_raw_mode(0o755)).is_ok();
    r.check("the budget's source and target are made", remade);
    let mounted = mount(BSRC, BTARGET, "none", MountFlags::BIND, None).is_ok();
    let used_mounted = read_number(USED);
    let grew = match (used_mounted, used_before) {
        (Some(after), Some(before)) => after > before,
        _ => false,
    };
    r.check("a mount is charged to the machine's store", mounted && grew);
    let _ = unmount(BTARGET, UnmountFlags::empty());
    r.check(
        "and unmounting returns exactly what it took",
        read_number(USED) == used_before,
    );

    let zeroed = std::fs::write(BUDGET, "0\n").is_ok();
    let refused = mount(BSRC, BTARGET, "none", MountFlags::BIND, None);
    r.check(
        "a full machine store refuses the next mount with ENOMEM",
        zeroed && refused == Err(Errno::NOMEM),
    );
    // A kernel that served the mount above would leave the target busy; peel it
    // so the *next* claim reads the ceiling and not this one's failure.
    let _ = unmount(BTARGET, UnmountFlags::empty());
    let restored_budget =
        default.is_some_and(|value| std::fs::write(BUDGET, format!("{value}\n")).is_ok());
    let remounted = mount(BSRC, BTARGET, "none", MountFlags::BIND, None).is_ok();
    r.check(
        "and restoring the ceiling serves it again",
        restored_budget && remounted,
    );
    let _ = unmount(BTARGET, UnmountFlags::empty());

    let above = default.unwrap_or(0).saturating_add(1);
    let refused_raise = std::fs::write(BUDGET, format!("{above}\n")).is_err();
    r.check(
        "a write above the machine's bound is refused",
        refused_raise && read_number(BUDGET) == default,
    );

    for target in [BSRC, BTARGET] {
        let _ = unlinkat(CWD, target, AtFlags::REMOVEDIR);
    }

    r.finish();
}
