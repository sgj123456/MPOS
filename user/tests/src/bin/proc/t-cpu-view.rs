//! t-cpu-view - the five doors that describe this machine's CPUs agree.
//!
//! One fact - which processors the machine brought up - is published in five
//! places a program can read:
//!
//!   `sched_getaffinity(2)`                    the mask itself
//!   `/proc/stat`'s `cpuN` lines               one line per core
//!   `/sys/devices/system/cpu/online`          Linux's CPU-list spelling
//!   `/proc/cpuinfo`                           one `processor:` block per core
//!   `/proc/self/status`'s `Cpus_allowed_list` the same list, per task
//!
//! Three of those used to be literals - `Cpus_allowed: 1`, `online: 0` and a
//! single `processor: 0` block - while `sched_getaffinity` answered the real
//! online set. That is not a cosmetic divergence: `nproc` counts the syscall's
//! bits, `crashpad` sizes its thread list from `online`, `lscpu` counts
//! `processor` lines, and a monitor reading `status` believes the task is
//! pinned to one CPU. Measured 2026-12-04: `nproc` said 1 on a four-core guest.
//!
//! What this program checks is *agreement*, never a fixed number, so it holds
//! on a one-core machine and on a four-core one: every door must name the same
//! set. The one shape claim is Linux's - the hex word's width and the list's
//! compressed ranges - and both were measured on a current host (the cpufmt.c
//! probe, 16 CPUs): `Cpus_allowed: ffff`, `Cpus_allowed_list: 0-15`, a single
//! CPU 0 as `0001`/`0`, CPUs 0 and 2 as `0005`/`0,2`, and `offline` an empty
//! line when nothing is parked.
//!
//! The pin that matters most is the *movement*: this program narrows its own
//! mask with `sched_setaffinity`, and `status` must follow. A literal cannot
//! follow anything.

use mpos_user_tests::Report;

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// The value of a `name:\tvalue` line, trimmed. Linux pads the separator with
/// tabs and the two `/proc` renderings differ in how many.
fn field(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.strip_prefix(name)?;
        rest.strip_prefix(':').map(|v| v.trim().to_string())
    })
}

/// A Linux CPU list (`0-2,4-6`) as a bitmask, plus whether it parsed at all.
/// An empty string is the empty set - what `offline` holds when nothing is
/// parked - and is not an error.
fn parse_list(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() {
        return Some(0);
    }
    let mut set = 0u64;
    for part in text.split(',') {
        match part.split_once('-') {
            Some((first, last)) => {
                let first: u32 = first.parse().ok()?;
                let last: u32 = last.parse().ok()?;
                if last < first || last >= 64 {
                    return None;
                }
                for cpu in first..=last {
                    set |= 1u64 << cpu;
                }
            }
            None => {
                let cpu: u32 = part.parse().ok()?;
                if cpu >= 64 {
                    return None;
                }
                set |= 1u64 << cpu;
            }
        }
    }
    Some(set)
}

/// `sched_getaffinity(0)` into one word.
fn affinity() -> Option<u64> {
    let mut mask = [0u8; 8];
    let n = unsafe {
        libc::syscall(
            libc::SYS_sched_getaffinity,
            0i32,
            mask.len(),
            mask.as_mut_ptr() as usize,
        )
    };
    if n != 8 {
        return None;
    }
    Some(u64::from_le_bytes(mask))
}

/// Every core `/proc/stat` lists, as a mask.
fn stat_cores() -> (u64, u32) {
    let raw = read("/proc/stat").unwrap_or_default();
    let mut set = 0u64;
    let mut count = 0u32;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("cpu")
            && rest.starts_with(|c: char| c.is_ascii_digit())
            && let Some(n) = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u32>().ok())
            && n < 64
        {
            set |= 1u64 << n;
            count += 1;
        }
    }
    (set, count)
}

/// Every `processor` number `/proc/cpuinfo` carries, as a mask, and how many
/// blocks there were.
fn cpuinfo_processors() -> (u64, u32) {
    let raw = read("/proc/cpuinfo").unwrap_or_default();
    let mut set = 0u64;
    let mut count = 0u32;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("processor")
            && let Some(value) = rest.trim_start().strip_prefix(':')
            && let Ok(n) = value.trim().parse::<u32>()
            && n < 64
        {
            set |= 1u64 << n;
            count += 1;
        }
    }
    (set, count)
}

