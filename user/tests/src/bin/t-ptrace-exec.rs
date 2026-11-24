//! t-ptrace-exec - the stop sequence a traced, single-threaded `execve`
//! produces, and the operation `PTRACE_GET_SYSCALL_INFO` answers at each stop.
//!
//! `strace pwd` on this kernel prints one line - `execve(...) = 0` - and then
//! says `Stray PTRACE_EVENT_EXEC from pid N, trying to recover...`; on Linux the
//! same command prints the exec and then every syscall `pwd` makes. This program
//! is the reading that says where the sequence diverges.
//!
//! This is `strace`'s own startup shape: the child raises `SIGSTOP`, the parent
//! `PTRACE_SEIZE`s it with `TRACEEXEC | TRACESYSGOOD | TRACEEXIT`, `INTERRUPT`s
//! it and then `SIGCONT`s it. The exec half was measured on a current host
//! first (`build/scratch/ptrace-exec/probe.c`; `probe_legacy.c` for the
//! no-`TRACEEXEC` order):
//!
//! ```text
//!  0: stop sig=  5 (0x5)  event=128 psi=NONE                  (the INTERRUPT, at once)
//!  1: stop sig=133 (0x85) event=0   psi=ENTRY nr=14           (rt_sigreturn)
//!  2: stop sig=133 (0x85) event=0   psi=EXIT  nr=0
//!  3: stop sig= 18 (0x12) event=0   psi=NONE                  (SIGCONT)
//!  4: stop sig=133 (0x85) event=0   psi=ENTRY nr=59           (execve entry)
//!  5: stop sig=  5 (0x5)  event=4   psi=NONE  msg=<pid>       (PTRACE_EVENT_EXEC)
//!  6: stop sig=133 (0x85) event=0   psi=EXIT  nr=0            (execve exit)
//!  7: ... the new image's own syscalls ...
//! ```
//!
//! The facts a tracer's state machine depends on, and the three this kernel
//! got wrong when `strace pwd` printed one line and stopped:
//!
//! * the interrupt is a stopping point **at once**, not a syscall boundary the
//!   tracee may reach before the tracer arms - a deferred one lets `SIGCONT`
//!   run the tracee into `execve` unarmed;
//! * a syscall's exit stop only exists paired with its entry stop: a call that
//!   entered while the tracee was unarmed produces **no** exit stop, or the
//!   tracer's enter/exit bookkeeping is one phase off for the rest of the trace;
//! * at the exec event `PTRACE_GETEVENTMSG` is the **former tid** (the pid here;
//!   exec does not change it) and `PTRACE_GET_SYSCALL_INFO` is **NONE**, not the
//!   execve entry - the wrong operation made `strace` decode the old image's
//!   argv out of the new address space and print raw pointers.
//!
//! With those, the execve exit stop still follows the event and the new image's
//! syscalls are all traced. `docs/notes/` §6.121 records the before and after.

use mpos_user_tests::Report;

/// `PTRACE_GET_SYSCALL_INFO`, from Linux's `ptrace.h`.
const PTRACE_GET_SYSCALL_INFO: libc::c_uint = 0x420e;
const PTRACE_GETEVENTMSG: libc::c_uint = 0x4201;
const PTRACE_O_TRACESYSGOOD: usize = 0x1;
const PTRACE_O_TRACEEXEC: usize = 0x10;
const PTRACE_O_TRACEEXIT: usize = 0x40;
const PTRACE_EVENT_EXEC: libc::c_int = 4;
const PTRACE_EVENT_STOP: libc::c_int = 128;

#[repr(C)]
#[derive(Default, Copy, Clone)]
struct SyscallEntry {
    nr: u64,
    args: [u64; 6],
}

#[repr(C)]
#[derive(Default, Copy, Clone)]
struct SyscallExit {
    rval: i64,
    is_error: u8,
}

