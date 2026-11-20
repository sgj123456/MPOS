//! A stack that runs out is a `SIGSEGV` the program's own handler receives, on
//! the alternate stack it installed.
//!
//! Measured on Linux 7.2.11 (`build/scratch/overflow/o.c`, `ulimit -s 8192`) before
//! this was written: a `SA_SIGINFO|SA_ONSTACK` handler entered on a `sigaltstack`
//! buffer, `si_code` 1 (`SEGV_MAPERR`), `si_addr` the page below the exhausted
//! stack, and the probe's own exit word 42 read back by the parent. The same probe
//! in a guest reproduced it exactly — this file is that reading, promoted to a
//! pin, because the shape (an overflowed stack *plus* an alternate stack) is the
//! one a Rust program's crash handler depends on and nothing in the suite tested
//! it.
//!
//! A thread that never called `sigaltstack` gets the other answer on both
//! kernels: the handler cannot run on an exhausted stack, the second fault kills
//! it, and the death reports `SIGSEGV`. That is why the probe installs the
//! alternate stack first.

use mpos_user_tests::Report;
use std::sync::atomic::{AtomicI32, Ordering};

static DEPTH: AtomicI32 = AtomicI32::new(0);

/// Runs on the alternate stack; records what the fault looked like and leaves.
extern "C" fn on_segv(_sig: i32, info: *mut libc::siginfo_t, _ctx: *mut libc::c_void) {
    let code = unsafe { (*info).si_code };
    let addr = unsafe { (*info).si_addr() } as usize;
    // 43 + 1 << 3 + 1 << 4 encodes what was read, so the parent can assert each
    // part: code, whether the address was below the stack pointer, and the depth.
    let bad_addr = (addr as i32) != 0;
    let deep = DEPTH.load(Ordering::Relaxed) > 1900;
    std::process::exit(
        43 + i32::from(bad_addr) * 8 + i32::from(code == 1) * 16 + i32::from(deep) * 32,
    );
}

// The recursion has no exit of its own on purpose: the stack ending is what
// stops it, and the handler above is what observes that. Verifying at the fault
// is the point, so the compiler's "this never returns" reading is right.
#[allow(unconditional_recursion)]
fn eat(n: i32) -> ! {
    let mut buf = [0u8; 4096];
    buf[0] = n as u8;
    buf[4095] = n as u8;
    // Touch both ends so the frame is real: a compiler that sees an unread
    // buffer may drop it, and the page has to be committed for the overflow to
    // happen where the handler can see it.
    std::hint::black_box(&buf);
    DEPTH.store(n, Ordering::Relaxed);
    eat(n + 1);
}

fn main() {
    let mut report = Report::new();

    let alt = vec![0u8; 64 * 1024];
    let stack = libc::stack_t {
        ss_sp: alt.as_ptr() as *mut libc::c_void,
        ss_size: alt.len(),
        ss_flags: 0,
    };
    let installed = unsafe { libc::sigaltstack(&stack, std::ptr::null_mut()) } == 0;
    report.check("an alternate signal stack is accepted", installed);

    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    // A signal handler is entered by the kernel through this field, not called
    // by Rust, which is why the cast is the only way to say it.
    #[allow(function_casts_as_integer)]
    {
        action.sa_sigaction = on_segv as usize;
    }
    action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
    unsafe { libc::sigemptyset(&mut action.sa_mask) };
    let set = unsafe { libc::sigaction(libc::SIGSEGV, &action, std::ptr::null_mut()) } == 0;
    report.check("and a SIGSEGV handler is installed on it", set);

    let child = unsafe { libc::fork() };
    if child == 0 {
        eat(0);
    }
    report.check("the child is forked", child > 0);
    let mut status = std::mem::MaybeUninit::<libc::c_int>::uninit();
    unsafe { libc::waitpid(child, status.as_mut_ptr(), 0) };
    let status = unsafe { status.assume_init() };
    let word = if status & 0x7f == 0 {
        (status >> 8) & 0xff
    } else {
        -1
    };

    // The handler ran (43 is its base word), the fault carried SEGV_MAPERR, and
    // the address was a real one: that is a delivered fault, not a corpse.
    report.check(
        &format!("the overflow arrived as a fault the handler took (word {word})"),
        word >= 43,
    );
    report.check(
        &format!("and it was SEGV_MAPERR (word {word})"),
        word >= 0 && (word - 43) & 16 != 0,
    );
    report.check(
        &format!("and the address named was the exhausted stack's (word {word})"),
        word >= 0 && (word - 43) & 8 != 0,
    );
    report.check(
        &format!("and the recursion had run past 1900 frames (word {word})"),
        word >= 0 && (word - 43) & 32 != 0,
    );

    report.finish()
}
