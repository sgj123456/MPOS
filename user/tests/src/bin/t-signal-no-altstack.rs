//! A `SIGSEGV` handler without an alternate stack cannot rescue a stack overflow
//! — on this kernel and on Linux alike.
//!
//! This is the negative half of `t-stack-overflow`, and it exists because an
//! investigation into a reproducible desktop crash spent a long time looking for
//! a kernel defect in a place where the two kernels agree. The measured chain
//! (`docs/notes/` §8.0.9, §8.0.12): a thread walks its stack legally to
//! `RLIMIT_STACK`, the fault below the limit is refused the way Linux refuses it,
//! the kernel raises `SIGSEGV` and delivers it to the program's own handler — and
//! that handler then has nowhere to run, because the program never installed
//! `sigaltstack(2)`. Installing the handler is therefore not enough; it also has
//! to say `SA_ONSTACK` and provide the stack.
//!
//! What the claim pins is the *shape*, not a number of pages: a handler that
//! wants to run on this thread's own stack cannot run on it once the stack is
//! gone, so the thread dies by `SIGSEGV` rather than exiting from the handler.
//! `t-stack-overflow` pins the other half (with `sigaltstack` and `SA_ONSTACK`,
//! the handler runs and the process leaves through its own `_exit`).
//!
//! Both libc shapes are here for the same reason every `t-` program is: the
//! answer is the same on both machines, so the claim is about the kernel's
//! arithmetic rather than about one build.

use mpos_user_tests::Report;

/// Depth of the recursion used to exhaust the stack, in frames.
const FRAMES: usize = 4096;

/// A frame of this size walks a default 8 MiB stack in a few thousand calls.
const FRAME_BYTES: usize = 4096;

extern "C" fn on_segv(_sig: libc::c_int, _info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {
    // If this ever runs, the handler found a stack: leave through a code the
    // parent can tell from "killed by the fault".
    unsafe { libc::_exit(42) };
}

#[inline(never)]
fn eat(depth: usize) -> usize {
    let buf = [depth as u8; FRAME_BYTES];
    std::hint::black_box(&buf);
    if depth == 0 {
        return buf[0] as usize;
    }
    eat(depth - 1) + buf[FRAME_BYTES - 1] as usize
}

fn main() {
    let mut report = Report::new();

    // Flush before the fork: a buffered line would be printed twice, once by
    // each side's copy of the buffer.
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let pid = unsafe { libc::fork() };
    report.check("a child is forked", pid >= 0);

    if pid == 0 {
        // Deliberately NO `sigaltstack`: this is the shape under test.
        #[allow(function_casts_as_integer)]
        // the syscall takes the handler as a plain word, as libc's own wrapper does
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_flags = libc::SA_SIGINFO;
            action.sa_sigaction = on_segv as usize;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(libc::SIGSEGV, &action, std::ptr::null_mut());
        }
        let touched = eat(FRAMES);
        // A stack deep enough to survive this many frames means the claim below
        // has no subject on this machine; exit with a code the parent reports.
        unsafe { libc::_exit(40 + (touched & 1) as i32) };
    }

    let mut status: libc::c_int = 0;
    let collected = unsafe { libc::waitpid(pid, &mut status, 0) };
    report.check("and it is collected", collected == pid);
    if collected != pid {
        report.finish();
    }

    let signaled = libc::WIFSIGNALED(status);
    let signal = if signaled { libc::WTERMSIG(status) } else { 0 };
    let exited = libc::WIFEXITED(status);

    // The claim: the thread died of the fault it could not hand to its own
    // handler. An exit through the handler (42) would mean the handler got a
    // stack it never asked the kernel for.
    report.check(
        &format!("a stack overflow's handler has no stack to run on (status {status:#x})"),
        signaled && signal == libc::SIGSEGV,
    );
    report.check(
        "and the handler did not run on the exhausted stack",
        !(exited && libc::WEXITSTATUS(status) == 42),
    );
    report.finish();
}
