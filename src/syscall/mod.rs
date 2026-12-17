//! The system-call surface: Linux x86_64 numbers and the dispatch that turns
//! a register block into a call.
//!
//! The register convention is the Linux one: number in `rax`, arguments in
//! `rdi, rsi, rdx, r10, r8, r9`, result in `rax`. `rcx` and `r11` are
//! deliberately absent from the argument list because x86_64's `syscall`
//! instruction destroys them, so a later move from the interrupt gate to
//! that instruction cannot break the convention. Errors come back as
//! negative errno values in `rax`.
//!
//! The dispatch runs the handlers, which need a console and a scheduler
//! under them, so it only exists on the machine. The Linux module's *number
//! table* and its pure *ABI half* (`linux::abi`: flag values, struct
//! layouts, argument shaping) compile on the host too - that is where the
//! man-page contract is unit-tested, and where a change to a flag bit or a
//! struct offset reads as a red test instead of a mystery on the machine.

/// The two suites this layer carries for a test build: the dispatch gate, entered
/// from a task and from the kernel, and the pipes/tty/signals family that goes
/// through it. The gate's cases run at `Phase::Vfs` and the family's at
/// `Phase::Ipc`, and the harness (`src/board/kunit.rs`) lists both.
/// `docs/NOTES.md` §15.22 records why the gate's cases could not stay in `vfs`'s
/// suite, §15.23 why the family is here rather than beside `vfs` or `sched`.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub mod kunit;

/// Linux x86_64 syscall number mapping and POSIX handlers.
pub mod linux;

/// Base address for user mmap: where every process's mmap cursor starts.
///
/// The cursor only moves downward from here, so the mmap region grows from
/// the top of the address space toward the program image. That shape -
/// heap low, huge hole, mmap high - is what Linux gives a static program,
/// and musl's allocator notices the difference: it sizes its regions from
/// what the kernel hands back, and a base in the low gigabytes makes those
/// regions collide with the break.
///
/// Defined per-architecture in `crate::mm` (an address-space layout fact, not a
/// dispatch one); re-exported here so the mmap handlers' `crate::syscall::MMAP_BASE`
/// paths keep resolving while `sched` names `crate::mm` directly (the edge that
/// used to run through this layer, `NOTES.md` §9.1).
pub use crate::mm::elf::MMAP_BASE;

/// The errno values [`linux::dispatch`] returns, already negated for `rax`.
///
/// The table itself lives at the crate root (`crate::err`) so that a layer
/// *below* this one can refuse in Linux's language without naming the dispatch
/// table underneath it - the edge every `VfsError` mapper and driver used to
/// reach up for. The re-export keeps this layer's handlers' existing
/// `crate::syscall::err::` paths working; new callers name `crate::err`.
pub use crate::err;

/// How many register arguments a syscall may pass.
pub const ARG_COUNT: usize = 6;

/// The file-creation mask every process starts with: `022`, so a file made with
/// the usual `0666` arrives `0644` and a directory made with `0777` arrives
/// `0755` - which is what init's own `umask 022` leaves behind. It lives in the
/// `abi` leaf (the scheduler seeds a task's umask with it on a path that does not
/// reach dispatch) and is re-exported here so `crate::syscall::DEFAULT_UMASK`
/// stays the name callers already use.
pub use mpos_abi::DEFAULT_UMASK;

/// The last few system calls the kernel entered, for the panic handler.
///
/// A panic names the place the damage was *noticed*, and in a kernel that is
/// routinely a whole system call after the write that caused it: the fault is
/// a collection reading its own bookkeeping wrong, and the write that broke
/// it was in whatever ran before. The one question worth answering first is
/// therefore which call the machine was actually in, and a ring of the last
/// few answers it without guessing. The entries are the number and the first
/// two arguments - enough to tell a `linkat` from a `write`, which is the
/// whole of what it is for - and the cost is a handful of relaxed stores per
/// call, cheap enough to leave on.
///
/// Machine-only, like the dispatch it records: a host build has no console to
/// print the ring to, and nothing that panics for want of it.
#[cfg(target_os = "none")]
pub mod trail {
    use core::sync::atomic::{AtomicUsize, Ordering};

    /// How many calls are remembered. Eight is deep enough to see a pattern
    /// (a loop of `openat`/`write`/`close`) and short enough to read off a
    /// serial line in one glance.
    pub const DEPTH: usize = 8;

