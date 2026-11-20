//! t-poll-signal - a caught signal ends an **infinite** `poll`, and the process
//! survives it.
//!
//! Pinned here, per signal(7)/poll(2): a signal whose disposition is a handler
//! interrupts a `poll` that has no deadline - the call answers `-1`/`EINTR`, the
//! handler has run, and the process goes on afterwards. A signal that kills the
//! process instead is the failure this exists to name.
//!
//! Why it exists: a Wayland terminal run under the desktop compositor sat with
//! all four of its threads parked in `poll(fds, 2, -1)` (`docs/notes/` §7.9's
//! `wchan` reading, a real report) and `Ctrl+C` printed `Segmentation fault`
//! where Linux answers `EINTR`. The parked task is the shape that matters: the
//! syscall has published its stop, the register file it will resume from is the
//! one captured at syscall entry, and a handler's frame has to be built on that
//! without losing either.
//!
//! # Why the wait is `poll(NULL, 0, -1)`
//!
//! A wait with no descriptors is the same park with nothing to be confused
//! about: it cannot return for a readiness reason, so what ends it is the signal
//! and nothing else. The four-thread shape is the reported one - a handler is a
//! property of the **group**, so a signal sent to the process may arrive on any
//! thread, and each of them is parked in the same call.
//!
//! Run as `MPOS_ON_HOST=1 ./target/x86_64-unknown-linux-gnu/debug/t-poll-signal`
//! it is a reference against the host's own kernel.

use mpos_user_tests::Report;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

/// Set by the handler: the count of signals it has run for.
static RAN: AtomicI32 = AtomicI32::new(0);

/// The handler. `SA_SIGINFO`-shaped because that is the shape a real program's
/// signal handling uses - the third argument is a `ucontext` the kernel built,
/// and a kernel that builds it wrong is a crash inside this function rather than
/// a wrong return value.
extern "C" fn on_signal(_sig: i32, _info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {
    RAN.fetch_add(1, Ordering::SeqCst);
}

/// Install the handler for `SIGINT` and answer whether the kernel accepted it.
fn install() -> bool {
    unsafe {
        let mut action: libc::sigaction = core::mem::zeroed();
        // A handler is a function, and the field is an address; the cast is
        // the ABI's shape rather than a number pretending to be one.
        #[allow(function_casts_as_integer)]
        {
            action.sa_sigaction = on_signal as usize;
        }
        action.sa_flags = libc::SA_SIGINFO;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGINT, &action, core::ptr::null_mut()) == 0
    }
}

/// A thread that parks in `poll` with no deadline, and answers what ended it.
///
/// `sigprocmask` is the **thread's** mask (POSIX: `pthread_sigmask` and
/// `sigprocmask` in a thread both mean this thread), so a helper that blocks
/// `SIGINT` before sending it leaves exactly one thread unblocked - the parked
/// one - and the process-directed signal has nowhere else to land. That is the
/// shape the report has: every thread parked, the signal arriving on one of
/// them.
fn park_here() -> (isize, i32) {
    let mut fds: [libc::pollfd; 0] = [];
    let answer = unsafe { libc::poll(fds.as_mut_ptr(), 0, -1) };
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    (answer as isize, errno)
}

/// Block `SIGINT` for the calling thread only, answering whether the kernel
/// accepted it. Used by the sender so the signal cannot be delivered to it.
fn block_sigint() -> bool {
    unsafe {
        let mut set: libc::sigset_t = core::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, core::ptr::null_mut()) == 0
    }
}

fn main() {
    let mut report = Report::new();
    report.check("the signal handler is installed", install());

    let before = RAN.load(Ordering::SeqCst);
    // The sender blocks the signal for itself first, so the process-directed
    // `kill` can only be delivered to the parked thread below.
    let sender = std::thread::spawn(|| {
        let blocked = block_sigint();
        std::thread::sleep(Duration::from_millis(200));
        let me = unsafe { libc::getpid() };
        let sent = unsafe { libc::kill(me, libc::SIGINT) } == 0;
        (blocked, sent)
    });
    let (answer, errno) = park_here();
    let (blocked, sent) = sender.join().unwrap_or((false, false));

    report.check("the sender blocked the signal for itself", blocked);
    report.check("and the signal was sent to the process", sent);
    let after = RAN.load(Ordering::SeqCst);
    report.check(
        &format!("the handler ran for the signal ({before} -> {after})"),
        after > before,
    );
    report.check(
        &format!("and the parked wait answered EINTR (-1/4, got {answer}/{errno})"),
        answer == -1 && errno == libc::EINTR,
    );
    // The process is still here and still works: a handler that runs but leaves
    // the task unable to make another syscall would pass the claims above.
    let mut fds: [libc::pollfd; 0] = [];
    report.check(
        "and the process still makes syscalls afterwards",
        unsafe { libc::poll(fds.as_mut_ptr(), 0, 0) } == 0,
    );

    report.finish();
}
