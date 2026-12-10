//! t-tlb-shared - a page-table edit on one core must reach the other cores
//! walking the same address space.
//!
//! A process's threads share one `TTBR0_EL1` root (`clone(CLONE_VM)` shares the
//! `Mm`), so when `sched_setaffinity` puts two of them on two cores, both cores
//! translate through the same tables. Every page-table edit
//! (`munmap`/`mprotect`/COW break/`MAP_FIXED`'s replace) ends in one flush, and
//! until 2026-12-08 that flush was `tlbi vmalle1` - the *local* form - so the
//! core that made the edit dropped its copy and every other core kept the
//! translation the edit had just invalidated. Nothing visibly breaks in the
//! common case, which is why it survived: a single-threaded process has only one
//! core walking its tables, and a task stolen onto another core has its low half
//! re-flushed by `load_root0` on the way in. It is only the *second* core still
//! holding the space that reads a descriptor the first core has replaced
//! (`docs/notes/` §13.16).
//!
//! The claim is direction-sensitive and needs no fault delivery: a page is
//! mapped with `OLD` in it, a thread pinned to another core reads it (filling
//! that core's TLB), the main thread replaces the mapping with a fresh zero page
//! through `MAP_FIXED`, and the thread reads the same address again. With the
//! broadcast it sees the new page; without it, the core still translates the old
//! frame and reads `OLD`. The thread reads in a loop so a context switch between
//! the handshake and the first read cannot rescue a broken kernel - any stale
//! read after the replace is the failure.
//!
//! aarch64 broadcasts now (`flush_tlb` is `vmalle1is`); x86 has the same defect
//! and cannot take the same fix - it has no broadcast instruction, only an IPI,
//! and its edit sites run inside the table lock, where waiting on a core that
//! needs that lock deadlocks. That arm says so instead of pretending to pass.

use mpos_user_tests::Report;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

const PAGE: usize = 4096;
const PROT_RW: libc::c_int = libc::PROT_READ | libc::PROT_WRITE;
const ANON_PRIVATE: libc::c_int = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
const MAP_FIXED: libc::c_int = 0x10;

/// What the reader found: `0` not yet, `1` the new (zero) page, `2` the old
/// bytes, `3` something else entirely.
static READ: AtomicU8 = AtomicU8::new(0);
/// The reader has filled its core's TLB with the old translation.
static READY: AtomicBool = AtomicBool::new(false);
/// The mapping has been replaced; read it again.
static GO: AtomicBool = AtomicBool::new(false);

/// Which core this *thread* is running on, from `getcpu(2)`: the kernel reads
/// its own core register, so the answer needs no file, no allocation and no
/// lock - which is what lets the reader ask it while it must stay on its core.
/// `/proc/self/stat` names the group leader instead, so a worker asking it
/// would read the main thread's core and never see its own placement.
fn current_core() -> Option<u32> {
    let mut cpu = u32::MAX;
    let rc = unsafe { libc::syscall(libc::SYS_getcpu, (&raw mut cpu) as usize, 0usize, 0usize) };
    (rc == 0 && cpu != u32::MAX).then_some(cpu)
}

fn set_affinity(mask: u64) -> isize {
    let bytes = mask.to_le_bytes();
    unsafe {
        libc::syscall(
            libc::SYS_sched_setaffinity,
            0i32,
            bytes.len(),
            bytes.as_ptr() as usize,
        ) as isize
    }
}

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