#[repr(C)]
union Payload {
    entry: SyscallEntry,
    exit: SyscallExit,
    pad: [u8; 64],
}

#[repr(C)]
struct SyscallInfo {
    op: u8,
    pad: [u8; 3],
    arch: u32,
    instruction_pointer: u64,
    stack_pointer: u64,
    payload: Payload,
}

fn ptrace(
    request: libc::c_uint,
    pid: libc::pid_t,
    addr: *mut libc::c_void,
    data: *mut libc::c_void,
) -> isize {
    unsafe { libc::ptrace(request as _, pid, addr, data) as isize }
}

fn info_of(child: libc::pid_t) -> Option<SyscallInfo> {
    let mut info = SyscallInfo {
        op: 0xff,
        pad: [0; 3],
        arch: 0,
        instruction_pointer: 0,
        stack_pointer: 0,
        payload: Payload { pad: [0; 64] },
    };
    let size = core::mem::size_of::<SyscallInfo>();
    let answer = ptrace(
        PTRACE_GET_SYSCALL_INFO,
        child,
        size as *mut libc::c_void,
        &mut info as *mut SyscallInfo as *mut libc::c_void,
    );
    if answer <= 0 { None } else { Some(info) }
}

#[derive(Default, Clone, Copy)]
struct Seen {
    signal: libc::c_int,
    event: libc::c_int,
    op: u8,
    nr: u64,
    message: u64,
}

fn describe(seen: &Seen) -> &'static str {
    match seen.op {
        0 => "NONE",
        1 => "ENTRY",
        2 => "EXIT",
        3 => "SECCOMP",
        _ => "other",
    }
}

