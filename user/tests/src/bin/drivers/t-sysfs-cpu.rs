//! The CPU class in sysfs: the four lists that say which CPUs the machine runs.
//!
//! crashpad - the crash handler inside chromium - opens
//! `/sys/devices/system/cpu/online` before it can size its thread list, and a
//! tree without it makes the handler give up and guess. Linux's shape, measured
//! on a current host first: all four attributes are `0444`, each holds a CPU
//! list (`0-15` on that 16-way machine), and `offline` is empty.
//!
//! The claims below split: the *shape* (a parseable list, the `0444` word) is
//! checked on both machines, and the *value* against `sched_getaffinity`, which
//! is the kernel's own answer to "which CPUs does this task run on".
//!
//! That cross-check is the pin, and it is deliberately not a literal: an earlier
//! version asserted `online == [0]` because the scheduler was uniprocessor, and
//! it went red the moment a lane ran with four cores online - the file was
//! right and the pin was a stale premise. A literal that happens to match
//! today's machine cannot tell a correct list from a hardcoded one, and cannot
//! survive the machine it describes changing.

use mpos_user_tests::Report;

use std::fs;

const CPU: &str = "/sys/devices/system/cpu";

/// A Linux CPU list: a comma-separated run of single CPUs (`3`) and ranges
/// (`0-15`), with no spaces, and the trailing newline sysfs writes.
fn parse_cpu_list(text: &str) -> Option<Vec<u32>> {
    let body = text.strip_suffix('\n')?;
    if body.is_empty() {
        return Some(Vec::new());
    }
    let mut cpus = Vec::new();
    for part in body.split(',') {
        match part.split_once('-') {
            Some((first, last)) => {
                let first: u32 = first.parse().ok()?;
                let last: u32 = last.parse().ok()?;
                if first > last {
                    return None;
                }
                cpus.extend(first..=last);
            }
            None => cpus.push(part.parse().ok()?),
        }
    }
    Some(cpus)
}

fn read(path: &str) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// The CPUs this task may run on, as the kernel answers it.
///
/// `sched_getaffinity` is the door that does not go through sysfs, which is what
/// makes it a cross-check rather than a second reading of the same file.
fn online_cpus() -> u64 {
    let mut mask = [0u8; 8];
    let n = unsafe {
        libc::syscall(
            libc::SYS_sched_getaffinity,
            0i32,
            mask.len(),
            mask.as_mut_ptr() as usize,
        )
    };
    if n == 8 { u64::from_le_bytes(mask) } else { 0 }
}

/// A bitmask as the ascending CPU numbers it names - the same set a CPU list
/// spells out, so the two shapes can be compared directly.
fn bit_list(mask: u64) -> Vec<u32> {
    (0..64).filter(|cpu| mask & (1 << cpu) != 0).collect()
}

fn mode_of(path: &str) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .ok()
        .map(|m| m.permissions().mode() & 0o7777)
}

fn main() {
    let mut report = Report::new();
    let host = mpos_user_tests::host_run();

    // The class directory, and its four lists.
    report.check(
        "the CPU class is a directory",
        fs::metadata(CPU).map(|m| m.is_dir()).unwrap_or(false),
    );
    for name in ["online", "present", "possible", "offline"] {
        let path = format!("{CPU}/{name}");
        let body = read(&path);
        report.check(
            &format!("{name} is there and parses as a CPU list"),
            body.as_deref().and_then(parse_cpu_list).is_some(),
        );
        report.check(
            &format!("{name} carries a read-only attribute's word"),
            mode_of(&path) == Some(0o444),
        );
    }

    // The value is this machine's: one CPU, and nothing offline, because the
    // scheduler is uniprocessor and the one CPU is the one running.
    let online = read(&format!("{CPU}/online")).and_then(|t| parse_cpu_list(&t));
    let present = read(&format!("{CPU}/present")).and_then(|t| parse_cpu_list(&t));
    let possible = read(&format!("{CPU}/possible")).and_then(|t| parse_cpu_list(&t));
    let offline = read(&format!("{CPU}/offline")).and_then(|t| parse_cpu_list(&t));
    if host {
        // Whatever this machine has, the lists must agree with each other.
        report.check(
            "online is a non-empty list of CPUs",
            online.as_ref().is_some_and(|cpus| !cpus.is_empty()),
        );
        report.check(
            "every online CPU is also present and possible",
            online.as_ref().is_some_and(|cpus| {
                cpus.iter().all(|cpu| {
                    present.as_ref().is_some_and(|p| p.contains(cpu))
                        && possible.as_ref().is_some_and(|p| p.contains(cpu))
                })
            }),
        );
        println!(
            "note: the values checked here are this host's; the guest's are sched_getaffinity's"
        );
    } else {
        // The kernel's own answer, from a door that does not read sysfs: the
        // affinity mask a task is born with is every online CPU.
        let running = online_cpus();
        report.check(
            &format!("sched_getaffinity names the cores this machine runs ({running:#x})"),
            running != 0,
        );
        report.check(
            "online names exactly those cores",
            online.as_deref() == Some(bit_list(running).as_slice()),
        );
        report.check(
            "present names them too",
            present.as_deref() == Some(bit_list(running).as_slice()),
        );
        report.check(
            "possible names them too",
            possible.as_deref() == Some(bit_list(running).as_slice()),
        );
        report.check("nothing is offline", offline == Some(Vec::new()));
        // The other door that answers the same question: `/proc/stat` prints one
        // `cpuN` line per core, and the two files are the same fact read twice.
        //
        // The first line is the machine's own total, spelled `cpu ` - a word and
        // then a space - while a core's is `cpuN`, the number flush against the
        // prefix. Reading the total as a core is not a harmless off-by-one: its
        // first field is the machine's age in ticks, so the list came out
        // `[23590, 0, 1, 2, 3]` and the claim was comparing an uptime with a CPU
        // set (measured, this machine's `cpu` line twelve seconds in).
        let stat = read("/proc/stat").unwrap_or_default();
        let lines: Vec<u32> = stat
            .lines()
            .filter_map(|line| line.strip_prefix("cpu"))
            .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            .filter_map(|rest| rest.split_whitespace().next())
            .filter_map(|n| n.parse().ok())
            .collect();
        report.check(
            &format!("/proc/stat prints one cpuN line per core ({lines:?})"),
            lines == bit_list(running),
        );
    }

    report.finish();
}