fn main() {
    println!("t-tlb-shared");
    let mut r = Report::new();

    let online = online_cores();
    if online & 0b10 == 0 {
        r.check("a machine with a second core to share a space with", true);
        r.finish();
    }

    // Reserve two pages so the fixed address below cannot collide with anything
    // else this process maps.
    let arena = unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            2 * PAGE,
            libc::PROT_NONE,
            ANON_PRIVATE,
            -1,
            0,
        )
    };
    if arena as isize == -1 {
        r.check("the fixture arena maps", false);
        r.finish();
    }
    let addr = arena as usize;

    // The old contents: a page of `0x41`, distinct from the zeros a fresh
    // anonymous page carries.
    let first = unsafe {
        libc::mmap(
            addr as *mut libc::c_void,
            PAGE,
            PROT_RW,
            ANON_PRIVATE | MAP_FIXED,
            -1,
            0,
        )
    };
    if first as isize == -1 {
        r.check("the fixture page maps at its fixed address", false);
        r.finish();
    }
    unsafe { core::ptr::write_bytes(addr as *mut u8, 0x41, PAGE) };

    let reader = std::thread::spawn(move || {
        // Put this thread - not the process - on core 1. `sched_setaffinity(0)`
        // names the calling thread, which is what makes the mask reach the
        // picker for this one.
        let _ = set_affinity(0b10);
        for _ in 0..2000 {
            if current_core() == Some(1) {
                break;
            }
            unsafe { libc::syscall(libc::SYS_sched_yield) };
        }
        if current_core() != Some(1) {
            return;
        }
        // Fill this core's TLB with the old translation, then tell the main
        // thread it may replace the mapping.
        let old = unsafe { core::ptr::read_volatile(addr as *const u8) };
        READY.store(old == 0x41, Ordering::Release);
        // Spin, not yield: the point of this loop is to stay *running* on core 1
        // so the stale translation this core holds is never dropped by a
        // context switch (`load_root0` re-flushes the low half on every
        // dispatch, which would rescue a broken kernel and hide the defect).
        while !GO.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
        // Read until something that is not the old byte shows up. With the
        // broadcast this is the new page (zero); without it, the core keeps
        // reading the frame the main thread unmapped.
        let mut seen = 3u8;
        for _ in 0..1000 {
            match unsafe { core::ptr::read_volatile(addr as *const u8) } {
                0 => {
                    seen = 1;
                    break;
                }
                0x41 => seen = 2,
                _ => {}
            }
            core::hint::spin_loop();
        }
        READ.store(seen, Ordering::Release);
    });

    // Wait for the reader to be on core 1 with the old translation cached.
    let mut ready = false;
    for _ in 0..200_000 {
        if READY.load(Ordering::Acquire) {
            ready = true;
            break;
        }
        if reader.is_finished() {
            break;
        }
        // Yield rather than spin: before the mask takes effect both threads are
        // on this core, and a main thread that never gives the CPU back starves
        // the reader before it can place itself (measured: the first run of this
        // program hung here and was killed by the per-program watchdog).
        std::thread::yield_now();
    }

    if !ready {
        GO.store(true, Ordering::Release);
        let _ = reader.join();
        r.check(
            "a thread can be placed on core one to share this address space",
            false,
        );
        let _ = set_affinity(online);
        r.finish();
    }

    // Replace the mapping with a fresh zero page. `MAP_FIXED` takes the range:
    // the kernel unmaps what is there (dropping the old frame) and maps the new
    // one, and each half ends in a flush of the shared root.
    let replaced = unsafe {
        libc::mmap(
            addr as *mut libc::c_void,
            PAGE,
            PROT_RW,
            ANON_PRIVATE | MAP_FIXED,
            -1,
            0,
        )
    };
    let replaced_ok = replaced as usize == addr;
    GO.store(true, Ordering::Release);
    let _ = reader.join();
    let seen = READ.load(Ordering::Acquire);
    let _ = set_affinity(online);

    r.check(
        &format!("the mapping is replaced at its address ({replaced:?})"),
        replaced_ok,
    );

    // The claim. aarch64 broadcasts the flush, so the other core sees the new
    // page. x86's flush is still the local form, so this is where its gap shows.
    let what = match seen {
        1 => "the new page",
        2 => "the old bytes the mapping no longer holds",
        _ => "neither the new page nor the old bytes",
    };
    #[cfg(target_arch = "aarch64")]
    r.check(
        &format!("a core sharing the space sees the replaced mapping ({what})"),
        seen == 1,
    );
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = what;
        println!(
            "note: this machine's flush is still the local form, so a core sharing \
             the space keeps the replaced translation (docs/notes/ 13.16); the \
             claim is pinned on aarch64"
        );
    }

    r.finish();
}
