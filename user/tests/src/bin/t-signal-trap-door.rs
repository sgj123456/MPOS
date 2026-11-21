//! A signal delivered while the program is **computing** is entered on the
//! thread it interrupted, at the instruction it interrupted.
//!
//! The other signal test (`t-sigreturn`) raises its own signal, so the kernel
//! hands the handler over at a *syscall's* return. A program that never calls -
//! the shape a desktop program has while it renders - is reached through the
//! other door, and that door builds the handler's frame from a **trap** frame
//! rather than from the gate's. The two objects have different layouts, and a
//! kernel that reads the interrupted `rip`/`sp` out of the trap block at the
//! gate's offsets arms the handler with a number that is not a stack: the
//! handler still runs (the frame is written either way), so only a claim about
//! what the interrupted context *was* can see it.
//!
//! Measured on the host: `uc_mcontext.gregs[REG_RIP]` lies inside the spinning
//! function and `REG_RSP` lies on this thread's stack. Both are read from the
//! handler, which is the only place the kernel's idea of the interrupted
//! context is visible.
//!
//! # Why the signal is sent from a second thread
//!
//! `raise(3)` sends to the calling thread and returns through the syscall, which
//! is the door this test is *not* about. A separate thread calling `tgkill` (the
//! thread-directed, non-syscall-returning path) leaves the subject spinning in
//! ring 3, so the delivery can only happen at a trap.

use mpos_user_tests::Report;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Where the register file begins inside `ucontext_t`: `uc_flags` (8),
/// `uc_link` (8) and `uc_stack` (24) come first, on both C libraries.
const RAW_MCONTEXT_WORDS: usize = 40;

static REC_RIP: AtomicUsize = AtomicUsize::new(0);
/// The register file as the kernel wrote it, captured from the handler so the
/// claim can say *where* the values are when they are not where the ABI puts
/// them.
static WORDS: [AtomicUsize; 18] = [const { AtomicUsize::new(0) }; 18];
static STEP_HINT: AtomicUsize = AtomicUsize::new(0);

/// The address of [`step`], recorded from `main` before any signal arrives -
/// a handler may only touch `AsyncSignSl`-safe state, and `step` is a literal
/// function whose address the program already knows.
fn step_hint() -> usize {
    STEP_HINT.load(Ordering::SeqCst)
}
static REC_RSP: AtomicUsize = AtomicUsize::new(0);
static LEFT: AtomicBool = AtomicBool::new(false);

/// A local whose address is the stack this thread is running on.
fn sp_here() -> usize {
    let here = 0u8;
    std::hint::black_box(&here) as *const u8 as usize
}

extern "C" fn on_signal(sig: i32, _info: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
    // The third argument is the kernel's `ucontext_t`. Read it through the
    // **kernel's** layout rather than the C library's struct: glibc names the
    // register file `uc_mcontext.gregs[N]` and musl names the same bytes
    // `uc_mcontext.rsp`/`.rip`, so one source that uses either spelling is
    // reading one library's struct definition and the other's memory - and a
    // field the two disagree about answers zero, which reads exactly like a
    // kernel that filled nothing. The byte order below is the ABI's own: the
    // register file starts 40 bytes into `ucontext_t` and is eighteen words,
    // `rsp` at word 15 and `rip` at 16.
    let (rip, rsp) = unsafe {
        let words = (ctx as *const u64).add(RAW_MCONTEXT_WORDS / 8);
        (*words.add(16) as usize, *words.add(15) as usize)
    };
    for (slot, word) in WORDS.iter().enumerate() {
        word.store(
            unsafe { *((ctx as *const u64).add(RAW_MCONTEXT_WORDS / 8 + slot)) } as usize,
            Ordering::SeqCst,
        );
    }
    // Keep the one that interrupted the arithmetic below, which is where the
    // subject spends almost every instruction; the first deliveries may land
    // in the libc call `spin` makes on the way in.
    let (lo, hi) = {
        let f = step_hint();
        (f, f + 0x400)
    };
    if rip >= lo && rip < hi {
        REC_RIP.store(rip, Ordering::SeqCst);
        REC_RSP.store(rsp, Ordering::SeqCst);
    }
    if sig != libc::SIGUSR1 {
        // Not this test's signal: nothing to record, but do not lose the
        // process to a delivery nobody asked for.
        return;
    }
    LEFT.store(true, Ordering::SeqCst);
}

