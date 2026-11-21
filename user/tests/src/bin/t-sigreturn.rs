//! t-sigreturn - a handler returns to the **next** instruction, once, with the
//! stack it started on.
//!
//! Why it exists: `alacritty` under the guest desktop dies 100% of the time on
//! Ctrl+C by walking its whole 8 MiB `RLIMIT_STACK` down in one small cluster of
//! its own instructions (`docs/notes/` 8.0.12). The kernel's stack accounting is
//! right - one legal page per fault, no jump, no `mremap`, and fewer than 64
//! signal deliveries - so the shape to rule in or out is the one place a kernel
//! decides *where a program continues*: the frame `sigreturn` restores.
//!
//! A kernel that restores the interrupted instruction rather than the one after
//! it, or that leaves the handler's mask installed, makes a program re-run the
//! call it just made. A program whose call is a recursive walk then re-enters
//! until the stack is gone - which is exactly the crash above, with only one or
//! two deliveries to show for it.
//!
//! Run as `MPOS_ON_HOST=1 ./target/x86_64-unknown-linux-gnu/debug/t-sigreturn`
//! it is a reference against the host's own kernel.

use mpos_user_tests::Report;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

/// How many times the handler has run.
static RAN: AtomicI32 = AtomicI32::new(0);
/// The stack pointer the handler saw, and the one `main` was using.
static HANDLER_SP: AtomicUsize = AtomicUsize::new(0);
static MAIN_SP: AtomicUsize = AtomicUsize::new(0);

/// What the handler saw: Linux blocks the delivered signal *for the handler's
/// duration* unless `SA_NODEFER` says otherwise, and that rule is what stops a
/// handler which raises its own signal from re-entering itself - the shape that
/// walks a stack to its limit one frame per delivery.
static MASKED_IN_HANDLER: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(-1);

/// A local whose address is the stack the handler is running on.
fn sp_here() -> usize {
    let here = 0u8;
    std::hint::black_box(&here) as *const u8 as usize
}

extern "C" fn on_signal(_sig: i32, _info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {
    let count = RAN.fetch_add(1, Ordering::SeqCst) + 1;
    HANDLER_SP.store(sp_here(), Ordering::SeqCst);
    MASKED_IN_HANDLER.store(
        match blocked_sigint_in_handler() {
            Some(true) => 1,
            Some(false) => 0,
            None => -1,
        },
        Ordering::SeqCst,
    );
    // A re-entering delivery would keep counting; stop before it costs the run
    // its whole timeout, so the failure reads as a number rather than a hang.
    if count > 100 {
        unsafe { libc::_exit(99) };
    }
}

/// Whether SIGINT is blocked in the handler, asked from inside the handler.
fn blocked_sigint_in_handler() -> Option<bool> {
    blocked(libc::SIGINT)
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
        action.sa_flags = libc::SA_SIGINFO;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGINT, &action, core::ptr::null_mut()) == 0
    }
}

/// Is `sig` currently blocked for this thread?
fn blocked(sig: i32) -> Option<bool> {
    unsafe {
        let mut current: libc::sigset_t = core::mem::zeroed();
        if libc::pthread_sigmask(libc::SIG_SETMASK, core::ptr::null(), &mut current) != 0 {
            return None;
        }
        Some(libc::sigismember(&current, sig) == 1)
    }
}

fn main() {
    let mut report = Report::new();
    report.check("the signal handler is installed", install());
    report.check(
        "and SIGINT is not blocked before the signal",
        blocked(libc::SIGINT) == Some(false),
    );

    MAIN_SP.store(sp_here(), Ordering::SeqCst);
    let before = RAN.load(Ordering::SeqCst);
    // One signal, sent to this very thread, so exactly one delivery is owed.
    let sent = unsafe { libc::raise(libc::SIGINT) } == 0;
    // Everything below runs only if the handler returned **past** the call.
    let after = RAN.load(Ordering::SeqCst);
    let continued = sp_here();

    report.check("the signal was raised", sent);
    report.check(
        &format!("the handler ran exactly once ({before} -> {after})"),
        after == before + 1,
    );
    report.check(
        "and this thread continued past the call that was interrupted",
        continued != 0 && MAIN_SP.load(Ordering::SeqCst) != 0,
    );
    // The other half of the mask rule, and the one that stops re-entry: while
    // the handler runs, the signal that delivered it is blocked.
    let during = MASKED_IN_HANDLER.load(Ordering::SeqCst);
    report.check(
        &format!("and SIGINT was blocked while the handler ran ({during})"),
        during == 1,
    );
    report.check(
        "and SIGINT is not left blocked after the handler",
        blocked(libc::SIGINT) == Some(false),
    );
    let handler_sp = HANDLER_SP.load(Ordering::SeqCst);
    let main_sp = MAIN_SP.load(Ordering::SeqCst);
    let depth = main_sp.saturating_sub(handler_sp);
    report.check(
        &format!("the handler ran on this thread's own stack (depth {depth} bytes)"),
        handler_sp != 0 && main_sp != 0 && depth < 64 * 1024,
    );
    report.finish();
}
