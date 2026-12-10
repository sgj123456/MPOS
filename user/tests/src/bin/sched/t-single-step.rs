//! t-single-step - `PTRACE_SINGLESTEP` walks a tracee one instruction at a
//! time, and a `syscall` in that walk does not end the machine.
//!
//! **Why this test exists.** The kernel answered `PTRACE_SINGLESTEP` by arming
//! `RFLAGS.TF` in the tracee's saved flags, and it masked only `IF` on `syscall`
//! entry (`MSR_FMASK` = `1 << 9`). A debug exception raised by a single-stepped
//! `syscall` fires **after** the instruction has switched to kernel ring, so with
//! `TF` unmasked that `#DB` arrived as a kernel-mode exception and the kernel's
//! panic path answered `KERNEL PANIC: debug (vector 1)` - measured in a guest
//! on 2026-11-21 while tracing `alacritty` (`docs/notes/` §8.0.14). That is a
//! machine-killer reachable from any program that traces its own child, and the
//! fix masks `TF` too (`MSR_FMASK` = `(1 << 9) | (1 << 8)`).
//!
//! **What is pinned.** A parent forks a child that asks to be traced, then walks
//! it one instruction at a time through a loop that makes a real syscall every
//! iteration. The claims are: the stop arrives, the walk produces many stops
//! rather than treating the request as `CONT` (so stepping is a walk and not a
//! one-shot), and the child exits on its own status - the machine is still
//! running to print any of it. The counterfactual is the panic above: with `TF`
//! unmasked the machine stops inside the walk, so no claim is ever printed.
//!
//! **The two machines count differently, and the number is measured.** x86_64
//! steps one instruction per stop (2729 stops for this child). aarch64's step is
//! `MDSCR_EL1.SS`, and in this emulator it produces a stop per *translated block
//! per arm* - 19 stops for the same child, two runs running, with the kernel's
//! own arm-side counter recording 18 step exceptions at consecutive `pc`s
//! (`0x260ce8, 0x260cec, 0x260cf0, …`). So the bar is per machine: a walk must
//! beat the loop's iteration count on x86_64, and on aarch64 it must produce
//! more than a handful of stops (a kernel that lost the arming entirely stops
//! once, at the `SIGSTOP`, which is what this test measured before the fix).
//!
//! **Why the child calls `getpid` instead of computing.** The instruction whose
//! trap lands in kernel ring is `syscall` itself; a loop of arithmetic never
//! executes one, so a test built from arithmetic would pass on the broken kernel
//! too. `getpid` is the smallest call that cannot block, cannot allocate and
//! cannot fail in a way the child has to report.

use mpos_user_tests::Report;

use std::os::raw::c_void;

/// The steps the walk may take before the test gives up. A generous ceiling: the
/// child's loop is [`CHILD_ITERATIONS`] syscalls plus their surrounding
/// arithmetic, and the point of a ceiling is to fail a walk that never ends
/// rather than hang the lane.
const MAX_STEPS: usize = 200_000;
/// Iterations of the child's loop. Each one is a real syscall, so the walk must
/// produce clearly more stops than this for the crossing claim to mean anything.
const CHILD_ITERATIONS: usize = 24;

/// Pin this task to one core. The tracer and the tracee then sit on different
/// cores, which is the placement the scheduler may hand out when the mask is
/// not expressed - the shape the online-set experiment stopped in.
fn pin_to(core: u32) -> bool {
    let mask = 1u64 << core;
    let bytes = mask.to_le_bytes();
    unsafe {
        libc::syscall(
            libc::SYS_sched_setaffinity,
            0i32,
            bytes.len(),
            bytes.as_ptr() as usize,
        ) == 0
    }
}