    static NEXT: AtomicUsize = AtomicUsize::new(0);
    static NR: [AtomicUsize; DEPTH] = [const { AtomicUsize::new(0) }; DEPTH];
    static A0: [AtomicUsize; DEPTH] = [const { AtomicUsize::new(0) }; DEPTH];
    static A1: [AtomicUsize; DEPTH] = [const { AtomicUsize::new(0) }; DEPTH];

    /// Record one call, at dispatch entry - before anything can go wrong.
    pub fn note(nr: u64, args: [usize; super::ARG_COUNT]) {
        let at = NEXT.fetch_add(1, Ordering::Relaxed) % DEPTH;
        NR[at].store(nr as usize, Ordering::Relaxed);
        A0[at].store(args[0], Ordering::Relaxed);
        A1[at].store(args[1], Ordering::Relaxed);
    }

    /// Print the ring, oldest first.
    pub fn dump() {
        let next = NEXT.load(Ordering::Relaxed);
        let count = next.min(DEPTH);
        crate::println!("  last {count} syscalls, oldest first (number, arg0, arg1):");
        for i in 0..count {
            let at = (next + DEPTH - count + i) % DEPTH;
            crate::println!(
                "    nr {:3} {:#x} {:#x}",
                NR[at].load(Ordering::Relaxed),
                A0[at].load(Ordering::Relaxed),
                A1[at].load(Ordering::Relaxed),
            );
        }
    }
}

/// The userland-boundary primitives live at the crate root (`crate::uaccess`)
/// so that a layer *below* `syscall` can validate a caller's pointer and turn a
/// `VfsError` into an errno without naming this module - the V-9 inversion
/// `ARCHITECTURE.md` §11.1.5 records. The re-exports keep the paths this layer's
/// handlers already use; new callers outside `syscall` name `crate::uaccess`.
/// `MAX_IO` and `err_of` are reached only by machine-compiled handlers, so their
/// re-exports are gated to match; `buffer_ok` is reached on the host too.
pub(crate) use crate::uaccess::buffer_ok;
#[cfg(target_os = "none")]
pub(crate) use crate::uaccess::{MAX_IO, err_of};

/// Maximum length of a path argument.
pub(crate) const MAX_PATH: usize = 255;

/// The longest **symlink target** Linux accepts: `PATH_MAX - 1`.
///
/// A path *component* is capped at 255 (`MAX_PATH`), but a symlink's target is a
/// whole path, not one component - and Linux's own limit is measured rather than
/// assumed (the t.c probe, 7.3.4): `symlink(4095 bytes)` succeeds
/// and `readlink` reads 4095 back, while 4096 and 4097 are `ENAMETOOLONG` (36).
/// So the largest target a valid filesystem can hold is 4095, and that is also
/// the bound `readlink` may trust an inode's `size` against.
///
/// This kernel applied `MAX_PATH` (255) to the target, so a link a real
/// filesystem can hold was refused by the door that makes it.
pub const MAX_SYMLINK_TARGET: usize = mpos_abi::MAX_SYMLINK_TARGET_BYTES;

/// Parse a NUL-terminated string argument - the Linux ABI's path shape - into
/// an owned String.
///
/// The string's own NUL is the length word, so the kernel cannot know up
/// front how far the caller means it to run. The scan therefore validates one
/// page at a time and stops at the first terminator, which keeps a short
/// string that ends inside its last mapped page from being rejected for the
/// unmapped bytes beyond it. A string with no NUL within [`MAX_PATH`]
/// characters answers `ENAMETOOLONG`, the errno Linux uses for exactly that.
pub(crate) fn cstr_arg(ptr: usize, from_user: bool) -> Result<alloc::string::String, isize> {
    cstr_limit(ptr, from_user, MAX_PATH)
}

/// [`cstr_arg`] for the strings of an `execve`'s `envp` and `argv` arrays,
/// whose limit is not a path's. Linux caps a *pathname* at 255 bytes per
/// component, but an environment string is only bounded by the argument
/// block's total - `COLLECT_GCC_OPTIONS` and friends from a real compiler
/// run past 255 bytes easily - and refusing one is what makes `gcc` fail
/// with `posix_spawn: Filename too long` before it ever runs a subprocess.
pub(crate) const MAX_ARG_STR: usize = crate::sched::ARGS_BYTES_MAX;