fn main() {
    println!("t-cpu-view");
    let mut r = Report::new();

    // Every claim below is measured on a real Linux host first (this program
    // run with `MPOS_ON_HOST=1`), so it holds there too: the doors agree, the
    // lists are the machine's, and a narrowed mask reads back. The one thing a
    // host run cannot check is a *host* difference, and there is none here -
    // `nr_cpu_ids` and the firmware's list are the same set on a machine that
    // starts every CPU it lists.
    let Some(mask) = affinity() else {
        r.check("sched_getaffinity answers an eight-byte mask", false);
        r.finish();
    };
    r.check(
        &format!("sched_getaffinity names at least the boot core ({mask:#x})"),
        mask & 1 == 1,
    );

    // Door 2: `/proc/stat`'s cpuN lines are the same set.
    let (stat, cores) = stat_cores();
    r.check(
        &format!("the file has one cpuN line per core ({cores})"),
        cores >= 1 && cores == mask.count_ones(),
    );
    r.check(
        &format!("`/proc/stat` lists the cores the syscall names ({stat:#x} vs {mask:#x})"),
        stat == mask,
    );

    // Door 3: `/sys/devices/system/cpu`'s four lists.
    let online = read("/sys/devices/system/cpu/online").and_then(|t| parse_list(&t));
    r.check(
        &format!("`online` names the same cores ({online:?})"),
        online == Some(mask),
    );
    let possible = read("/sys/devices/system/cpu/possible").and_then(|t| parse_list(&t));
    r.check(
        &format!("`possible` names the same cores ({possible:?})"),
        possible == Some(mask),
    );
    let present = read("/sys/devices/system/cpu/present").and_then(|t| parse_list(&t));
    r.check(
        &format!("`present` names the same cores ({present:?})"),
        present == Some(mask),
    );
    let offline = read("/sys/devices/system/cpu/offline").and_then(|t| parse_list(&t));
    r.check(
        &format!("`offline` is empty - every listed core runs ({offline:?})"),
        offline == Some(0),
    );

    // Door 4: `/proc/cpuinfo` has one block per core, and the numbers are the
    // same set. `lscpu` and every `nproc`-shaped reader counts these lines.
    let (info, blocks) = cpuinfo_processors();
    r.check(
        &format!("`/proc/cpuinfo` has one processor block per core ({blocks})"),
        blocks == mask.count_ones(),
    );
    r.check(
        &format!("`/proc/cpuinfo`'s processor numbers are the syscall's set ({info:#x})"),
        info == mask,
    );

    // Door 5: `/proc/self/status`'s two affinity lines, in Linux's two
    // spellings. The width is `ceil(bits / 4)` hex digits, zero-padded, where
    // `bits` is the highest CPU number this machine has plus one.
    let status = read("/proc/self/status").unwrap_or_default();
    let list = field(&status, "Cpus_allowed_list").and_then(|t| parse_list(&t));
    r.check(
        &format!("`Cpus_allowed_list` names the syscall's set ({list:?})"),
        list == Some(mask),
    );
    let hex = field(&status, "Cpus_allowed").unwrap_or_default();
    let parsed = u64::from_str_radix(&hex, 16).ok();
    r.check(
        &format!("`Cpus_allowed` spells the same set in hex ({hex:?})"),
        parsed == Some(mask),
    );
    // The width is the *machine's*, not the mask's: Linux pads the word to
    // `nr_cpu_ids`, so a task pinned to CPU 0 on a 16-CPU host still reads
    // `0001` - four digits - and the same task on a 4-CPU machine reads `1`.
    // `possible` is the machine's own set, so it is the width's source, and
    // deriving the width from `mask` would pass for a narrow mask by accident.
    let machine_bits = 64 - possible.unwrap_or(1).max(1).leading_zeros();
    let want_digits = machine_bits.div_ceil(4) as usize;
    r.check(
        &format!(
            "`Cpus_allowed` is zero-padded to the machine's width ({hex:?} is {} digits, want {want_digits})",
            hex.len()
        ),
        hex.len() == want_digits
            && hex
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase()),
    );
    // The NUMA half is a *different* question with a different answer: one node,
    // so `1`/`0` - and printing the CPU mask there would be the bug this file
    // exists to catch.
    r.check(
        "`Mems_allowed` names the one NUMA node",
        field(&status, "Mems_allowed").as_deref() == Some("1"),
    );
    r.check(
        "`Mems_allowed_list` names node 0",
        field(&status, "Mems_allowed_list").as_deref() == Some("0"),
    );

    // The movement: narrow this task's own mask and `status` must follow it on
    // the next read. A literal - `Cpus_allowed: 1` - cannot. The mask is put
    // back afterwards, because it is the machine's set the rest of the sweep
    // runs under.
    let mut one = [0u8; 8];
    one[0] = 1;
    let set = unsafe {
        libc::syscall(
            libc::SYS_sched_setaffinity,
            0i32,
            one.len(),
            one.as_ptr() as usize,
        )
    };
    let narrowed = read("/proc/self/status").unwrap_or_default();
    let narrowed_hex = field(&narrowed, "Cpus_allowed").unwrap_or_default();
    let narrowed_list = field(&narrowed, "Cpus_allowed_list").unwrap_or_default();
    r.check(
        &format!("a mask of one core reads back in `Cpus_allowed` ({narrowed_hex:?}, set {set})"),
        set == 0 && u64::from_str_radix(&narrowed_hex, 16).ok() == Some(1),
    );
    // The narrow word is still the machine's width - that is the claim the
    // padding exists for, and it is checked on a mask that would otherwise be
    // one digit wide.
    r.check(
        &format!("and is still {want_digits} digits wide ({narrowed_hex:?})"),
        narrowed_hex.len() == want_digits,
    );
    r.check(
        &format!("and in `Cpus_allowed_list` ({narrowed_list:?})"),
        narrowed_list.trim() == "0",
    );
    let bytes = mask.to_le_bytes();
    let _ = unsafe {
        libc::syscall(
            libc::SYS_sched_setaffinity,
            0i32,
            bytes.len(),
            bytes.as_ptr() as usize,
        )
    };
    let restored = read("/proc/self/status")
        .and_then(|t| field(&t, "Cpus_allowed_list"))
        .and_then(|t| parse_list(&t));
    r.check(
        &format!("the machine's mask is put back ({restored:?})"),
        restored == Some(mask),
    );

    r.finish()
}