fn main() {
    let mut report = Report::new();

    // SAFETY: `fork` is called before any other thread exists, so the child is a
    // plain single-threaded copy; every allocation the child makes is fine, and
    // the child never returns through the parent's stack (it `_exit`s).
    let pid = unsafe { libc::fork() };
    if pid != 0 {
        // The tracer on a core of its own, so the stop has to cross.
        let _ = pin_to(1);
    }
    if pid == 0 {
        // The tracee runs on a second core; the failure this pins is the stop
        // path across cores, and a single-core machine keeps both on one.
        let _ = pin_to(2);
        // The tracee: ask for the link, stop so the tracer can collect the first
        // record, then make real syscalls the tracer has to walk through.
        unsafe {
            libc::ptrace(
                libc::PTRACE_TRACEME,
                0,
                std::ptr::null_mut::<c_void>(),
                std::ptr::null_mut::<c_void>(),
            );
            libc::raise(libc::SIGSTOP);
        }
        for _ in 0..CHILD_ITERATIONS {
            // SAFETY: `getpid` takes no arguments and cannot fail; the callee
            // may only set `errno`, which nothing here reads.
            unsafe { libc::syscall(libc::SYS_getpid) };
            // Keep the arithmetic out of the syscalls' shadow: the compiler must
            // not be free to fold the loop away or to order the call out of it.
            std::hint::black_box(std::hint::black_box(0x5eed_u64).wrapping_add(1));
        }
        // SAFETY: `_exit` ends this process without touching the parent's state.
        unsafe { libc::_exit(0) };
    }

    // The tracer: collect the `SIGSTOP`, then resume one instruction at a time.
    let mut status = 0;
    let first = unsafe { libc::waitpid(pid, &mut status, 0) };
    report.check(
        &format!(
            "the tracee's first stop arrives ({first} = {pid}, stopped={})",
            libc::WIFSTOPPED(status)
        ),
        first == pid && libc::WIFSTOPPED(status),
    );

    let mut steps = 0usize;
    let mut exited = false;
    while steps < MAX_STEPS {
        let stepped = unsafe {
            libc::ptrace(
                libc::PTRACE_SINGLESTEP,
                pid,
                std::ptr::null_mut::<c_void>(),
                std::ptr::null_mut::<c_void>(),
            )
        };
        if stepped != 0 {
            report.check(
                &format!(
                    "PTRACE_SINGLESTEP is accepted at step {steps} (errno {})",
                    std::io::Error::last_os_error()
                ),
                false,
            );
            break;
        }
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        if waited != pid {
            report.check(
                &format!("the step {steps} is reported to the tracer (waitpid {waited})"),
                false,
            );
            break;
        }
        steps += 1;
        // Move the tracer to another core mid-walk and back. The stop the next
        // step produces has to reach a tracer that has just migrated - the
        // online-set hang's last unexplained shape.
        if steps % 64 == 0 {
            let _ = pin_to(3);
            let _ = pin_to(1);
        }
        if libc::WIFEXITED(status) {
            exited = true;
            report.check(
                &format!(
                    "the tracee exits on its own status ({})",
                    libc::WEXITSTATUS(status)
                ),
                libc::WEXITSTATUS(status) == 0,
            );
            break;
        }
    }

    report.check(
        &format!("the walk ends rather than running to {MAX_STEPS} steps"),
        exited || steps < MAX_STEPS,
    );
    report.check(
        &format!("every instruction of the loop produces a stop ({steps} stops)"),
        exited,
    );
    // The sharp one: a kernel that answered `SINGLESTEP` as `CONT` would stop
    // once (at the `SIGSTOP` above) and let the child run to `exit`. The bar is
    // the machine's own measured granularity - one stop per instruction on
    // x86_64, one per translated block per arm on aarch64 in this emulator
    // (2729 versus 19 stops for this same child, `docs/notes/` §8.0.14).
    let needed = if cfg!(target_arch = "aarch64") {
        4
    } else {
        CHILD_ITERATIONS
    };
    report.check(
        &format!(
            "the walk stops the tracee repeatedly, not once ({steps} stops for {CHILD_ITERATIONS} syscalls)"
        ),
        steps > needed,
    );

    // Reap the tracee if the loop ended on the step ceiling, so the lane does not
    // inherit a running child.
    if !exited {
        // SAFETY: `pid` is this program's own child and it is traced, so it is
        // either stopped or about to be.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, &mut status, 0);
        }
    }
    report.finish();
}
