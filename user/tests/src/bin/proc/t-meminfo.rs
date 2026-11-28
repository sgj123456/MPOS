//! t-meminfo - `/proc/meminfo` is a *keyed* file, and its consumer requires
//! the keys, not a plausible-looking three-line body.
//!
//! `rustup` asks for the process memory limit before it unpacks a toolchain.
//! The question goes through `effective-limits`, which asks `sys-info` 0.9.0
//! for `mem_info()`; on Linux that function opens `/proc/meminfo`, parses it
//! into a map and then *requires* `MemTotal`, `MemFree`, `Buffers`, `Cached`,
//! `MemAvailable` (or `SReclaimable` + `Shmem`), `SwapTotal` and `SwapFree`.
//! A missing key is its `Error::Unknown`, which `effective-limits` reports as
//! `sysinfo failure` and `rustup` logs as `can't determine memory limit:
//! sysinfo failure` (`docs/notes/` §8.0.22, item 344; §8.0.21 for the cgroup
//! read that came first).
//!
//! This kernel's file carried only `MemTotal`/`MemFree`/`MemAvailable`, so the
//! parse failed at `Buffers` - the open and the read had both succeeded. The
//! fix added the missing keys with this machine's honest values (no buffer
//! cache and no swap, so those fields are zero) and left out the lines it has
//! no counter for rather than printing zeros there. The claims below are the
//! contract: every required key exactly once, in kB, with the relations the
//! allocator's own numbers satisfy. The zero claims and the
//! `kB`-on-every-line claim are this machine's and are skipped on the host,
//! whose file also carries unitless counters (`HugePages_Total`).

use mpos_user_tests::{Report, host_run};

/// One parsed line: the label as it is written (`MemTotal:`), the number, and
/// the unit word after it.
type Line = (String, u64, String);

fn read_meminfo() -> Option<Vec<Line>> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let key = fields.next()?;
        let value: u64 = fields.next()?.parse().ok()?;
        // Linux prints a unit after the value for the size lines and omits it
        // for the bare counters (`HugePages_Total`, `HugePages_Free`, ...), so
        // the unit is optional here. This kernel's own file writes `kB` on
        // every line, which the guest-only claim below asserts.
        let unit = fields.next().unwrap_or("").to_string();
        if fields.next().is_some() {
            return None;
        }
        lines.push((key.to_string(), value, unit));
    }
    Some(lines)
}

fn value(lines: &[Line], key: &str) -> Option<u64> {
    lines.iter().find(|(k, _, _)| k == key).map(|(_, v, _)| *v)
}

fn main() {
    let mut r = Report::new();

    let Some(lines) = read_meminfo() else {
        r.check("the machine has a parseable /proc/meminfo", false);
        r.finish();
    };

    // The keys `sys-info` 0.9.0 requires, and the one it accepts as a fallback
    // for MemAvailable. A key appearing twice is a parse ambiguity, so this
    // counts occurrences rather than merely finding one.
    let required = [
        "MemTotal:",
        "MemFree:",
        "Buffers:",
        "Cached:",
        "SwapTotal:",
        "SwapFree:",
    ];
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|key| value(&lines, key).is_none())
        .collect();
    let duplicated: Vec<&str> = required
        .iter()
        .copied()
        .filter(|key| lines.iter().filter(|(k, _, _)| k == key).count() > 1)
        .collect();
    r.check(
        &format!(
            "every key the memory query requires is there once (missing {missing:?}, duplicated {duplicated:?})"
        ),
        missing.is_empty() && duplicated.is_empty(),
    );

    // MemAvailable is the one required key with a documented fallback; either
    // the key itself or both fallback keys satisfies the parser.
    let available = value(&lines, "MemAvailable:");
    let fallback = value(&lines, "SReclaimable:").zip(value(&lines, "Shmem:"));
    r.check(
        &format!(
            "and the available figure is a key, not something a reader derives (MemAvailable={available:?}, fallback={fallback:?})"
        ),
        available.is_some() || fallback.is_some(),
    );

    // The required keys keep Linux's relative order. A parser that scans for a
    // key does not care, but the file's shape is Linux's, and `SwapCached`
    // sitting between `Cached` and the swap totals is where a reader of the
    // file expects it.
    let order = [
        "MemTotal:",
        "MemFree:",
        "MemAvailable:",
        "Buffers:",
        "Cached:",
        "SwapCached:",
        "SwapTotal:",
        "SwapFree:",
    ];
    let mut seen = 0usize;
    let mut ordered = true;
    for (key, _, _) in &lines {
        if seen < order.len() && key == order[seen] {
            seen += 1;
        } else if order.contains(&key.as_str()) {
            ordered = false;
        }
    }
    r.check(
        &format!("the required keys are in Linux's order ({seen} of 8)"),
        ordered && seen == order.len(),
    );

    let (Some(total), Some(free)) = (value(&lines, "MemTotal:"), value(&lines, "MemFree:")) else {
        r.check("the machine reports a total and a free figure", false);
        r.finish();
    };
    // The allocator's frames are 4 KiB, so `MemTotal` is a whole number of
    // pages however the host's own total is built - Linux reports `totalram`
    // the same way.
    r.check(
        &format!(
            "MemTotal is a page-granular figure ({total} kB, {} pages)",
            total / 4
        ),
        total > 0 && total % 4 == 0,
    );
    r.check(
        &format!("MemFree is within the total ({free} <= {total})"),
        free <= total,
    );
    if let Some(available) = available {
        r.check(
            &format!("MemAvailable is between free and total ({free} <= {available} <= {total})"),
            available >= free && available <= total,
        );
    }

    if host_run() {
        r.finish();
    }

    // The unit is part of this machine's parse: every line it writes is
    // `<number> kB`, and nothing past the unit. `sys-info` reads the second word
    // as a bare u64 and never looks at the third, but `free` prints "MiB" from
    // it. This is guest-only because a real host's file also carries unitless
    // counters (`HugePages_Total`), which are Linux's shape rather than a
    // missing unit.
    let bad_units: Vec<&str> = lines
        .iter()
        .filter(|(_, _, unit)| unit != "kB")
        .map(|(k, _, _)| k.as_str())
        .collect();
    r.check(
        &format!("every line says kB and nothing past it (bad units: {bad_units:?})"),
        bad_units.is_empty(),
    );

    // This machine keeps no block-device buffer cache and no swap, so those
    // names answer zero. Pinning the zero matters: a "plausible" number here
    // would be memory no counter holds, and it would change what `free`
    // subtracts from the total.
    for key in [
        "Buffers:",
        "Cached:",
        "SwapCached:",
        "SwapTotal:",
        "SwapFree:",
    ] {
        let got = value(&lines, key);
        r.check(
            &format!("{key} is zero, this machine having no such memory ({got:?})"),
            got == Some(0),
        );
    }

    // `MemAvailable` is `MemFree` here because there is no reclaimable cache to
    // add: the ext4 driver's block cache is bounded and not reclaimable, so it
    // is not `Cached`. A number above free would promise memory the machine
    // cannot take back.
    r.check(
        &format!("MemAvailable is MemFree, there being no reclaimable cache ({available:?})"),
        available == Some(free),
    );

    r.finish();
}
