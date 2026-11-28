//! t-ptrace-poketext - a byte a tracer writes into its tracee's code runs.
//!
//! `PTRACE_POKETEXT` is how every debugger plants a breakpoint: write the
//! trap instruction over the first byte(s) of the function under watch, let the
//! tracee run, and take the stop the trap raises. Nothing else in this suite
//! exercises the write door at all - `grep -rn POKETEXT user/ src/` found this
//! kernel's dispatcher and no pin - so it could answer "written" while the
//! tracee went on executing the old instruction, and nothing would say so.
//!
//! That is not a hypothetical shape here. Item 333's in-guest tracer armed a
//! breakpoint at the prologue its own crash dump proves executes
//! (`vaddr 0x1e5048`, see `docs/notes/08-security-hardening.md` §8.0.13) and
//! waited through the crash without one hit, while `PTRACE_PEEKTEXT` read the
//! patched byte back as `0xcc` the whole time: the patch was visible to the
//! tracer and not to the instruction stream. A text page is file-backed and
//! private, so the two can be different physical frames - which is why the
//! claim below patches a **plain Rust function in the executable's own text**,
//! not a scratch page.
//!
//! Measured on Linux 7.3.4 before any claim here (host, musl, both machines):
//!
//! | step | Linux 7.3.4 |
//! |---|---|
//! | `POKETEXT` a trap at a live function's first byte | `PEEKTEXT` reads it back |
//! | resume the tracee, let it call that function | a stop at `SIGTRAP`, its `ip` **at the patched address** |
//! | restore the original word, resume again | the child reaches its own `_exit(0)` |
//!
//! The child calls the patched function itself so the stop is *its* execution,
//! not a signal the test sent: a `kill`-shaped fixture would pass on a kernel
//! that never ran the patched byte.

use core::sync::atomic::{AtomicUsize, Ordering};
use mpos_user_tests::Report;

/// The request numbers are Linux's fixed ABI, not a per-machine spelling:
/// `1` is `PEEKTEXT` and **`4` is `POKETEXT`** (`2` is `PEEKDATA`, `3`
/// `PEEKUSER` - a first draft of this file wrote `2` and measured a *peek*:
/// the write silently returned the original word and the fixture read
/// "the trap never ran").
const PTRACE_PEEKTEXT: u32 = 1;
const PTRACE_POKETEXT: u32 = 4;
const PTRACE_CONT: u32 = 7;
const PTRACE_GETREGS: u32 = 12;
const PTRACE_SETREGS: u32 = 13;

/// Calls the patched function this many times after it is armed; one call is
/// enough for the trap, and the rest prove the restored byte still runs.
const CALLS: u64 = 8;

/// A function whose first instruction the tracer overwrites.
///
/// `#[inline(never)]` is the whole fixture: an inlined body has no entry of its
/// own to patch. `black_box` keeps the call from being folded into the loop that
/// counts it.
#[inline(never)]
fn hot(x: u64) -> u64 {
    let mut value = core::hint::black_box(x);
    for _ in 0..4 {
        value = value
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
    }
    core::hint::black_box(value)
}

/// The address of `hot`'s first instruction, read by the parent before the fork
/// so both processes name the same one.
static HOT: AtomicUsize = AtomicUsize::new(0);

fn ptrace(request: u32, pid: libc::pid_t, addr: usize, data: usize) -> isize {
    // SAFETY: the variadic shape libc's wrapper takes; `request` decides what the
    // other three words mean. `as _` is portable: musl declares `c_int`, glibc
    // `c_uint`.
    unsafe { libc::ptrace(request as _, pid, addr, data) as isize }
}

/// One machine word of the tracee's memory at `addr`, as `PTRACE_PEEKTEXT`
/// words are.
fn peek_word(pid: libc::pid_t, addr: usize) -> usize {
    ptrace(PTRACE_PEEKTEXT, pid, addr, 0) as usize
}

/// The patched form of `original`: the trap instruction written over the
/// function's first instruction, leaving every other byte alone.
///
/// x86_64's `int3` is one byte (`0xcc`); AArch64 has no one-byte trap, so its
/// `brk #0` (`0xd4200000`) replaces a whole four-byte instruction.
fn trap_over(original: usize) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        (original & !0xff) | 0xcc
    }
    #[cfg(target_arch = "aarch64")]
    {
        (original & !0xffff_ffff) | 0xd420_0000
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        original
    }
}

/// The tracee's `ip`, whatever the machine calls it.
fn stopped_ip(child: libc::pid_t) -> Option<u64> {
    const PTRACE_GETREGS: u32 = 12;
    // SAFETY: the struct is plain old data, and `PTRACE_GETREGS` fills exactly it
    // for the stopped child this test owns.
    unsafe {
        let mut regs: libc::user_regs_struct = core::mem::zeroed();
        if ptrace(PTRACE_GETREGS, child, 0, &mut regs as *mut _ as usize) != 0 {
            return None;
        }
        #[cfg(target_arch = "x86_64")]
        {
            Some(regs.rip)
        }
        #[cfg(target_arch = "aarch64")]
        {
            Some(regs.pc)
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            let _ = regs;
            None
        }
    }
}

