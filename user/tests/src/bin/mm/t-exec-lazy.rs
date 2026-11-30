//! t-exec-lazy - `execve` of a file-backed image is a statement about
//! *residency*, not a stopwatch.
//!
//! The eager load this program exists to keep out read every page of every
//! `PT_LOAD` segment and placed every frame of it inside `execve` itself: an
//! image's whole cost was paid up front, and every page of it was a private
//! anonymous copy by the time the program ran its first instruction. The lazy
//! load maps the segments as VMAs over the file and faults each page in on
//! first touch - which is what Linux's `elf_map` does, and what makes a
//! 296 MB binary executable on a machine with a fraction of that free.
//!
//! The claims here are the behavioural ones, so none of them can pass on a
//! fast host or a lucky lane:
//!
//! * the executable's own `r-x` mapping reports `Anonymous: 0` in `smaps` -
//!   under the eager load the image was recorded as an eager range, which the
//!   maps reader classifies as the process's own anonymous memory, so the
//!   same line reported the whole segment;
//! * `.bss` is anonymous demand memory: `minflt` grows when a fresh `.bss`
//!   span is first written, which an eager fill (which placed those frames at
//!   exec time) cannot show;
//! * and the first byte of `.bss` reads zero, which is the padzero promise
//!   the lazy loader must keep for the partial page the file's last bytes
//!   share with `.bss`.
//!
//! A fourth claim is about the address *description* rather than the memory:
//! `madvise(MADV_DONTNEED)` over the program's own code page answers `0` -
//! the range is a real mapping now - and calling through it afterwards still
//! works, because the fault path re-reads the page from the file, exactly the
//! "repopulating the memory contents from the underlying mapped file" the
//! `madvise(2)` man page promises for a file-backed mapping.

use mpos_user_tests::Report;

const PAGE: usize = 4096;
/// 2 MiB of `.bss`: large enough that the fault-driven fill is unmistakable
/// in `minflt`, small enough for one memset pass on the slowest lane.
const BSS_LEN: usize = 512 * PAGE;

static mut BSS: [u8; BSS_LEN] = [0u8; BSS_LEN];

/// A function whose first page the DONTNEED claim drops and then calls
/// through. `#[inline(never)]` keeps the body addressable and the call real.
#[inline(never)]
fn probed() -> u32 {
    0x5a5a_5a5a
}

/// `/proc/self/exe`, the way the kernel records it.
fn exe_path() -> String {
    let mut buf = vec![0u8; 4096];
    // SAFETY: a `readlink` into a buffer this call owns.
    let n = unsafe { libc::readlink(c"/proc/self/exe".as_ptr(), buf.as_mut_ptr().cast(), 4095) };
    if n < 0 {
        String::from("/proc/self/exe")
    } else {
        buf.truncate(n as usize);
        String::from_utf8_lossy(&buf).into_owned()
    }
}

/// One mapping of a `smaps` body: the header line's fields and the `Anonymous:`
/// figure that follows it.
struct Mapping {
    perms: String,
    inode: u64,
    name: String,
    anonymous_kb: u64,
}

/// Walk a `smaps` body into its mappings. A header line is the one whose
/// first field carries the `start-end` dash; every `Anonymous:` line belongs
/// to the mapping read most recently.
fn mappings_of(text: &str) -> Vec<Mapping> {
    let mut out: Vec<Mapping> = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.is_empty() {
            continue;
        }
        if fields[0].contains('-') {
            let perms = fields.get(1).map(|s| s.to_string()).unwrap_or_default();
            let inode = fields.get(4).and_then(|s| s.parse().ok()).unwrap_or(0);
            let name = fields.get(5..).unwrap_or(&[]).join(" ");
            out.push(Mapping {
                perms,
                inode,
                name,
                anonymous_kb: 0,
            });
        } else if fields[0] == "Anonymous:"
            && let Some(last) = out.last_mut()
        {
            last.anonymous_kb = fields.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        }
    }
    out
}

/// `getrusage(RUSAGE_SELF)`'s `ru_minflt` - the second door over the same
/// counter `/proc/self/stat`'s field 10 reports.
fn ru_minflt() -> u64 {
    let mut usage: libc::rusage = unsafe { core::mem::zeroed() };
    // SAFETY: a `getrusage` into a buffer this call owns.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return u64::MAX;
    }
    usage.ru_minflt as u64
}