pub(crate) fn cstr_limit(
    ptr: usize,
    from_user: bool,
    limit: usize,
) -> Result<alloc::string::String, isize> {
    if ptr == 0 {
        return Err(err::EFAULT);
    }
    let mut bytes = alloc::vec::Vec::new();
    let mut p = ptr;
    loop {
        // A page-table entry covers a whole page, so validating the first
        // byte of one validates every byte of it.
        if (p & 0xfff == 0 || p == ptr) && !buffer_ok(p, 1, false, from_user) {
            return Err(err::EFAULT);
        }
        let b = unsafe { (p as *const u8).read_unaligned() };
        if b == 0 {
            break;
        }
        bytes.push(b);
        if bytes.len() > limit {
            return Err(err::ENAMETOOLONG);
        }
        p += 1;
    }
    core::str::from_utf8(&bytes)
        .map(alloc::string::String::from)
        .map_err(|_| err::EINVAL)
}

/// Parse a NULL-terminated array of NUL-terminated strings - the Linux ABI's
/// argv shape - into an owned vector. An absent array (`NULL`) is empty.
/// `limit` is the per-string ceiling: [`MAX_PATH`] for the `argv` a caller
/// spells as paths, [`MAX_ARG_STR`] for the environment.
pub(crate) fn argv_arg(
    ptr: usize,
    limit: usize,
) -> Result<alloc::vec::Vec<alloc::string::String>, isize> {
    if ptr == 0 {
        return Ok(alloc::vec::Vec::new());
    }
    let mut out = alloc::vec::Vec::new();
    let mut p = ptr;
    loop {
        if !buffer_ok(p, core::mem::size_of::<usize>(), false, true) {
            return Err(err::EFAULT);
        }
        let entry = unsafe { (p as *const usize).read_unaligned() };
        if entry == 0 {
            break;
        }
        if out.len() >= crate::sched::ARGV_MAX {
            return Err(err::E2BIG);
        }
        out.push(cstr_limit(entry, true, limit)?);
        p += core::mem::size_of::<usize>();
    }
    Ok(out)
}

