// probe_sleep_overshoot.rs - how far past its deadline a `nanosleep` returns,
// by requested duration.
//
// Build: rustc -O -C strip=symbols --edition 2021 \
//            --target x86_64-unknown-linux-musl probe_sleep_overshoot.rs \
//            -o probe-sleep-overshoot
// Run:   stage the binary into the guest (a throwaway initramfs whose `/init`
//        runs it and powers off, the way `p9bench-boot.sh` stages `bench.bin`),
//        or run it from a rootfs. 100 calls per duration.
//
// It answers the question `docs/notes/` §10.17 asks: is a sub-tick wait late
// because of the one-shot's ns-to-counts conversion, or because the wait was
// handed to the periodic tick?
//
//   * a **proportional** error is the conversion - it shows in the `min` column,
//     and it is a fraction of the request;
//   * a **quantised** one is the tick - the sample lands a whole period (4 ms at
//     250 Hz) after the deadline, and it shows in the buckets, not in the min.
//
// Measured 2026-12-16, four-core KVM, before §10.17's fix: `min` was 21-50 us
// late (the conversion is fine - a host Linux with the same shape is 50-60 us
// late on its own timer slack), while 2 ms requests landed at 3.6-4.0 ms in 86
// of 100 calls.

use core::arch::asm;
use std::io::Write;

#[inline(always)]
unsafe fn sys(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> isize {
    let ret: isize;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") n as isize => ret,
            in("rdi") a, in("rsi") b, in("rdx") c,
            in("r10") d, in("r8") e, in("r9") f,
            lateout("rcx") _, lateout("r11") _, options(nostack),
        );
    }
    ret
}

fn now() -> u64 {
    let mut ts = [0i64; 2];
    unsafe { sys(228, 1, ts.as_mut_ptr() as u64, 0, 0, 0, 0) };
    (ts[0] as u64) * 1_000_000_000 + ts[1] as u64
}

fn sleep_ns(ns: i64) {
    let mut req = [0i64, ns];
    unsafe { sys(35, req.as_mut_ptr() as u64, 0, 0, 0, 0, 0) };
}

fn measure(us: u64, n: usize) {
    let mut min = u64::MAX;
    let mut max = 0u64;
    let mut sum = 0u64;
    // Overshoot buckets of 200 us, 0..40 (8 ms): one tick is 4 ms, so a wait
    // served by the tick lands at bucket 15-20 and a converted one at bucket 0.
    let mut buckets = [0u32; 41];
    for _ in 0..n {
        let t0 = now();
        sleep_ns((us * 1000) as i64);
        let t1 = now();
        let took = t1 - t0;
        let over = took.saturating_sub(us * 1000);
        min = min.min(took);
        max = max.max(took);
        sum += took;
        buckets[(over / 200_000).min(40) as usize] += 1;
    }
    print!(
        "sleep {us:>5} us: min {:>7} us  avg {:>7} us  max {:>7} us  |",
        min / 1000,
        sum / n as u64 / 1000,
        max / 1000
    );
    for (i, c) in buckets.iter().enumerate() {
        if *c > 0 {
            print!(" +{i}x200us:{c}");
        }
    }
    println!();
    let _ = std::io::stdout().flush();
}

fn main() {
    println!("probe-sleep-overshoot");
    for us in [100u64, 250, 500, 750, 1000, 1500, 2000, 2500, 3000, 3500, 3900, 4500, 8000] {
        measure(us, 100);
    }
    println!("probe-sleep-overshoot: done");
}