fn install() -> bool {
    unsafe {
        let mut action: libc::sigaction = core::mem::zeroed();
        // A handler is a function and the field is an address; the cast is the
        // ABI's shape rather than a number pretending to be one.
        #[allow(function_casts_as_integer)]
        {
            action.sa_sigaction = on_signal as usize;
        }
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGUSR1, &action, core::ptr::null_mut()) == 0
    }
}

/// The work the subject is inside when the signal lands. `#[inline(never)]` so
/// its address is a real code range the recorded `rip` can be judged against,
/// and doing almost all of the loop's arithmetic itself so the interrupted
/// instruction is inside it rather than in a callee.
#[inline(never)]
fn step(seed: u64) -> u64 {
    let mut x = seed | 1;
    let mut i = 0u64;
    while i < 4096 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        i += 1;
    }
    std::hint::black_box(x)
}

/// The loop the subject is inside when the signal lands.
///
/// It reads **no clock**, and that is the whole point. `Instant::now()` is one
/// `clock_gettime` on a machine with no vDSO - this kernel serves no
/// `AT_SYSINFO_EHDR`, so every call is a syscall - and a signal pending while a
/// thread keeps calling is delivered at the *next syscall return*, which is the
/// other door. The subject here does only arithmetic for a bounded count, so the
/// only way a signal reaches it is the trap the machine takes on its own.
#[inline(never)]
fn spin(ticks: &AtomicUsize) -> (usize, usize) {
    let low = sp_here();
    let mut spins = 0usize;
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    while spins < 200_000 {
        x = x.wrapping_add(step(x));
        spins += 1;
        std::hint::black_box(&x);
        ticks.fetch_add(1, Ordering::Relaxed);
    }
    (low, spins)
}

fn main() {
    let mut report = Report::new();
    STEP_HINT.store(step as *const () as usize, Ordering::SeqCst);
    report.check("the signal handler is installed", install());

    let ticks = AtomicUsize::new(0);
    let me = unsafe { libc::syscall(libc::SYS_gettid) } as i32;
    let sender = std::thread::spawn(move || {
        // Give the subject a moment to be inside `spin` rather than in libc.
        std::thread::sleep(std::time::Duration::from_millis(100));
        // More than one, so a delivery that lands in a libc call `step` makes
        // before reaching it does not make the claim unprovable: the handler
        // records the last one that arrived while `step` was running.
        let mut sent = false;
        for _ in 0..6 {
            if unsafe { libc::syscall(libc::SYS_tgkill, libc::getpid(), me, libc::SIGUSR1) } == 0 {
                sent = true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        sent
    });

    let low_sp = sp_here();
    let (loop_low, spins) = spin(&ticks);
    let sent = sender.join().unwrap_or(false);

    let words: Vec<String> = WORDS
        .iter()
        .enumerate()
        .map(|(slot, word)| format!("{slot}={:#x}", word.load(Ordering::SeqCst)))
        .collect();
    println!("note:  ucontext register file: {}", words.join(" "));
    report.check("the signal was sent to this thread", sent);
    report.check(
        &format!("and the handler ran ({spins} spins in the loop)"),
        LEFT.load(Ordering::SeqCst) && spins > 0,
    );
    let rip = REC_RIP.load(Ordering::SeqCst);
    let rsp = REC_RSP.load(Ordering::SeqCst);
    // The interrupted instruction is inside `spin`, which is the only code this
    // thread was running: the function's address plus a generous body size is a
    // range no other code lives in.
    let entry = STEP_HINT.load(Ordering::SeqCst);
    report.check(
        &format!(
            "and the interrupted rip is inside the loop it was running ({rip:#x} in {entry:#x}..{:#x})",
            entry + 0x200
        ),
        rip >= entry && rip < entry + 0x200,
    );
    // And the interrupted stack pointer is on this thread's stack: above the
    // deepest local the loop has, below the top the thread was given.
    let floor = loop_low.min(low_sp);
    report.check(
        &format!("and the interrupted sp is on this thread's stack ({rsp:#x}, loop at {floor:#x})"),
        rsp + (8 << 20) > floor && rsp < floor + (8 << 20) && rsp >= floor.saturating_sub(64 << 10),
    );
    report.check(
        "and the thread continued after the handler",
        LEFT.load(Ordering::SeqCst) && spins > 0,
    );
    report.finish();
}