/// How far the machine's trap instruction leaves `ip` past the patched byte.
///
/// x86_64's `int3` is one byte and the kernel reports `rip` **after** it, so a
/// tracer that wants the overwritten instruction to run again rewinds by one;
/// AArch64's `brk` reports `ELR` **at** the instruction, so nothing is rewound.
/// (This is the same asymmetry a debugger's breakpoint rewind has to encode:
/// Linux does not rewind for the tracer, the tracer does it itself.)
fn trap_overrun() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        1
    }
    #[cfg(target_arch = "aarch64")]
    {
        0
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        0
    }
}

/// Move the stopped tracee's `ip` back by `by` instructions, so the instruction
/// the trap replaced runs again once its byte is restored.
fn rewind_ip(child: libc::pid_t, by: u64) {
    // SAFETY: the struct is plain old data; `PTRACE_SETREGS` writes exactly it
    // for the stopped child this test owns.
    unsafe {
        let mut regs: libc::user_regs_struct = core::mem::zeroed();
        if ptrace(PTRACE_GETREGS, child, 0, &mut regs as *mut _ as usize) != 0 {
            return;
        }
        #[cfg(target_arch = "x86_64")]
        {
            regs.rip -= by;
        }
        #[cfg(target_arch = "aarch64")]
        {
            regs.pc -= by;
        }
        ptrace(PTRACE_SETREGS, child, 0, &mut regs as *mut _ as usize);
    }
}

fn main() {
    println!("t-ptrace-poketext");
    let mut r = Report::new();

    // A function's address as a number: the door this test writes through takes
    // an address, and the cast is the only way to name one.
    #[allow(function_casts_as_integer)]
    let entry = hot as usize;
    HOT.store(entry, Ordering::SeqCst);
    let addr = HOT.load(Ordering::SeqCst);

    // SAFETY: `fork`; the child traces itself, calls the patched function, and
    // exits. The parent only ever issues `ptrace` for a child it is waiting on.
    let child = unsafe { libc::fork() };
    if child == 0 {
        // SAFETY: a child that hands itself to its parent, then runs the code the
        // parent may have patched - the patched byte is the fixture.
        unsafe {
            libc::ptrace(libc::PTRACE_TRACEME, 0, 0, 0);
            libc::raise(libc::SIGSTOP);
            let mut total = 0u64;
            for i in 0..CALLS {
                total = total.wrapping_add(hot(i));
            }
            core::hint::black_box(total);
            libc::_exit(0);
        }
    }
    r.check(
        &format!("a child is forked with a live function at {addr:#x}"),
        child > 0 && addr != 0,
    );
    if child <= 0 {
        r.finish();
    }

    let mut status = 0;
    // SAFETY: the child's own SIGSTOP, which TRACEME reports to us.
    let first = unsafe { libc::waitpid(child, &mut status, 0) };
    if !(first == child && libc::WIFSTOPPED(status)) {
        r.check(&format!("and stops for the tracer ({first})"), false);
        r.finish();
    }

    let original = peek_word(child, addr);
    ptrace(PTRACE_POKETEXT, child, addr, trap_over(original));
    r.check(
        &format!(
            "a written trap is visible in the tracee's memory ({:#x} -> {:#x})",
            original,
            peek_word(child, addr)
        ),
        peek_word(child, addr) == trap_over(original),
    );

    ptrace(PTRACE_CONT, child, 0, 0);
    // SAFETY: the same child.
    let trap = unsafe { libc::waitpid(child, &mut status, 0) };
    let trapped =
        trap == child && libc::WIFSTOPPED(status) && libc::WSTOPSIG(status) == libc::SIGTRAP;
    let ip = stopped_ip(child);
    r.check(
        &format!(
            "and running it traps at that instruction ({trap}, ip {} vs patched {addr:#x})",
            ip.unwrap_or(0)
        ),
        trapped && ip == Some(addr as u64 + trap_overrun()),
    );

    // Put the instruction back before the tracee runs it: the breakpoint is a
    // window on the first call, not a reason for the child to die.
    ptrace(PTRACE_POKETEXT, child, addr, original);
    rewind_ip(child, trap_overrun());
    ptrace(PTRACE_CONT, child, 0, 0);
    // SAFETY: the same child.
    let ended = unsafe { libc::waitpid(child, &mut status, 0) };
    r.check(
        &format!("and the restored instruction runs, so the child reaches its own exit ({ended})"),
        ended == child && libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
    );

    r.finish();
}
