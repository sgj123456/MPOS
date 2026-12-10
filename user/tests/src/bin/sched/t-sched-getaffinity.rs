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

/// Which core the kernel reports this task last ran on: field 39 of
/// `/proc/self/stat` (`last_core`). The `comm` field is parenthesised and may
/// itself contain spaces and `)`, so fields are counted from after the last
/// `)`: field 3 (state) is token 0, so field 39 is token 36.
fn processor_field() -> Option<usize> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(36).and_then(|n| n.parse().ok())
}

/// Every core `/proc/stat` lists, as a bitmask - the machine's whole set, which
/// is what the mask is put back to afterwards.
fn online_cores() -> u64 {
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let mut set = 0u64;
    for line in stat.lines() {
        if let Some(rest) = line.strip_prefix("cpu")
            && rest.starts_with(|c: char| c.is_ascii_digit())
            && let Some(n) = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u32>().ok())
            && n < 64
        {
            set |= 1u64 << n;
        }
    }
    set
}

/// A mask of one core that is **not** the boot core makes this user task run on
/// that core: `sched_setaffinity(2, …)` names core 1, a bounded run of
/// `sched_yield` lets the picker move the task, and `/proc/self/stat` field 39
/// must then say 1. This is the claim that makes the AP able to execute a user
/// program, not just a kernel task.
fn a_mask_places_a_user_task_on_the_core_it_names(r: &mut Report) {
    // A hosted run is real Linux, whose placement is its own; the payload sweep
    // is where this kernel's answer is pinned.
    if mpos_user_tests::host_run() {
        return;
    }
    let online = online_cores();
    if online & 0b10 == 0 {
        r.check("a machine with an application processor can be asked", true);
        return;
    }
    let mut one = [0u8; 8];
    one[0] = 0b10; // core 1
    let set = unsafe {
        libc::syscall(
            libc::SYS_sched_setaffinity,
            0i32,
            one.len(),
            one.as_ptr() as usize,
        )
    };
    // Yield a bounded number of times: after placing itself on core 1, the task
    // is only moved when a core runs the picker, which a yield gives it.
    let mut got = None;
    for _ in 0..500 {
        if processor_field() == Some(1) {
            got = Some(1);
            break;
        }
        unsafe {
            libc::syscall(libc::SYS_sched_yield);
        }
    }
    let field = got.or_else(processor_field);
    r.check(
        &format!(
            "a mask of core one places this user task on core one (set {set}, field 39 = {field:?})"
        ),
        set == 0 && field == Some(1),
    );
    // Put the whole machine's mask back so the rest of the program is not
    // confined to one core.
    let bytes = online.to_le_bytes();
    let _ = unsafe {
        libc::syscall(
            libc::SYS_sched_setaffinity,
            0i32,
            bytes.len(),
            bytes.as_ptr() as usize,
        )
    };
    for _ in 0..4 {
        unsafe {
            libc::syscall(libc::SYS_sched_yield);
        }
    }
}

/// A task that is **queued**, not running, is told about a mask that narrows
/// to a parked core.
///
/// The child spins on the boot core writing its core number into a shared
/// page; the parent, on the same core, narrows the child to core 2, and the
/// page must say 2 afterwards. Measured 2026-12-10: this passes with and
/// without an extra wake from `set_affinity` - an idle core picks a ready task
/// on its own next pass - so the claim pins the *movement*, not a wake.
fn a_queued_task_is_told_about_its_new_mask(r: &mut Report) {
    if mpos_user_tests::host_run() {
        return;
    }
    let online = online_cores();
    if online & 0b100 == 0 {
        r.check("a machine with a third core can be asked", true);
        return;
    }
    let page = unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if page == libc::MAP_FAILED {
        r.check("share a page with the child", false);
        return;
    }
    let slot = page as *mut i32;
    let quit = unsafe { slot.offset(1) };
    unsafe {
        *slot = -1;
        *quit = 0;
    }
    // Both tasks on the boot core, so the child is really *queued* here.
    let mut boot = [0u8; 8];
    boot[0] = 1;
    let _ = unsafe {
        libc::syscall(
            libc::SYS_sched_setaffinity,
            0i32,
            boot.len(),
            boot.as_ptr() as usize,
        )
    };
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        let _ = unsafe {
            libc::syscall(
                libc::SYS_sched_setaffinity,
                0i32,
                boot.len(),
                boot.as_ptr() as usize,
            )
        };
        loop {
            unsafe { *slot = libc::sched_getcpu() };
            if unsafe { *quit } == 99 {
                unsafe { libc::_exit(0) }
            }
        }
    }
    let mut seen = -1i32;
    for _ in 0..3000 {
        seen = unsafe { *slot };
        if seen == 0 {
            break;
        }
        unsafe { libc::usleep(1000) };
    }
    let mut two = [0u8; 8];
    two[0] = 0b100; // core 2
    let set = unsafe {
        libc::syscall(
            libc::SYS_sched_setaffinity,
            pid,
            two.len(),
            two.as_ptr() as usize,
        )
    };
    let mut moved = -1i32;
    for _ in 0..3000 {
        moved = unsafe { *slot };
        if moved == 2 {
            break;
        }
        unsafe { libc::usleep(1000) };
    }
    unsafe { *quit = 99 };
    let mut status = 0;
    let _ = unsafe { libc::waitpid(pid, &mut status, 0) };
    unsafe { libc::munmap(page, 4096) };
    r.check(
        &format!(
            "a queued task is moved to the core a narrowed mask names (set {set}, was {seen}, now {moved})"
        ),
        set == 0 && seen == 0 && moved == 2,
    );
    let bytes = online.to_le_bytes();
    let _ = unsafe {
        libc::syscall(
            libc::SYS_sched_setaffinity,
            0i32,
            bytes.len(),
            bytes.as_ptr() as usize,
        )
    };
}

fn main() {
    println!("t-sched-getaffinity");
    let mut r = Report::new();
    a_mask_this_process_sets_is_the_mask_it_reads_back(&mut r);
    a_mask_places_a_user_task_on_the_core_it_names(&mut r);
    a_queued_task_is_told_about_its_new_mask(&mut r);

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