fn main() {
    let mut r = Report::new();
    println!("t-ptrace-exec");

    let child = unsafe { libc::fork() };
    if child == 0 {
        // What `strace`'s child does: no `TRACEME`, because the tracer may use
        // `PTRACE_SEIZE`; it stops itself and waits to be seized and continued.
        unsafe {
            libc::raise(libc::SIGSTOP);
            let path = c"/bin/true";
            let argv = [c"true".as_ptr(), core::ptr::null()];
            libc::execve(path.as_ptr(), argv.as_ptr(), core::ptr::null());
            libc::_exit(127);
        }
    }
    if child <= 0 {
        r.check("a tracee could be forked", false);
        r.finish();
    }

    let mut status: libc::c_int = 0;
    let _ = unsafe { libc::waitpid(child, &mut status, libc::WUNTRACED) };
    // `strace`'s own option word, including `TRACEEXIT`: a `SETOPTIONS` naming a
    // bit the kernel does not know is `EINVAL`, and `strace` dies on it, so
    // `SEIZE` carrying the same word is also the check that all three are served.
    let seized = ptrace(
        libc::PTRACE_SEIZE as libc::c_uint,
        child,
        core::ptr::null_mut::<libc::c_void>(),
        (PTRACE_O_TRACESYSGOOD | PTRACE_O_TRACEEXEC | PTRACE_O_TRACEEXIT) as *mut libc::c_void,
    );
    r.check(
        &format!("PTRACE_SEIZE accepts strace's option word ({seized})"),
        seized == 0,
    );
    // `strace` follows `SEIZE` with `INTERRUPT` and only then `SIGCONT`. The
    // interrupt is a stopping point *now* (the tracee is already stopped), so
    // it must be honoured there: a deferred request lets the `SIGCONT` run the
    // tracee past the point where the tracer arms `PTRACE_SYSCALL`.
    let interrupted = ptrace(
        libc::PTRACE_INTERRUPT as libc::c_uint,
        child,
        core::ptr::null_mut::<libc::c_void>(),
        core::ptr::null_mut::<libc::c_void>(),
    );
    r.check(
        &format!("PTRACE_INTERRUPT accepts a stopped tracee ({interrupted})"),
        interrupted == 0,
    );
    unsafe { libc::kill(child, libc::SIGCONT) };

    let mut stops: Vec<Seen> = Vec::new();
    let mut exited = None;
    for _ in 0..80 {
        if unsafe { libc::waitpid(child, &mut status, 0) } != child {
            break;
        }
        if libc::WIFEXITED(status) {
            exited = Some(libc::WEXITSTATUS(status));
            break;
        }
        if libc::WIFSIGNALED(status) {
            exited = Some(128 + libc::WTERMSIG(status));
            break;
        }
        let mut seen = Seen {
            signal: libc::WSTOPSIG(status),
            event: status >> 16,
            ..Seen::default()
        };
        if let Some(info) = info_of(child) {
            seen.op = info.op;
            if info.op == 1 {
                // SAFETY: `op` says the entry variant.
                seen.nr = unsafe { info.payload.entry.nr };
            }
        }
        let mut message: u64 = 0;
        ptrace(
            PTRACE_GETEVENTMSG,
            child,
            core::ptr::null_mut(),
            &mut message as *mut u64 as *mut libc::c_void,
        );
        seen.message = message;
        println!(
            "stop {}: sig={} event={} psi={} nr={} msg={}",
            stops.len(),
            seen.signal,
            seen.event,
            describe(&seen),
            seen.nr,
            seen.message
        );
        stops.push(seen);
        if ptrace(
            libc::PTRACE_SYSCALL as libc::c_uint,
            child,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        ) < 0
        {
            break;
        }
    }

    // The Linux shape (`build/scratch/ptrace-exec/probe_seize.c`): the
    // interrupt stop, then the tracee's own syscalls, the execve entry, the
    // event (NONE, former tid = pid), the exit, then the new image.
    let first = stops.first().copied().unwrap_or_default();
    r.check(
        &format!(
            "the interrupt is reported at once, before SIGCONT runs the tracee (sig={}, event={})",
            first.signal, first.event
        ),
        first.signal == libc::SIGTRAP && first.event == PTRACE_EVENT_STOP,
    );
    let event_at = stops.iter().position(|s| s.event == PTRACE_EVENT_EXEC);
    let event_at = match event_at {
        Some(at) => at,
        None => {
            r.check("a PTRACE_EVENT_EXEC stop arrived", false);
            r.finish();
        }
    };
    r.check("a PTRACE_EVENT_EXEC stop arrived", true);
    let event = stops[event_at];
    r.check(
        &format!(
            "it carries SIGTRAP and event 4 (sig={}, event={})",
            event.signal, event.event
        ),
        event.signal == libc::SIGTRAP,
    );
    let entry = stops
        .get(event_at.wrapping_sub(1))
        .copied()
        .unwrap_or_default();
    r.check(
        &format!(
            "the execve entry stop comes before it (psi={}, nr={})",
            describe(&entry),
            entry.nr
        ),
        entry.op == 1 && entry.nr == libc::SYS_execve as u64,
    );
    r.check(
        &format!(
            "the event's former tid is this pid (msg={}, pid={child})",
            event.message
        ),
        event.message == child as u64,
    );
    r.check(
        &format!(
            "the event stop answers PTRACE_SYSCALL_INFO_NONE (op={})",
            describe(&event)
        ),
        event.op == 0,
    );
    let exit = stops.get(event_at + 1).copied().unwrap_or_default();
    r.check(
        &format!(
            "the execve exit stop still follows the event (psi={})",
            describe(&exit)
        ),
        exit.op == 2,
    );
    let after = stops
        .iter()
        .skip(event_at + 2)
        .any(|s| s.op == 1 || s.op == 2);
    r.check(
        &format!(
            "the new image's own syscalls are traced after it ({} stops in all)",
            stops.len()
        ),
        after,
    );
    r.check(
        &format!("the tracee ran to a normal exit ({exited:?})"),
        exited == Some(0),
    );

    // The legacy shape: `PTRACE_O_TRACEEXEC` clear. Linux's measured order is
    // entry, exit, then a **plain** `SIGTRAP` (`probe_legacy.c`) - the trap
    // does not replace the exit stop. `TRACEME` is the shape a legacy tracer
    // starts with.
    let legacy = unsafe { libc::fork() };
    if legacy == 0 {
        unsafe {
            libc::ptrace(
                libc::PTRACE_TRACEME as _,
                0,
                core::ptr::null_mut::<libc::c_void>(),
                core::ptr::null_mut::<libc::c_void>(),
            );
            libc::raise(libc::SIGSTOP);
            let path = c"/bin/true";
            let argv = [c"true".as_ptr(), core::ptr::null()];
            libc::execve(path.as_ptr(), argv.as_ptr(), core::ptr::null());
            libc::_exit(127);
        }
    }
    if legacy <= 0 {
        r.check("a legacy tracee could be forked", false);
        r.finish();
    }
    let mut status: libc::c_int = 0;
    let _ = unsafe { libc::waitpid(legacy, &mut status, 0) };
    let _ = ptrace(
        libc::PTRACE_SETOPTIONS as libc::c_uint,
        legacy,
        core::ptr::null_mut::<libc::c_void>(),
        PTRACE_O_TRACESYSGOOD as *mut libc::c_void,
    );
    let mut legacy_stops: Vec<Seen> = Vec::new();
    let mut legacy_exited = None;
    for _ in 0..80 {
        if ptrace(
            libc::PTRACE_SYSCALL as libc::c_uint,
            legacy,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        ) < 0
        {
            break;
        }
        if unsafe { libc::waitpid(legacy, &mut status, 0) } != legacy {
            break;
        }
        if libc::WIFEXITED(status) {
            legacy_exited = Some(libc::WEXITSTATUS(status));
            break;
        }
        if libc::WIFSIGNALED(status) {
            legacy_exited = Some(128 + libc::WTERMSIG(status));
            break;
        }
        let mut seen = Seen {
            signal: libc::WSTOPSIG(status),
            event: status >> 16,
            ..Seen::default()
        };
        if let Some(info) = info_of(legacy) {
            seen.op = info.op;
            if info.op == 1 {
                // SAFETY: `op` says the entry variant.
                seen.nr = unsafe { info.payload.entry.nr };
            }
        }
        println!(
            "legacy stop {}: sig={} event={} psi={} nr={}",
            legacy_stops.len(),
            seen.signal,
            seen.event,
            describe(&seen),
            seen.nr
        );
        legacy_stops.push(seen);
    }
    let at = legacy_stops
        .iter()
        .position(|s| s.op == 1 && s.nr == libc::SYS_execve as u64);
    let Some(at) = at else {
        r.check("the legacy trace contains the execve entry", false);
        r.finish();
    };
    r.check("the legacy trace contains the execve entry", true);
    r.check(
        &format!(
            "the legacy execve exit stop comes next (psi={})",
            describe(&legacy_stops.get(at + 1).copied().unwrap_or_default())
        ),
        legacy_stops.get(at + 1).is_some_and(|s| s.op == 2),
    );
    let trap = legacy_stops.get(at + 2).copied().unwrap_or_default();
    r.check(
        &format!(
            "the plain SIGTRAP follows it (sig={}, event={}, psi={})",
            trap.signal,
            trap.event,
            describe(&trap)
        ),
        trap.signal == libc::SIGTRAP && trap.event == 0 && trap.op == 0,
    );
    r.check(
        &format!(
            "the new image is traced after the legacy trap ({} stops in all)",
            legacy_stops.len()
        ),
        legacy_stops
            .iter()
            .skip(at + 3)
            .any(|s| s.op == 1 || s.op == 2),
    );
    r.check(
        &format!("the legacy tracee ran to a normal exit ({legacy_exited:?})"),
        legacy_exited == Some(0),
    );
    r.finish();
}
