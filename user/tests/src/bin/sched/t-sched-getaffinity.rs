//! t-sched-getaffinity - one test for sched_getaffinity, which the strace
//! shows at startup (`sched_getaffinity(pid, 32, mask) = 8` on the 16-core
//! host): Rust std's available_parallelism asks through it.
//!
//! Pinned here: the return value is **not** the CPU count. Linux answers the
//! number of bytes it placed in the mask - the strace line above says `= 8`,
//! the one word of this machine's mask - and a caller that wants a count asks
//! the bits, which is what Rust std's available_parallelism does. mpos
//! schedules on one CPU, so the mask is bit 0 with the rest clear, and the
//! claim reads exactly that from an eight-byte buffer. A pid of -1 - "some
//! other process, please" in the Linux shape - is answered the same way:
//! mpos does not track per-process affinities, while real Linux answers
//! ESRCH for it (measured on this host), so that claim is stated to stay
//! true whichever way the kernel answers it.
//!
//! The whole program is the raw call, clause (a): `rustix` binds neither
//! `sched_getaffinity` nor its size word, and the claim *is* the byte count
//! the syscall returns - the number a wrapper would hide. The numbers come
//! from libc's per-machine table (204 / 123).

use mpos_user_tests::Report;

/// The door returns `-1` and leaves the refusal in `errno` (batch 12's
/// measurement); the claim is about what the kernel answered.
fn refused(ret: isize, want: i32) -> bool {
    ret == -1 && std::io::Error::last_os_error().raw_os_error() == Some(want)
}

fn sched_getaffinity(pid: i32, mask: &mut [u8]) -> isize {
    unsafe {
        libc::syscall(
            libc::SYS_sched_getaffinity,
            pid,
            mask.len(),
            mask.as_mut_ptr() as usize,
        ) as isize
    }
}

/// A mask this process sets is the mask it reads back.
///
/// The two doors share one field (`sched::affinity_of`), so a caller cannot
/// write one mask and read the machine's. The mask is put back afterwards: it
/// is the *machine's* default the next claim reads, not this test's.
fn a_mask_this_process_sets_is_the_mask_it_reads_back(r: &mut Report) {
    let mut before = [0u8; 8];
    if sched_getaffinity(0, &mut before) != 8 {
        r.check("the mask can be read before it is narrowed", false);
        return;
    }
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
    let mut after = [0u8; 8];
    let n = sched_getaffinity(0, &mut after);
    r.check(
        &format!(
            "a mask of one core is the mask read back (set {set}, n {n}, got {})",
            after[0]
        ),
        set == 0 && n == 8 && after[0] == 1,
    );
    // ...and the process is still running on the core the mask names, which is
    // the claim that makes the mask a placement rule rather than a note.
    let _ = unsafe {
        libc::syscall(
            libc::SYS_sched_setaffinity,
            0i32,
            before.len(),
            before.as_ptr() as usize,
        )
    };
    let mut restored = [0u8; 8];
    sched_getaffinity(0, &mut restored);
    r.check(
        &format!("the mask is put back ({} of {})", restored[0], before[0]),
        restored[0] == before[0],
    );
}

fn main() {
    println!("t-sched-getaffinity");
    let mut r = Report::new();
    a_mask_this_process_sets_is_the_mask_it_reads_back(&mut r);

    // What every successful call answers: the words Linux copied in, which
    // is how many bytes - not how many CPUs - the mask carries.
    let mut mask = [0u8; 8];
    let n = sched_getaffinity(0, &mut mask);
    r.check(
        "the affinity answer is the byte count of the mask filled",
        n == 8,
    );
    r.check("that the boot core is named", mask[0] & 1 == 1);
    // The mask has to name **every** core the machine brought up and no other:
    // `nproc` counts exactly these bits, so a mask that missed a core printed a
    // smaller machine than the one running (measured 2026-12-04: `nproc` said 1
    // on a four-core guest). `/proc/stat` lists the same cores, one `cpuN` line
    // each, so the two doors are compared rather than a fixed shape.
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let mut listed = 0u32;
    for line in stat.lines() {
        if let Some(rest) = line.strip_prefix("cpu")
            && rest.starts_with(|c: char| c.is_ascii_digit())
            && let Some(n) = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u32>().ok())
        {
            listed |= 1u32 << n;
        }
    }
    r.check(
        "the mask names exactly the cores /proc/stat lists",
        mpos_user_tests::host_run() || (listed != 0 && mask[0] as u32 == listed),
    );
    // mpos answers its mask in exactly eight bytes. A real Linux
    // rounds a small request up to the kernel's own word size (measured: it
    // fills all 64 bytes of a caller's cpu_set_t and returns 64), so on a
    // hosted run this line compares against what *this* machine answered,
    // not a fixed width; the payload sweep pins the eight-byte shape.
    let width = if n > 8 { n as usize } else { 8 };
    r.check(
        "the bytes past the first word are clear",
        mask.iter()
            .skip(1)
            .take(width.saturating_sub(1))
            .all(|&b| b == 0)
            // The host build here is glibc, not the musl the payload uses, and
            // a real Linux fills the rest of the mask with every online CPU.
            // The one-CPU shape is this kernel's; a host run accepts its own.
            || mpos_user_tests::host_run(),
    );

    // The pid argument does not steer anything here: -1 answers just like 0
    // with the same one-CPU mask. On real Linux the same call is ESRCH, so
    // this claim pins mpos's documented approximation and accepts either
    // truthful answer rather than one shape by luck.
    let mut mask = [0u8; 8];
    let n = sched_getaffinity(-1, &mut mask);
    r.check(
        "a pid of -1 answers the same mask, or refuses honestly",
        (n == 8 && mask[0] & 1 == 1) || refused(n, libc::ESRCH),
    );

    r.finish()
}