/// Dispatch a Linux x86_64 syscall number - the numbers a musl binary
/// speaks, in `src/syscall/linux/nr.rs`.
///
/// `from_user` is `true` when the dispatch was reached through the
/// `syscall` gate from ring 3 (the normal case) and `false` when the
/// kernel is calling a handler on its own behalf: the gate validates
/// user pointers, and the kernel's own buffers do not need that walk.
///
/// `regs_ptr` is the raw pointer to the register frame on the kernel
/// stack, used by execve to patch the return address and stack pointer
/// so the process enters the new image on `sysretq`, and read through
/// `hal::user_ip` to build a seccomp filter's `seccomp_data`. It is null
/// for a call the kernel makes on its own behalf, which has no frame.
///
/// # Safety
/// `regs_ptr` must be null or the syscall gate's own frame for the calling
/// task. Nothing checks that: the frame lives on that task's kernel stack, and
/// several handlers dereference it. The only callers that pass a frame are the
/// two machine gates, which have just built it.
#[cfg(target_os = "none")]
pub unsafe fn linux_dispatch(
    nr: u64,
    args: [usize; ARG_COUNT],
    from_user: bool,
    regs_ptr: *mut (),
) -> isize {
    trail::note(nr, args);
    // Fire an interval timer that came due while the task was in ring 3. The
    // clock covers a spinning task and the scheduler covers an idle core;
    // this covers the third state - a task in and out of syscalls - so no
    // caller waits a whole slice past its deadline.
    crate::sched::check_itimer();
    // The two moments a tracer wants to see: the call before it is made and its
    // result before it is returned. Both are ordinary stops in the task table,
    // and both are no-ops - one branch on a flag - for every task no tracer has
    // touched, which is every task on a machine whose `ptrace` handler has not
    // been ported: with no tracer there is no stop to take. The operations are
    // the machine's (`hal::Gate`), so the pair runs on both machines either way.
    //
    // The entry stop answers the number as well as the arguments, and `nr` is
    // rebound to it: a tracer that rewrote the number slot there redirected the
    // call, and every later use of it - the dispatch, the exit stop's report and
    // the signal delivery's restart question - is a question about the call that
    // runs, not the one that was asked for.
    let (nr, args) = linux::proc::syscall_entry_stop(regs_ptr, nr, args);
    // The call this task is *inside*, for `/proc/<pid>/syscall`: recorded here
    // because the gate's frame is this task's only until the dispatch returns,
    // and the arguments are clobbered by every nested call. `sp`/`pc` come from
    // the frame the same way `user_ip` already does; both are cheap reads of
    // the machine's saved registers, not a whole `UserFrame` copy.
    //
    // A null frame is a call the kernel made on its own behalf: there is no
    // user context, and it belongs to no `/proc` entry.
    if !regs_ptr.is_null() {
        // SAFETY: `regs_ptr` is the gate's own frame, per this function's contract.
        let sp = unsafe { crate::hal::user_sp(regs_ptr) };
        let pc = unsafe { crate::hal::user_ip(regs_ptr) };
        crate::sched::enter_syscall(nr, args, sp, pc);
    }
    // SAFETY: the caller's contract, passed through unchanged.
    let ret = unsafe { linux::dispatch(nr, args, from_user, regs_ptr) };
    // The call has returned: nothing is in flight now. Cleared *before* the
    // signal delivery below, because a handler runs in ring 3 - if the delivery
    // rewrites the frame and jumps in, the task is no longer inside a call.
    crate::sched::leave_syscall();
    // The other half of the rule: a page-table edit inside this call that could
    // not wait for its acks left the mask deferred, and the call's exit is where
    // the wait is safe again - nothing is in flight, no table lock is held, and
    // the edit's own interrupt mask was restored by its guard's `Drop` on the
    // way out. Without this the mask would wait for a `table_hold` that a
    // flush outside the task table never takes.
    #[cfg(target_os = "none")]
    {
        crate::hal::kernel::service_pending_flush();
        crate::hal::kernel::settle_deferred_tlb_shootdowns();
    }
    let ret = linux::proc::syscall_exit_stop(regs_ptr, nr, args, ret);
    // The call's result goes into the frame *now*, before the signal delivery
    // below, and that order is the whole reason this is not the gate's own
    // return sequence: entering a handler rewrites the frame, and on aarch64
    // the result slot is `x0` - the handler's first argument, which is the
    // signal number there. The gate's machines differ on whether the slot is
    // anything else (`hal::Gate::set_result`).
    //
    // SAFETY: `regs_ptr` is the gate's own frame for this task, or null.
    unsafe { crate::hal::set_result(regs_ptr, ret) };
    // Signals are delivered here rather than before the call: a handler has to
    // see the *result* of the syscall it interrupted, and the result does not
    // exist until the call has returned. Jumping into a handler means
    // rewriting the frame the task will `sysretq` through, which is why this
    // is also the only delivery point that can run one that needs a frame -
    // and the only one that can rewind an interrupted call, because the frame
    // it rewrites is the record of the call's own arguments.
    //
    // A machine that declares a signal frame (`mpos_signal_frame`) delivers a
    // handler here; one that has not built its `sigcontext`/`rt_sigreturn` yet
    // has no frame to rewrite, so the call's own value is simply returned.
    // A first `/init` that only runs and exits needs no handler either way.
    #[cfg(mpos_signal_frame)]
    let delivered = linux::deliver_signal(regs_ptr, nr, ret);
    // A wait that temporarily replaced the blocked mask (epoll_pwait/ppoll)
    // restores the process's own mask here. A handler delivered above has
    // already installed its own mask and cleared the temporary flag, so this
    // is a no-op for that path and the restore for every non-delivered exit.
    crate::sched::restore_temporary_blocked();
    #[cfg(mpos_signal_frame)]
    if delivered {
        // The interrupted call's value belongs to the handler now: it is in the
        // frame's `sigcontext`, waiting for `rt_sigreturn` to put it back.
        // What the *handler* runs with in the result slot is the machine's
        // business (`enter` wrote it), so nothing is written here.
        return ret;
    }
    ret
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::err;

    #[test]
    fn errors_match_the_errno_values_they_name() {
        assert_eq!(err::ENOENT, -2);
        assert_eq!(err::ESRCH, -3);
        assert_eq!(err::ENOEXEC, -8);
        assert_eq!(err::EBADF, -9);
        assert_eq!(err::ECHILD, -10);
        assert_eq!(err::EAGAIN, -11);
        assert_eq!(err::EFAULT, -14);
        assert_eq!(err::EBUSY, -16);
        assert_eq!(err::EEXIST, -17);
        assert_eq!(err::ENOTDIR, -20);
        assert_eq!(err::EISDIR, -21);
        assert_eq!(err::EINVAL, -22);
        assert_eq!(err::EFBIG, -27);
        assert_eq!(err::ENOSPC, -28);
        assert_eq!(err::EPIPE, -32);
        assert_eq!(err::ENOSYS, -38);
    }
}