/// The child's own `minflt`, read out of `/proc/self/stat`'s tenth field.
fn minflt() -> u64 {
    let text = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    // Field 2 (comm) may carry spaces inside parens; everything after the
    // final ')' is field 3 onward. Words: state(3), ppid(4), pgrp(5),
    // session(6), tty(7), tpgid(8), flags(9), **minflt(10)**, cminflt(11) -
    // so minflt is the eighth word after the paren. Measured on Linux 7.3.6
    // against `getrusage`: nth(7) read 975 where `ru_minflt` read 989 and
    // nth(8) - cminflt, the reaped children's count - read 0.
    let after = text.rsplit_once(')').map(|(_, rest)| rest).unwrap_or("");
    after
        .split_whitespace()
        .nth(7)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

fn main() {
    println!("t-exec-lazy");
    // The claim is the first machine's: the second declares no `mpos_lazy_exec`
    // (its lazy exec wedges a lane in the block path, item 433's named gap), so
    // its exec keeps the eager fill and there is nothing here to measure. The
    // sweep leaves this program out through aarch64's `gaps` too; this branch
    // is for a run that names it by hand.
    #[cfg(not(target_arch = "x86_64"))]
    {
        println!("t-exec-lazy: skipped (this machine's exec image is not demand-paged)");
        return;
    }
    let mut r = Report::new();

    let exe = exe_path();
    let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap_or_default();
    let mappings = mappings_of(&smaps);

    // --- the image is file-backed, not an anonymous copy ---
    let exec_lines: Vec<&Mapping> = mappings
        .iter()
        .filter(|m| m.perms.contains('x') && m.name == exe)
        .collect();
    r.check(
        "the executable's own mapping is described by its path",
        !exec_lines.is_empty(),
    );
    for (index, m) in exec_lines.iter().enumerate() {
        r.check(
            &format!(
                "the executable's r-x mapping {index} reports Anonymous: 0 (lazy, not a copy)"
            ),
            m.anonymous_kb == 0,
        );
        r.check(
            &format!("the executable's mapping {index} carries its file's inode"),
            m.inode > 0,
        );
    }

    // The interpreter, when this program is dynamically linked: the same
    // claim, over the file the kernel mapped for `PT_INTERP`.
    let interp_lines: Vec<&Mapping> = mappings
        .iter()
        .filter(|m| m.name.contains("ld-musl") || m.name.contains("ld-linux"))
        .collect();
    for (index, m) in interp_lines.iter().enumerate() {
        r.check(
            &format!("the interpreter's mapping {index} reports Anonymous: 0"),
            m.anonymous_kb == 0,
        );
    }

    // --- `.bss` is anonymous demand memory ---
    // SAFETY: a single-threaded read of this program's own static.
    let first = unsafe { core::ptr::read_volatile(&raw const BSS[0]) };
    r.check(
        "the first byte of .bss reads zero before it is touched",
        first == 0,
    );

    let before = minflt();
    let before_ru = ru_minflt();
    // SAFETY: a single-threaded write of this program's own static.
    unsafe {
        core::ptr::write_bytes(&raw mut BSS as *mut u8, 0x5a, BSS_LEN);
    }
    let after = minflt();
    let after_ru = ru_minflt();
    // The whole span faulted in - an eager fill placed it at exec time, so
    // `minflt` would not move. A small tolerance for the pages the runtime
    // touched between the two readings; two pages is well under the span.
    r.check(
        &format!(
            "writing fresh .bss grows minflt by the span it faulted in (stat {before} -> {after}, rusage {before_ru} -> {after_ru})"
        ),
        after >= before + ((BSS_LEN / PAGE) as u64) - 2,
    );

    // --- a released code page is re-read from the file ---
    let code = probed as *const () as usize;
    let page = code & !(PAGE - 1);
    let advice = unsafe { libc::madvise(page as *mut libc::c_void, PAGE, libc::MADV_DONTNEED) };
    r.check(
        "MADV_DONTNEED over the program's own code page answers 0",
        advice == 0,
    );
    let value = probed();
    r.check(
        "calling through a released code page still works",
        value == 0x5a5a_5a5a,
    );

    r.finish();
}
