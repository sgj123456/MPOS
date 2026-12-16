//! What a byte costs: one file, read a page at a time, and mapped a page at a
//! time - the two shapes a loader and a compiler actually use.
//!
//! `probe_read_shape reads  <path> [pages]`  : 4 KiB reads, one at a time,
//!     sequential. Prints each of the first 40 in microseconds, then the
//!     min/p50/p90/max, which is how a *demand run* is told from a per-page
//!     device request: a run makes one read in sixteen cost the device and the
//!     other fifteen a cache hit.
//! `probe_read_shape faults <path> [MiB]`    : maps the file privately and
//!     touches every page, then drops the mappings (madvise DONTNEED) and
//!     touches them again. The first pass is the cold page, the second the one
//!     the block cache already holds - the pair is what separated "the device
//!     is slow" from "the read path plans a fetch it does not need".
//!
//! Built for the guest with `rustc -O --target x86_64-unknown-linux-musl`
//! (the static binary §10.18's tables were read from), and it runs on the host
//! unchanged, which is where the right-hand column of those tables came from.

use std::io::Read;
use std::time::Instant;

#[inline(always)]
unsafe fn sys6(n: i64, a: i64, b: i64, c: i64, d: i64, e: i64, f: i64) -> i64 {
    let ret: i64;
    core::arch::asm!(
        "syscall",
        inlateout("rax") n => ret,
        in("rdi") a, in("rsi") b, in("rdx") c, in("r10") d, in("r8") e, in("r9") f,
        lateout("rcx") _, lateout("r11") _,
        options(nostack)
    );
    ret
}

fn reads(path: &str, pages: usize) {
    let mut f = std::fs::File::open(path).expect("open");
    let mut buf = vec![0u8; 4096];
    let mut t = Vec::new();
    for _ in 0..pages {
        let s = Instant::now();
        let n = f.read(&mut buf).expect("read");
        t.push(s.elapsed().as_secs_f64() * 1e6);
        if n == 0 {
            break;
        }
    }
    let first: Vec<String> = t.iter().take(40).map(|v| format!("{v:.1}")).collect();
    println!("first40: {}", first.join(" "));
    let mut s = t.clone();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let sum: f64 = s.iter().sum();
    println!(
        "reads n={} min {:.1} p50 {:.1} p90 {:.1} max {:.1} avg {:.1} us/4k",
        s.len(),
        s[0],
        s[s.len() / 2],
        s[s.len() * 9 / 10],
        s[s.len() - 1],
        sum / s.len() as f64
    );
}

fn faults(path: &str, mb: usize) {
    use std::os::unix::io::AsRawFd;
    let len = mb * 1024 * 1024;
    let fd = std::fs::File::open(path).expect("open");
    let p = unsafe { sys6(9, 0, len as i64, 1, 2, fd.as_raw_fd() as i64, 0) };
    assert!(p > 0, "mmap {p}");
    for pass in 1..=2 {
        if pass == 2 {
            // Drop the mappings so the next touch faults again; the block
            // cache is untouched, which is the whole point of the pair.
            unsafe { sys6(28, p, len as i64, 4, 0, 0, 0) };
        }
        let t = Instant::now();
        let mut acc = 0u64;
        let mut i = 0usize;
        while i < len {
            acc += unsafe { ((p as usize + i) as *const u8).read_volatile() } as u64;
            i += 4096;
        }
        let s = t.elapsed().as_secs_f64();
        println!(
            "faults pass{} {:3} MiB: {:7.1} ms {:6.1} us/4k sum={}",
            pass,
            mb,
            s * 1e3,
            s * 1e6 / (len as f64 / 4096.0),
            acc & 1
        );
    }
}

fn main() {
    let what = std::env::args().nth(1).unwrap_or_default();
    let path = std::env::args().nth(2).unwrap_or_default();
    let n: usize = std::env::args()
        .nth(3)
        .and_then(|s| s.parse().ok())
        .unwrap_or(256);
    match what.as_str() {
        "reads" => reads(&path, n),
        "faults" => faults(&path, n),
        _ => println!("usage: probe_read_shape reads|faults <path> [count]"),
    }
}
