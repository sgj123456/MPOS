//! t-sysctl-net - a `/proc/sys/net` knob this kernel does not act on refuses
//! the write instead of accepting it.
//!
//! The knobs under `/proc/sys/net/ipv4` are Linux's shipped defaults: the
//! network stack is smoltcp, and no packet consults `rp_filter`,
//! `accept_redirects` or `tcp_syncookies`. They used to accept a write
//! (`|_| Ok(())`), so a program that tuned one was told `0` and the kernel kept
//! behaving the old way - a success the caller cannot branch on.
//!
//! Measured here: the read answers Linux's default, and the write is
//! `EOPNOTSUPP` with the value **unchanged** - which is the pair a caller can
//! act on ("I could not set it") rather than a silent no-op.

use mpos_user_tests::{Report, host_run};

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
}

fn main() {
    println!("t-sysctl-net");
    let mut r = Report::new();

    // A host Linux *does* act on these, so the refusal is this kernel's
    // answer and not Linux's - no claim can run against the host.
    if host_run() {
        println!(
            "note: a host Linux serves these knobs, so the refusal this pin asserts is \
             this kernel's own answer for a knob it does not act on; no claim runs here"
        );
        r.finish();
    }

    let knobs = [
        ("/proc/sys/net/ipv4/tcp_syncookies", "1"),
        ("/proc/sys/net/ipv4/tcp_rfc1337", "0"),
        ("/proc/sys/net/ipv4/conf/all/rp_filter", "0"),
        ("/proc/sys/net/ipv4/conf/all/accept_redirects", "1"),
    ];
    for (path, default) in knobs {
        r.check(
            &format!("{path} reads Linux's default ({default})"),
            read(path).as_deref() == Some(default),
        );
        let before = read(path);
        let wrote = std::fs::write(path, "2\n");
        r.check(
            &format!("and a write to it is refused, not accepted ({wrote:?})"),
            wrote.as_ref().is_err_and(|e| {
                e.raw_os_error() == Some(libc::EOPNOTSUPP)
                    || e.raw_os_error() == Some(libc::EACCES)
                    || e.raw_os_error() == Some(libc::EPERM)
            }),
        );
        r.check(
            &format!("and the value is unchanged after the refusal ({before:?})"),
            read(path) == before,
        );
    }

    // The contrast: a knob the kernel does act on takes the write and reads it
    // back, which is the shape this family was missing.
    let path = "/proc/sys/kernel/hostname";
    let before = read(path);
    let wrote = std::fs::write(path, "t-sysctl-net\n");
    r.check(
        &format!("a knob the kernel acts on takes the write ({wrote:?})"),
        wrote.is_ok(),
    );
    r.check(
        "and reads it back",
        read(path).as_deref() == Some("t-sysctl-net"),
    );
    let _ = std::fs::write(path, format!("{}\n", before.unwrap_or_default()));

    r.finish()
}
