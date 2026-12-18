//! Linux-compatible syscall handlers: the ones that need a running machine.
//! Memory: `mmap`, `munmap`, `mremap`, `mprotect`, `brk`. Time: `nanosleep`,
//! `clock_gettime`, `gettimeofday`, `setitimer`. Identity: `getpid`, `gettid`,
//! `getppid`, `kill`/`tkill`. Process: `execve`, `exit`/`exit_group`, `wait4`,
//! `fork` (clone), `uname`, `futex`, process groups.
//!
//! The calls whose whole behaviour is argument shaping and table answers -
//! `prctl`, `umask`, `getrandom`, the rlimit family, the affinity and
//! registration calls - live in [`super::abi`], where the host tests reach
//! them; this module keeps the parts that sleep, switch, or touch the
//! machine.

use alloc::string::String;
use alloc::sync::Arc;

use super::abi;
use super::nr;
use crate::hal::UserFrameOps;
use crate::sched::TaskId;
use crate::syscall::{ARG_COUNT, argv_arg, buffer_ok, cstr_arg, err, err_of};

/// The ABI's register file, at the machine's width - the same type the
/// scheduler carries a stopped task's registers in (`hal::AbiRegs`), so the two
/// layers spell it from the machine's own count and not from each other.
type AbiRegs = crate::hal::AbiRegs;

/// `SI_USER`: the signal came from `kill`, not from the hardware. It is what a
/// handler reads out of `si_code` to tell a deliberate signal from a fault.
const SI_USER: i32 = 0;

/// Write the frame a handler will run on and point the task at it.
///
/// `restart` is the call number to run again after the handler returns, or
/// `None` when this delivery resumes the interrupted code instead - see
/// [`restart_verdict`]. A restart is what `SA_RESTART` asks for, and the frame
/// is the whole of how it happens: `rt_sigreturn` puts the registers back, so
/// pointing the saved `rip` back at the `syscall` instruction with the number
/// in `rax` *is* the rewind. The arguments need nothing extra - they are still
/// in the registers this frame saves (the handler has not run yet, and it runs
/// on its own copy of them), which is why `rt_sigreturn` hands back the
/// caller's original arguments for free.
///
/// The frame's *shape* is the machine's (`hal::SignalFrame`); what stays here is
/// the policy around it - which stack, which mask, which restorer - and the two
/// scheduler calls a delivery needs, which the machine cannot make: writing the
/// bytes into the process's own memory, and installing the handler's mask.
///
/// Returns `false` when the frame cannot be written - the stack is not mapped,
/// or not writable, or the disposition has no restorer - which leaves the
/// caller to take the default action rather than to lose the signal.
#[cfg(mpos_signal_frame)]
fn build_frame(
    regs_ptr: *mut (),
    sig: u8,
    action: &crate::sched::signal::Action,
    info: &crate::sched::signal::SigInfo,
    ret: isize,
    restart: Option<u64>,
) -> bool {
    // The interrupted call's register file, with `ret` - its own answer - in the
    // result slot. That is what the frame saves, or what the restart number
    // replaces.
    let regs = capture_frame(regs_ptr, ret as usize);
    let interrupted_sp = unsafe { crate::hal::user_context(regs_ptr, 0) }
        .map(|ctx| ctx.sp())
        .unwrap_or(0);
    build_frame_at(
        regs_ptr,
        &regs,
        interrupted_sp,
        sig,
        action,
        info,
        restart,
        false,
    )
}

// The arguments are the ABI's own: each one is a field of the struct this
// call copies in or out, and a bundling type would be a private dialect where
// the uapi has a flat list (AGENTS.md §3, "No private dialects").
#[allow(clippy::too_many_arguments)]
/// The same, for a delivery that already holds the interrupted register file.
///
/// Two doors lead here and they capture their frame differently, which is why
/// the capture is the caller's: a syscall exit has a gate frame and a result to
/// put in the result slot, and a trap has a trap frame whose every register is a
/// live value (`hal::capture_trap_regs`). Everything after the capture - which
/// stack, which mask, which restorer, the write, the apply - is one policy, and
/// it is this function so that the two doors cannot drift apart.
#[cfg(mpos_signal_frame)]
fn build_frame_at(
    regs_ptr: *mut (),
    regs: &AbiRegs,
    interrupted_sp: usize,
    sig: u8,
    action: &crate::sched::signal::Action,
    info: &crate::sched::signal::SigInfo,
    restart: Option<u64>,
    at_trap: bool,
) -> bool {
    let alt = crate::sched::signal_alt_stack(crate::sched::current());
    // A wait's temporary sigmask is not the mask the handler runs under: the
    // saved original mask is what the frame keeps for `rt_sigreturn` and what
    // the handler starts from (plus the signal itself, applied below).
    let blocked = crate::sched::delivery_blocked();
    let delivery = crate::hal::SignalDelivery {
        handler: action.handler,
        // A disposition with no restorer cannot be run at all on this machine -
        // the ABI makes the frame's `pretcode` mandatory - and `SA_RESTORER` is
        // the disposition's own statement that it has one. `None` is what tells
        // the machine's frame builder there is nothing to write.
        restorer: (action.flags & crate::sched::signal::SA_RESTORER != 0 && action.restorer != 0)
            .then_some(action.restorer),
        restart,
        blocked_wire: crate::sched::signal::to_wire(blocked),
        info: crate::hal::SignalInfo {
            signo: info.signo,
            errno: info.errno,
            code: info.code,
            pid: info.pid,
            uid: info.uid,
            value: info.value,
            status: info.status,
            utime: info.utime,
            stime: info.stime,
            addr: info.addr,
            fault: info.fault,
            tid: info.tid,
            overrun: info.overrun,
        },
        alt: alt.map(|stack| (stack.sp, stack.size)),
        on_alt: action.flags & crate::sched::signal::SA_ONSTACK != 0,
        fpu: interrupted_fpu(),
    };
    let mut regs = *regs;
    let mut bytes = [0u8; crate::hal::SIGNAL_FRAME_BYTES];
    // `regs_ptr` goes in as well, because a machine may keep the interrupted
    // floating-point state in its own trap frame rather than in the task's
    // record - aarch64 does, and the record there belongs to the context switch
    // (`SignalFrame::enter`'s `frame` parameter).
    // SAFETY: `regs_ptr` is the gate's own frame for this task, which is the
    // contract `hal::enter_signal_frame` documents.
    let at = unsafe { crate::hal::enter_signal_frame(&mut regs, &mut bytes, &delivery, regs_ptr) };
    let Some(at) = at else {
        return false;
    };
    // The frame sits just below the interrupted pointer, and the pages there
    // are whatever the program's own deepest call ever touched. A signal
    // arriving at the bottom of the touched region has nowhere to go unless
    // the stack grows under it - which is what Linux's frame write relies on
    // (`expand_stack` answering the `put_user`), and what the fault path here
    // already does for the program's own pushes: the same resolver the EL0
    // fault takes, measured from the stack's own floor rather than from the
    // interrupted `sp`, then the write again. A frame the stack cannot back
    // (beyond the slack, past `RLIMIT_STACK`) still refuses, and the default
    // action is what follows.
    if !crate::sched::write_user(at.sp, &bytes)
        && (interrupted_sp == 0
            || !crate::sched::resolve_stack_growth(at.sp)
            || !crate::sched::write_user(at.sp, &bytes))
    {
        return false;
    }
    // `regs` now describes the handler's first instruction, and one of the two
    // writers puts it back - the return address, the stack, and the three
    // argument registers, which only the machine knows where to put.
    //
    // Which writer is not a detail: `apply_frame` writes the *gate's* frame,
    // and a trap frame is a different object on a machine whose interrupt entry
    // pushes its own block (x86_64). Writing a trap frame with the gate's
    // writer would put every register in the wrong slot - so the door says
    // which object it holds, and the machine answers for its own shape.
    if at_trap {
        unsafe { crate::hal::restore_trap_regs(regs_ptr, &regs) };
    } else {
        apply_frame(regs_ptr, &regs);
    }
    crate::sched::set_current_blocked(action.handler_mask(sig, blocked));
    if action.flags & crate::sched::signal::SA_RESETHAND != 0 {
        crate::sched::reset_disposition(sig);
    }
    true
}

/// The interrupted floating-point image a frame has to carry, on a machine whose
/// trap frame does not hold one.
///
/// `sched::trace_fpu` is the authoritative read: it makes a running task's
/// *live* registers current first (the lazy scheme's saved block is stale while
/// the task owns them), and then hands back the block. It is the same call
/// `PTRACE_GETFPREGS` makes, for the same reason.
///
/// A machine whose trap frame carries the interrupted registers - aarch64 -
/// answers `None`: its `SignalFrame::enter` reads them from the frame it is
/// given, and asking the record for a second, staler copy would be a lie the
/// frame could then carry.
#[cfg(mpos_signal_frame)]
fn interrupted_fpu() -> Option<[u8; crate::hal::FPU_BYTES]> {
    #[cfg(mpos_fpu_trap)]
    {
        crate::sched::trace_fpu(crate::sched::current())
    }
    #[cfg(not(mpos_fpu_trap))]
    {
        None
    }
}

/// Whether a signal about to be delivered should run the interrupted call
/// again after its handler returns, and the call number to run.
///
/// Three things have to agree, and each is measured rather than assumed:
///
/// * the call came back `EINTR`, which in this kernel means a blocking wait
///   ended with nothing consumed. A call that succeeded - or failed for any
///   other reason - is done, and re-running it would be a second call;
/// * the disposition being delivered has `SA_RESTART`. The default harvester
///   has already run, and what is left reaching this point is either a handler
///   or an ignored signal, so the flags read here are the ones the handler
///   will run under;
/// * the call is one Linux rewinds at all - `abi::restartable` for every
///   syscall but `ioctl`, whose verdict is per *request*
///   (`abi::ioctl_restartable`) because the driver's own return decides it.
///   `poll`, `select`, `epoll_wait` and the sleeps answer `EINTR` whatever the
///   disposition says, and rewinding them would be a handler loop that never
///   returns.
///
/// What the caller sees when all three hold, measured on Linux 7.2 with a
/// terminal read whose `SIGALRM` fired at 100 ms and whose byte arrived at
/// 400 ms: the handler runs at 100 ms, the *read* returns the byte at 400 ms,
/// and `EINTR` never appears. Without the flag the same call answers
/// `-1/EINTR` at 100 ms.
#[cfg(mpos_signal_frame)]
fn restart_verdict(
    nr: u64,
    request: u32,
    ret: isize,
    action: &crate::sched::signal::Action,
) -> Option<u64> {
    let asked = action.flags & crate::sched::signal::SA_RESTART != 0;
    // `ioctl` is the one call whose verdict is per request rather than per
    // number: `restartable(nr)` deliberately leaves `nr::IOCTL` out, and the
    // request word (the second argument, `regs.rsi`) decides instead.
    let restartable = if nr == nr::IOCTL {
        abi::ioctl_restartable(request)
    } else {
        abi::restartable(nr)
    };
    (ret == err::EINTR && asked && restartable).then_some(nr)
}

/// Run a pending signal's handler, or take its default action.
///
/// Called on the way out of every syscall, holding the register frame the task
/// will `sysretq` through. Entering a handler means rewriting the task's whole
/// return context, and this is the door with the most complete context: the
/// report carries the call number, so the interrupted call can be told about a
/// restart it has to make.
///
/// **[`deliver_at_trap`] is the second door**, and it is why the sentence this
/// paragraph used to end with ("a syscall is the only moment the kernel has the
/// frame in a form it can both read and write") is gone: a trap that returns to
/// ring 3 does have one, and `hal::capture_trap_regs` reads it. That door serves
/// what this one cannot - a fault, which arrives as a trap and not as a call -
/// and it pays a price for it: no call number, so no restart advice.
///
/// Returns `true` when a handler was entered, so the caller can report a
/// reassuring zero to the interrupted call instead of its own return value -
/// which is now the handler's to see when it returns.
#[cfg(mpos_signal_frame)]
pub(super) fn deliver_signal(regs_ptr: *mut (), nr: u64, ret: isize) -> bool {
    if regs_ptr.is_null() {
        return false;
    }
    // A traced task's signals are its tracer's business before they are its
    // own: the tracer is told which one is about to arrive and decides whether
    // it does. The signal stays pending across that stop, so what the tracer
    // leaves behind - the same signal, a different one, or nothing at all - is
    // what the lines below go on to find.
    if crate::sched::has_tracer(crate::sched::current()) {
        let mut saved = capture_frame(regs_ptr, ret as usize);
        crate::sched::trace_signal_stop(&mut saved);
        apply_frame(regs_ptr, &saved);
    }
    let Some((sig, info)) = crate::sched::take_deliverable_siginfo() else {
        return false;
    };
    let action = crate::sched::current_disposition(sig);
    // What the program was doing when the signal found it, and what the kernel
    // will hand back for that call. A crash that reproduces on this kernel and
    // not on Linux is a difference in *this* answer: the interrupted call's
    // number and return value decide which of the program's paths the handler
    // returns into. Bounded and only for a handler, so a healthy boot is silent.
    #[cfg(target_os = "none")]
    {
        static TOLD: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
        if action.is_handler() && TOLD.fetch_add(1, core::sync::atomic::Ordering::Relaxed) < 8 {
            crate::hal::kernel::print_line(format_args!(
                "mpos: interrupted sig={sig} nr={nr} ret={ret} flags={:#x} restart={}\n",
                action.flags,
                abi::restartable(nr) && action.flags & crate::sched::signal::SA_RESTART != 0
            ));
        }
    }
    if action.is_ignore() {
        return false;
    }
    if action.is_default() {
        // With no handler the default action table decides, and it does not
        // give one answer. The great majority of signals terminate; `SIGCONT`
        // resumes and `SIGSTOP` stops. Before this kernel had a stop state to
        // be in, "no handler" and "dies of it" really were the same thing.
        match crate::sched::signal::default_action(sig) {
            crate::sched::signal::DefaultAction::Terminate => {
                // The one door a fatal signal ends a task through, and the
                // reason it is not a bare `exit`: a signal with no handler
                // takes the whole thread group, as Linux's `complete_signal`
                // does when it sets `SIGNAL_GROUP_EXIT`. A direct `exit` here
                // ended only this thread, so a leader that killed itself left
                // its parked sibling alive and the parent's `wait` parked
                // forever (`docs/notes/` §6.77b, §7.4h).
                crate::sched::die_of_fatal_signal(sig);
            }
            crate::sched::signal::DefaultAction::Ignore => return false,
            // Arriving at a task that is *running*: it is already going, so the
            // signal has said everything it had to say. The state it changes -
            // ending a stop - is the sender's to change, because a stopped task
            // is not here to receive it.
            crate::sched::signal::DefaultAction::Continue => return false,
            crate::sched::signal::DefaultAction::Stop => {
                let mut saved = capture_frame(regs_ptr, ret as usize);
                crate::sched::group_stop(&mut saved, sig);
                apply_frame(regs_ptr, &saved);
                return false;
            }
        }
    }
    // The second argument, which is the request word for an `ioctl` and
    // meaningless for every other number `restart_verdict` asks about. The
    // frame is still the syscall-entry one here: the tracer and group-stop
    // paths above returned, and `build_frame` - which rewrites it - runs only
    // after this reads it.
    // SAFETY: `regs_ptr` is the gate's own frame for this task, which is
    // the contract `hal::syscall_args` documents.
    let request = unsafe { crate::hal::syscall_args(regs_ptr) }[1] as u32;
    if !build_frame(
        regs_ptr,
        sig,
        &action,
        &info,
        ret,
        restart_verdict(nr, request, ret, &action),
    ) {
        // Nothing to run, or nowhere to put the frame - and the default action
        // for every signal this kernel names is to die of it, with the number
        // in the exit code so the parent can tell which one it was.
        crate::sched::die_of_fatal_signal(sig);
    }
    true
}

/// Run a pending signal's handler on a **trap** frame, or take its default
/// action. `false` leaves the signal pending.
///
/// The second door onto a handled signal, and the one Linux actually uses for a
/// program that never calls: a trap from ring 3 arrives with every register
/// already saved on the kernel stack by the machine's own entry stub, so the
/// whole return context the handler needs exists at that moment. The syscall
/// return is not the only moment one exists - it was only the only moment this
/// kernel had *built* one (`deliver_signal`'s doc, which this falsifies;
/// `docs/notes/` §2.13).
///
/// What a trap does not have is a call: no number for `SA_RESTART` to rewind,
/// no return value for the result slot, and no second argument that is an
/// `ioctl`'s request word. So `restart` is `None` and the ABI's result slot is
/// left holding whatever the interrupted code had in it - which is the truth,
/// because an interrupt names no result.
#[cfg(mpos_signal_frame)]
pub(super) fn deliver_at_trap(frame: *mut ()) -> bool {
    if frame.is_null() {
        return false;
    }
    // There has to be a *task* to deliver to, and this is not the same question
    // as "is there a frame": the boot code takes traps of its own before the
    // scheduler exists, and its EL0 check runs a program with no task behind it.
    // Reading the current context there asked the table about a reserved slot
    // and took the machine down - measured 2026-11-12, every lane of the
    // aarch64 sweep, `there is no task 255` (§2.13).
    if !crate::sched::in_task() {
        return false;
    }
    // A traced task's signals are its tracer's business, and this door does not
    // serve them: a ptrace stop is a *syscall-exit* shape here - the tracer
    // reads and rewrites the frame the gate built and the report carries a call
    // number - so a stop taken off a trap frame would be a stop the tracer
    // cannot read. Leaving it pending is the safe answer and the honest one: the
    // next syscall the task makes takes the door that has the shape for it.
    //
    // **One signal is not that task's business any more: the fault the tracer
    // has just passed on.** The stop is over - the tracer answered it by naming
    // this signal at `PTRACE_CONT` - and what is left is the delivery Linux
    // performs immediately: the program's own handler runs, at the faulting
    // instruction, whether or not a tracer is watching. Measured on Linux 7.3.4
    // (the fsp2 probe shape B: handler prints and the child reaches its
    // own `_exit` on the *first* resume after the pass-on). Refusing it here left
    // a traced task with a handler neither the handler nor its death - the gap
    // `docs/notes/07-chromium-analysis.md` §4z names.
    //
    // The question is asked of the *signal*, not of the task: `released_fault`
    // names the one number the tracer released, and any other pending signal
    // still takes the refusal above.
    if crate::sched::has_tracer(crate::sched::current()) {
        match crate::sched::released_fault() {
            Some(released) if crate::sched::deliverable_signal() == Some(released) => {
                // Spent here, before the frame is built: the licence is for
                // **one** delivery, and a second fault must earn its own.
                crate::sched::clear_released_fault();
            }
            _ => return false,
        }
    }
    let mut regs = [0u64; crate::hal::ABI_REG_COUNT];
    // This call's own return-address slot, guarded across the steps below: the
    // crash's slot is zero and a `call` pushes a constant, so whatever zeroes it
    // runs after this frame was entered. A change names the step that wrote it,
    // which is a finer reading than the `#PF` can give (`docs/notes/` §8.0.20).
    #[cfg(target_arch = "x86_64")]
    let (ra_slot, ra_before) = {
        let rbp: usize;
        // SAFETY: a register read; the target builds with frame pointers.
        unsafe { core::arch::asm!("mov {}, rbp", out(reg) rbp) };
        let slot = rbp + 8;
        (slot, unsafe { *(slot as *const usize) })
    };
    #[cfg(target_arch = "x86_64")]
    let ra_changed = |phase: &str| {
        let now = unsafe { *(ra_slot as *const usize) };
        if now != ra_before {
            crate::hal::kernel::print_line(format_args!(
                "mpos: deliver_at_trap ra slot {ra_slot:#x} changed at {phase}: \
                 {ra_before:#x} -> {now:#x}\n"
            ));
        }
    };
    #[cfg(not(target_arch = "x86_64"))]
    let ra_changed = |_phase: &str| {};
    // SAFETY: the caller hands the machine's own trap frame for this task.
    if !unsafe { crate::hal::capture_trap_regs(frame, crate::sched::current_tls(), &mut regs) } {
        return false;
    }
    ra_changed("after capture");
    // The interrupted *program's* stack pointer, which is a trap-frame read and
    // not `hal::user_sp` - that one reads the gate's frame, and on a machine
    // whose trap entry pushes its own block the two objects do not line up.
    let interrupted_sp = unsafe { crate::hal::trap_sp(frame) } as usize;
    // Recorded before the pending check below: the buffer is on the stack for
    // every ring-3 tick, signal or not, and a kernel jump to zero has twice been
    // found at this frame's depth. The ring-0 `#PF` report reads the range back
    // and says whether the fault's own `rsp` is inside it (`docs/notes/`
    // §8.0.20).
    crate::sched::delivery::note(regs.as_ptr() as usize, regs.len(), interrupted_sp);
    let Some((sig, info)) = crate::sched::take_deliverable_siginfo() else {
        return false;
    };
    ra_changed("after take_deliverable_siginfo");
    let action = crate::sched::current_disposition(sig);
    // Which signal arrived here, on which task, and where the program was: a
    // trap-door delivery is the door a *fault* takes, and the answer this kernel
    // hands back for the interrupted instruction is where a difference from
    // Linux would show.
    #[cfg(target_os = "none")]
    {
        static TTRAP: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
        if TTRAP.fetch_add(1, core::sync::atomic::Ordering::Relaxed) < 8 {
            crate::hal::kernel::print_line(format_args!(
                "mpos: trap sig={sig} task={} handler={} sp={:#x}\n",
                crate::sched::current().0,
                crate::sched::current_disposition(sig).is_handler(),
                unsafe { crate::hal::trap_sp(frame) }
            ));
        }
    }
    if action.is_ignore() {
        return false;
    }
    if action.is_default() {
        match crate::sched::signal::default_action(sig) {
            crate::sched::signal::DefaultAction::Terminate => {
                crate::sched::die_of_fatal_signal(sig);
            }
            // Nothing to hand over and nothing to change: the signal is spent.
            crate::sched::signal::DefaultAction::Ignore => return false,
            crate::sched::signal::DefaultAction::Continue => return false,
            // A stop from a trap is legal - the frame is the task's whole
            // context - and the park puts it back where it was.
            crate::sched::signal::DefaultAction::Stop => {
                crate::sched::group_stop(&mut regs, sig);
                apply_frame(frame, &regs);
                return false;
            }
        }
    }
    // `interrupted_sp` was read and recorded with the capture above, before the
    // pending check could return - the buffer is the report's question either
    // way, and a second read of the frame here would be a second answer.
    ra_changed("before build_frame_at");
    if !build_frame_at(
        frame,
        &regs,
        interrupted_sp,
        sig,
        &action,
        &info,
        None,
        true,
    ) {
        crate::sched::die_of_fatal_signal(sig);
    }
    // The machine's tick stub reports a frame that changed under it as
    // corruption. This is the one door that changes it on purpose, so the two
    // words it wrote are recorded here and the stub stays quiet about exactly
    // them (`docs/notes/` §8.0.20).
    // SAFETY: `frame` is the trap frame this call was handed.
    unsafe {
        crate::sched::delivery::note_planted(
            crate::hal::trap_ip(frame) as usize,
            crate::hal::trap_sp(frame) as usize,
        );
    }
    ra_changed("after build_frame_at");
    true
}

/// `rt_sigreturn` — the trampoline's call, and the only way out of a handler.
///
/// Where the frame starts depends on the trampoline, and that is the machine's
/// (`SignalFrame::frame_at`): x86_64's `__restore_rt` is entered by the
/// handler's `ret`, so the restorer word sits at `rsp` and the frame is eight
/// bytes below it; aarch64's restorer is reached through `x30` and pushed
/// nothing, so the frame *is* what `sp` points at. Reading that frame back and
/// restoring the registers it saved is the machine's too; the mask it puts back
/// is the scheduler's.
#[cfg(mpos_signal_frame)]
pub(super) fn handle_rt_sigreturn(regs_ptr: *mut ()) -> isize {
    // A null frame is a call the kernel made on its own behalf: there is no
    // stack pointer to find a frame at.
    let Some(ctx) = (unsafe { crate::hal::user_context(regs_ptr, 0) }) else {
        return err::EFAULT;
    };
    let frame = crate::hal::signal_frame_at(ctx.sp());
    let mut bytes = [0u8; crate::hal::SIGNAL_FRAME_BYTES];
    if !crate::sched::read_user(frame, &mut bytes) {
        return err::EFAULT;
    }
    // Seeded from the running task's own register file, so the slots the frame
    // does not carry - the thread pointer above all - come back unchanged.
    let mut regs = capture_frame(regs_ptr, 0);
    // SAFETY: as `build_frame`'s, for the `rt_sigreturn` trap's own frame.
    let out = unsafe { crate::hal::exit_signal_frame(&bytes, &mut regs, regs_ptr) };
    // The floating-point image, on the machine that keeps it in the task's
    // record instead of the trap frame. It has to be applied here rather than by
    // the machine, because only the scheduler may write that record.
    #[cfg(mpos_fpu_trap)]
    if let Some(fpu) = out.fpu {
        crate::sched::set_signal_fpu(&fpu);
    }
    // The other machine has already put it where its trap's own exit will load
    // it, and answers nothing to apply: a `Some` here would be a frame this
    // layer was told to restore and did not.
    #[cfg(not(mpos_fpu_trap))]
    debug_assert!(
        out.fpu.is_none(),
        "a machine that writes its trap frame has no image to hand back"
    );
    // The frame's saved mask is the wire's `sigset_t` - a libc reads it as one -
    // so it comes back through the same conversion the install went out
    // through.
    crate::sched::set_current_blocked(crate::sched::signal::from_wire(out.blocked_wire));
    // The answer is the interrupted call's own value, which the restored file
    // carries in `rax`: the gate writes it into the result slot and `sysretq`
    // resumes the interrupted instruction with it.
    apply_frame(regs_ptr, &regs) as isize
}

/// Terminate the current process.
pub(super) fn handle_exit(args: [usize; ARG_COUNT]) -> isize {
    crate::sched::exit(args[0] as isize);
}

/// Terminate the current *process*: every thread of it, not just the caller.
///
/// This is the call a libc makes when the program ends - returning from
/// `main`, calling `exit`, dying of a signal - and Linux ends the whole thread
/// group with it. A thread that means only to end *itself* calls `exit(2)`
/// (or returns into `pthread_exit`), which leaves its siblings running.
pub(super) fn handle_exit_group(args: [usize; ARG_COUNT]) -> isize {
    crate::sched::exit_group(args[0] as isize);
}

/// Yield the CPU to the scheduler.
pub(super) fn handle_yield() -> isize {
    crate::sched::yield_now();
    0
}

/// Get the current process ID.
pub(super) fn handle_getpid() -> isize {
    // The *group's* id: a process has one pid however many threads it runs.
    // `gettid` is the call that answers a thread's own. The number is the
    // caller's namespace's, and the leader is a member of it by construction (a
    // thread is in its process's namespaces), so the fallback is unreachable -
    // it is here so a machine that somehow disagreed would answer a number
    // rather than stop.
    let tgid = crate::sched::current_tgid();
    crate::sched::pid_number_of(tgid).unwrap_or_else(crate::sched::current_pid_number) as isize
}

/// `gettid()` - the calling *thread*'s own id.
///
/// This used to be an alias for `getpid`, which was harmless while every
/// process was one thread and became wrong the moment threads existed: a
/// thread that asks its own id must not be told the process's.
pub(super) fn handle_gettid() -> isize {
    // The thread's *own* number, in the namespace it stands in - a thread's tid
    // is namespaced exactly as a process's pid is.
    crate::sched::current_pid_number() as isize
}

/// The task a caller's `pid` names, **in the caller's own namespace**.
///
/// Every call that takes a pid goes through this instead of building a `TaskId`
/// from the number, and that is the half of the feature that keeps a namespace
/// from being a footgun: a pid here *is* a task-table slot, a namespace gives
/// that slot a different number, so a number the caller wrote has to be read in
/// the namespace the caller is standing in. Without it, a program whose
/// `getpid()` answered 1 inside a namespace and which then called
/// `kill(getpid(), sig)` - which is what a program does with its own pid - would
/// reach the machine's slot 1, the boot's init.
///
/// `None` is "names nothing here", which every caller turns into its own refusal
/// (`ESRCH`, or `ECHILD` for `wait`). It also replaces the old
/// `pid >= MAX_TASKS` bounds: those were the *init* namespace's way of saying
/// "no such task", and a namespace's numbers are its own, so the table lookup
/// is the only honest bound.
pub(crate) fn pid_task(pid: isize) -> Option<TaskId> {
    crate::sched::resolve_pid(pid as i64)
}

/// A `wait` selector: the live task a number names, or the death record whose
/// number it is - the record is the witness when the table no longer holds the
/// slot (`sched::retired_slot_for_number`).
pub(crate) fn wait_pid_task(pid: isize) -> Option<TaskId> {
    // The live lookup first: a zombie's slot stays in the table until its
    // record is taken, so it answers for the shape a wait usually sees. The
    // record is the fallback for a slot the table has already let go while its
    // death is still owed - the number must never be answered with the slot
    // (`docs/notes/` §8.0.58).
    pid_task(pid).or_else(|| crate::sched::retired_slot_for_number(pid as i64))
}

// `prctl(option, ...)` - the miscellaneous process-control call.
//
// `PR_SET_NAME` and `PR_GET_NAME` (15/16) are the ones userland actually
// exercises here - `mdev` names itself so `ps` shows a tidy label, and a
// `ps` is not built yet. The options that would touch privileges, dump
// core flags or endianness touch things this kernel does not model, so
// they are accepted and dropped: a caller checking the exit status wants
// success, and one reading a value gets zero.
//
// `prctl` lives in `abi`: the option table is argument shaping, and that is
// the half the host tests read.

/// `set_tid_address(tidptr)` - name where this thread's exit is announced.
///
/// It answers the caller's tid, and remembers the address: a thread that
/// leaves writes zero there and wakes whoever waits on it
/// (`CLONE_CHILD_CLEARTID` and `set_tid_address` are the same promise made two
/// ways, which is why a libc uses one for the threads it creates and the other
/// for the thread it started as).
/// `rseq(area, len, flags, sig)` - a thread's restartable-sequence registration.
///
/// The measured shape, the one promise this kernel keeps (a tick that lands
/// inside an armed span does not preempt the task) and the named divergences
/// live in `crate::sched::rseq`; the handler is the argument door only.
pub(super) fn handle_rseq(args: [usize; ARG_COUNT]) -> isize {
    crate::sched::rseq::syscall(args[0], args[1], args[2], args[3])
}

pub(super) fn handle_set_tid_address(args: [usize; ARG_COUNT]) -> isize {
    if args[0] != 0 {
        // The exit writer that zeroes this word runs with the task table
        // borrowed, so the page must be resident before that - and here is the
        // last point where a fault may sleep and may read the file behind a
        // mapping (`docs/notes/` §3.126). A pointer the caller cannot write is
        // accepted all the same, as Linux accepts it; the exit write is then
        // refused instead of faulting in ring 0.
        crate::sched::prefault_clear_tid(args[0], true);
        crate::sched::set_clear_tid(args[0]);
    }
    // The thread's **number**, which is what `gettid` answers and what
    // `set_tid_address` is documented to return - a slot here would name a
    // scheduler table row (`docs/notes/` §6.121).
    crate::sched::current_pid_number() as isize
}

/// Which kind of child a `wait4`/`waitid` option word lets the caller be
/// answered about.
///
/// `clone`'s low byte is the signal a child is born to report, and the two
/// `__W*` bits pick which of the two kinds the caller may hear
/// (`sched::ChildKind`). One function for both doors, because the bits mean the
/// same thing in both words and two decodings could drift.
///
/// `__WALL` wins when both are set: measured rather than assumed
/// (`docs/notes/probes/probe_wclone.c` F1, a `__WALL|__WCLONE` wait on a `SIGCHLD`
/// child answered with that child, which `__WCLONE` alone answers `ECHILD`
/// for).
fn wait_child_kind(options: usize) -> crate::sched::ChildKind {
    use crate::sched::ChildKind;
    if options & abi::__WALL != 0 {
        ChildKind::Either
    } else if options & abi::__WCLONE != 0 {
        ChildKind::Clone
    } else {
        ChildKind::NonClone
    }
}

/// `wait4(pid, status, options)` — collect a child's exit.
///
/// Linux's contract, which this follows: the *return value* is the pid of the
/// child that was collected (or a negative errno), and the exit is described by
/// the word written through `status`. That split is what lets a shell tell "a
/// child exited with status 3" from "no child exited yet".
///
/// `status` is encoded the way every libc's `WIFEXITED`/`WEXITSTATUS` read it: a
/// normal exit puts its low byte in bits 15:8, and a death by signal puts the
/// signal number in bits 6:0. A `status` of 0 is legal and means "not
/// interested", which is what init passes when it only wants children reaped.
///
/// Which child is named follows the man page:
/// * `pid > 0` - that child;
/// * `pid == 0` - any child in the caller's process group; mpos has no process
///   groups, so this widens to "any child", as does `pid == -1`;
/// * any other negative pid - the same, since the group it names does not exist.
///
/// `WNOHANG` is honoured as Linux defines it: a child that has not exited yet is
/// answered with 0, not an error, and only a caller with no child at all gets
/// `ECHILD`.
///
/// What there is to report is wider than "it died". A child that was traced and
/// stopped, or that stopped on a `SIGSTOP` the caller asked to hear about with
/// `WUNTRACED`, is also an answer - and for a tracer that is the *usual* answer,
/// since a traced child spends most of its life stopped.
///
/// `__WCLONE` and `__WALL` are read, not waved through: they name which *kind*
/// of child the caller may be answered about (`sched::ChildKind`), and a child
/// of the other kind is `ECHILD` here - not "nothing yet" - exactly as Linux
/// answers (measured, `docs/notes/probes/probe_wclone.c`: B1-B3 for the non-blocking
/// shapes, G1-G3 for the blocking ones, D for the mixed set where the default
/// wait must return the `SIGCHLD` child and then say there is nobody left while
/// a clone child is still alive). `__WALL` wins when both bits are set (`F1`).
pub(super) fn handle_wait(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    // `pid` and `options` are `int`s in Linux's own signature
    // (`SYSCALL_DEFINE4(wait4, pid_t, upid, int __user *, stat_addr, int,
    // options, ...)`), so the library half of the register is not part of the
    // argument. It matters: `__WCLONE` is bit 31, a C caller passes it as a
    // negative `int`, and a compiler sign-extends that into the 64-bit register
    // - read whole, the word carries bits Linux never defined, and the same
    // `waitid` call is `EINVAL` here and a narrowing there (measured by the pin
    // itself: `t-waitid`'s `__WCLONE` claims were the first thing to notice).
    let (pid, status, options) = (args[0] as i32 as isize, args[1], args[2] as u32 as usize);
    // `wait4`'s fourth argument is where the child's `struct rusage` goes. It is
    // read here and threaded to every answer a **report** produces - a death, a
    // stop and a resume alike - because Linux fills it for all three; the
    // "nothing yet" zero and the refusals leave it alone. See `write_wait_rusage`.
    let rusage = args[3];
    let me = crate::sched::current();
    let no_hang = options & abi::WNOHANG != 0;
    // `WUNTRACED` is what a *parent* needs to hear about a stop; a *tracer* does
    // not, because a stop of its tracee is its business whether it asked or not.
    // That distinction lives in the event scan, which reports a stop that is
    // `traced` unconditionally - so what is passed here is only the parent's
    // half of the question.
    let stops = options & abi::WUNTRACED != 0;
    let continues = options & abi::WCONTINUED != 0;
    // Which kind of child this word lets the caller hear (`wait_child_kind`).
    let kind = wait_child_kind(options);

    // Every child: the pid == -1 form, and every other group form this kernel
    // cannot tell apart for lack of process groups.
    if pid <= 0 {
        // A caller with no children at all has nothing to wait for: Linux
        // answers ECHILD, and blocking here would sleep forever - OpenRC
        // parks exactly that way after its last helper exits.
        let collected: Option<crate::sched::WaitEvent> = if no_hang {
            crate::sched::poll_any_child_event(me, kind, stops, continues)
        } else if crate::sched::has_children(me, kind) {
            match crate::sched::wait_any_child_event(me, kind, stops, continues) {
                crate::sched::WaitPark::Event(event) => Some(event),
                crate::sched::WaitPark::NoChild => None,
                crate::sched::WaitPark::Interrupted => return err::EINTR,
            }
        } else {
            None
        };
        if let Some(event) = collected {
            return finish_wait_event(event, status, rusage, from_user);
        }
        // Nothing to report: an error only when there is nobody left to
        // wait for, and otherwise the "none yet" zero.
        if no_hang && crate::sched::has_children(me, kind) {
            return 0;
        }
        return err::ECHILD;
    }

    // A named child, resolved in the caller's namespace: a number that names
    // nothing there is nobody to wait for, which is `ECHILD` and not a wrong
    // task. The old `MAX_TASKS` bound went with the translation - it was the
    // init namespace's spelling of "no such task" (see `pid_task`).
    let Some(id) = wait_pid_task(pid) else {
        return err::ECHILD;
    };
    // The kind is the option word's, not the selector's: naming the child does
    // not make a "clone" child one a wait without `__WCLONE` may be answered
    // about, and the answer is `ECHILD` rather than a park (measured:
    // `docs/notes/probes/probe_wclone.c` B2/B3). Asked before anything below, because
    // a record is read without a scan and would otherwise be handed over.
    if !crate::sched::child_visible_to(id, kind) {
        return err::ECHILD;
    }

    // A stop first, then a death: a tracee that stopped on its way to exiting
    // has news of both, and the stop is the earlier news and the one that
    // gates everything after it.
    if let Some(event) = crate::sched::take_child_event(id, kind, stops, continues) {
        return finish_wait_event(event, status, rusage, from_user);
    }
    // A code already on file means the child is a zombie: it is collected now,
    // blocking or not. Tracer-owned records stay with the tracer: this caller
    // collecting through a tracer's corpse is the double-report that hung
    // strace.
    if let Some(retired) = crate::sched::take_retired_current(id) {
        return finish_wait(
            id,
            &retired.numbers,
            retired.code,
            retired.dumped,
            (retired.utime, retired.stime),
            retired.maxrss,
            (retired.nvcsw, retired.nivcsw),
            retired.minflt,
            status,
            rusage,
            from_user,
        );
    }
    if !crate::sched::is_child(id, me, kind) {
        return err::ECHILD;
    }
    // The record was looked for one look ago, and a child on another core can
    // die in between: it is a child (the slot still holds it, exited) yet its
    // record landed after that look. `WNOHANG` must report a child that has
    // already exited, so the record is looked for again before the zero is
    // answered - a *second* look is not a wider window, it is the same window
    // asked from the other side, and the pair cannot both miss: whichever
    // order the death falls in, one of the two looks sees it. Only the
    // non-blocking arm needs this; the parking arm re-tests `exit_code` in its
    // own predicate, under the table the park uses.
    if no_hang {
        if let Some(retired) = crate::sched::take_retired_current(id) {
            return finish_wait(
                id,
                &retired.numbers,
                retired.code,
                retired.dumped,
                (retired.utime, retired.stime),
                retired.maxrss,
                (retired.nvcsw, retired.nivcsw),
                retired.minflt,
                status,
                rusage,
                from_user,
            );
        }
        return 0;
    }

    match crate::sched::block_until_child_event(id, kind, stops, continues) {
        crate::sched::WaitPark::Event(event) => finish_wait_event(event, status, rusage, from_user),
        crate::sched::WaitPark::Interrupted => err::EINTR,
        crate::sched::WaitPark::NoChild => err::ECHILD,
    }
}

/// The three shapes a successful `wait` returns, each encoded into `*status` the
/// way its `W`-macro decodes it: a death, a stop, or a resume.
///
/// All three also fill the caller's `struct rusage` when it asked for one - the
/// event carries the child's CPU for exactly that (`WaitEvent`'s own note).
fn finish_wait_event(
    event: crate::sched::WaitEvent,
    status: usize,
    rusage: usize,
    from_user: bool,
) -> isize {
    match event {
        crate::sched::WaitEvent::Exited {
            id,
            code,
            numbers,
            dumped,
            utime,
            stime,
            nvcsw,
            nivcsw,
            maxrss,
            minflt,
            ..
        } => finish_wait(
            id,
            &numbers,
            code,
            dumped,
            (utime, stime),
            maxrss,
            (nvcsw, nivcsw),
            minflt,
            status,
            rusage,
            from_user,
        ),
        // `traced` is `waitid`'s question, not this door's: the status word
        // `WSTOPSIG`/`WIFSTOPPED` read says "stopped" either way, and a traced
        // stop's `PTRACE_EVENT_*` is what carries the rest.
        crate::sched::WaitEvent::Stopped {
            id,
            signal,
            event,
            utime,
            stime,
            ..
        } => write_wait_status(
            id,
            &[],
            abi::stop_status(signal, event),
            (utime, stime),
            crate::sched::maxrss_of(id).unwrap_or(0),
            crate::sched::switches_of(id).unwrap_or((0, 0)),
            crate::sched::minflt_of(id).unwrap_or(0),
            status,
            rusage,
            from_user,
        ),
        crate::sched::WaitEvent::Continued { id, utime, stime } => write_wait_status(
            id,
            &[],
            abi::CONTINUED_STATUS,
            (utime, stime),
            crate::sched::maxrss_of(id).unwrap_or(0),
            crate::sched::switches_of(id).unwrap_or((0, 0)),
            crate::sched::minflt_of(id).unwrap_or(0),
            status,
            rusage,
            from_user,
        ),
    }
}

// The arguments are the ABI's own: each one is a field of the struct this
// call copies in or out, and a bundling type would be a private dialect where
// the uapi has a flat list (AGENTS.md §3, "No private dialects").
#[allow(clippy::too_many_arguments)]
/// Encode an already-formed status word and answer the child's pid. The
/// counterpart of [`finish_wait`] for the two events that are not a death.
fn write_wait_status(
    id: TaskId,
    numbers: &[(u64, u32)],
    word: i32,
    cpu: (u64, u64),
    maxrss_kb: u64,
    switches: (u64, u64),
    faults: u64,
    status: usize,
    rusage: usize,
    from_user: bool,
) -> isize {
    if status != 0 {
        if !buffer_ok(status, 4, true, from_user) {
            return err::EFAULT;
        }
        unsafe { (status as *mut i32).write_unaligned(word) };
    }
    match write_wait_rusage(rusage, cpu, maxrss_kb, switches, (faults, 0), from_user) {
        Some(e) => e,
        None => pid_answer(id, numbers),
    }
}

/// The number a **process door** answers with: the child's pid in the
/// **caller's** namespace.
///
/// One helper for every door that hands a number back - `fork`/`vfork`'s and
/// `clone`/`clone3`'s return value, `wait4`'s return value and `waitid`'s
/// `si_pid` - because they are one question, and because a caller uses the
/// number one of them gave it in another: `kill(fork())` must work, and
/// `wait` must report what `fork` answered.
fn pid_answer(id: TaskId, numbers: &[(u64, u32)]) -> isize {
    // A death answers off its **record**: by the time a `wait` reads it the
    // slot is reaped and `pid_number_of` has nothing left to ask, so the record
    // carries the numbers per namespace level (`crate::sched::Retired::numbers`)
    // and this picks the level the caller stands at. Measured on a current host
    // inside a fresh pid namespace (`docs/notes/probes/probe_pid_numbers.c`): `fork`
    // answers `2`, `wait4(-1)` reports `2`, and a `CLONE_NEWPID` child reads
    // `1` to itself while the parent's `wait` reports the parent's number.
    let reader = crate::sched::current_pid_ns_id();
    if let Some((_, number)) = numbers.iter().find(|(ns, _)| *ns == reader) {
        return *number as isize;
    }
    // A stop or a resume names a child that is still in the table, and a record
    // made before the chains were kept carries none: both ask the live task,
    // which is the number every pid door answered before records carried it.
    crate::sched::pid_number_of(id).map_or(id.0 as isize, |n| n as isize)
}

// The arguments are the ABI's own: each one is a field of the struct this
// call copies in or out, and a bundling type would be a private dialect where
// the uapi has a flat list (AGENTS.md §3, "No private dialects").
#[allow(clippy::too_many_arguments)]
/// The two outputs of a successful `wait`: the child's pid as the return value,
/// and the exit encoded into `*status`. A null `status` is "not interested" and
/// writes nothing, which is what the man page says.
///
/// `dumped` is the death's core-dump classification, taken off the record with
/// the code: the `WCOREDUMP` bit is the same `CLD_DUMPED` fact `waitid` writes
/// into `si_code`, so one death cannot read two ways.
///
/// `cpu` is the dead group's own-plus-children tick pair, off the record for the
/// same reason. `rusage` goes after `*status`, which is the order Linux's own
/// wrapper uses (`copy_to_user` runs once the child is reported, after the wait
/// wrote the status) - so a caller that hands an unwritable `rusage` pointer is
/// answered `EFAULT` with its status word already written and the child already
/// collected. Measured, `docs/notes/probes/probe_wait4_rusage.c` scenario N.
fn finish_wait(
    id: TaskId,
    numbers: &[(u64, u32)],
    code: isize,
    dumped: bool,
    cpu: (u64, u64),
    maxrss_kb: u64,
    switches: (u64, u64),
    faults: u64,
    status: usize,
    rusage: usize,
    from_user: bool,
) -> isize {
    if status != 0 {
        if !buffer_ok(status, 4, true, from_user) {
            return err::EFAULT;
        }
        // The W-exit-status encoding is the ABI the libc's macros decode;
        // it is spelled in `abi`, tested on the host.
        unsafe { (status as *mut i32).write_unaligned(abi::wait_status(code, dumped)) };
    }
    match write_wait_rusage(rusage, cpu, maxrss_kb, switches, (faults, 0), from_user) {
        Some(e) => e,
        None => pid_answer(id, numbers),
    }
}

/// Fill the caller's `struct rusage` for a child a `wait` just reported, or
/// answer `None` when there is nothing to do.
///
/// A null pointer is "not interested" on both wait doors - the shape rustix's
/// `waitpid` passes - and writes nothing. Otherwise the child's own-plus-
/// children CPU goes into the two opening `timeval`s; see [`write_rusage`].
///
/// Only a *report* fills it. Linux's `wait4` copies the struct when the wait
/// returned a pid and `waitid` when it reported an event, so the `WNOHANG`
/// "nothing yet" zero and `ECHILD` leave the caller's bytes alone (measured,
/// `docs/notes/probes/probe_wait4_rusage.c` scenarios J, K, L and M, Linux 7.2.9: all
/// four leave a 0xAA-filled struct untouched). A death's peak comes off the
/// record (`RUSAGE_BOTH`, own MAX reaped children); a stop or resume asks the
/// still-live task through `maxrss_of`.
fn write_wait_rusage(
    ptr: usize,
    cpu: (u64, u64),
    maxrss_kb: u64,
    switches: (u64, u64),
    faults: (u64, u64),
    from_user: bool,
) -> Option<isize> {
    if ptr == 0 {
        return None;
    }
    write_rusage(ptr, cpu.0, cpu.1, maxrss_kb, switches, faults, from_user)
}

/// Write `struct rusage` from a pair of internal clock ticks: the two opening
/// `struct timeval`s (`ru_utime` then `ru_stime`) over an otherwise zeroed
/// struct.
///
/// Both wait doors and `getrusage` call this, because seconds-and-microseconds
/// off a tick count is one derivation and not three. The two opening
/// `timeval`s carry the CPU; `ru_maxrss` (offset 32) carries the resident-set
/// high water in KB; `ru_nvcsw`/`ru_nivcsw` carry the context switches at
/// their Linux offsets (128 and 136 of the 144-byte record). Those three the
/// kernel does count - a task that blocks and a task that is preempted are two
/// different facts a program asks about by name, and a peak is a fact about
/// the past that no current count can answer (§6.113). The remaining
/// byte/page counters stay zero: this kernel measures CPU, switches and the
/// resident peak and nothing else, so an honest zero rather than a plausible
/// number.
///
/// `None` when the struct was written, or the errno to answer with when the
/// pointer is not writeable. A failed check leaves the caller's bytes alone; the
/// zeroing happens after it.
fn write_rusage(
    usage: usize,
    utime: u64,
    stime: u64,
    maxrss_kb: u64,
    switches: (u64, u64),
    faults: (u64, u64),
    from_user: bool,
) -> Option<isize> {
    const RUSAGE_BYTES: usize = 144; // 2 timevals + 14 longs
    let hz = crate::hal::TICK_HZ as u64;
    // The record is built in wire form first and then copied out, because the
    // copy is Linux's `copy_to_user`: a *range* copy that writes the pages it
    // can and answers `EFAULT` for the one it cannot. A record that straddles
    // into an unmapped page therefore leaves its mapped head written
    // (measured, `docs/notes/probes/probe_waitid_record.c` scenario AH, Linux 7.2.9),
    // where a check-then-write would refuse the whole thing and write nothing.
    let mut wire = [0u8; RUSAGE_BYTES];
    let secs = (utime / hz) as i64;
    let usecs = ((utime % hz) * 1_000_000 / hz) as i64;
    wire[0..8].copy_from_slice(&secs.to_le_bytes()); // ru_utime.tv_sec
    wire[8..16].copy_from_slice(&usecs.to_le_bytes()); // ru_utime.tv_usec
    let secs = (stime / hz) as i64;
    let usecs = ((stime % hz) * 1_000_000 / hz) as i64;
    wire[16..24].copy_from_slice(&secs.to_le_bytes()); // ru_stime.tv_sec
    wire[24..32].copy_from_slice(&usecs.to_le_bytes()); // ru_stime.tv_usec
    // `ru_maxrss` is the long at 32, in KB. Linux's high water does not fall
    // on `munmap` even where `/proc`'s `VmHWM` dips (the t.c probe), and a `wait` reports the child's own peak MAX its reaped
    // children's (the r.c probe, `u.c`) - both of which the
    // snapshot/record hands us already folded.
    wire[32..40].copy_from_slice(&maxrss_kb.to_le_bytes()); // ru_maxrss
    // The fault pair sits between `ru_maxrss` and the switch pair: Linux's
    // `struct rusage` puts `ru_minflt` at 64 and `ru_majflt` at 72 - two of the
    // ten counters this kernel used to leave zero (the o.c probe reads both
    // offsets back). Both are real counters now: `majflt` is charged by
    // `finish_adopt` from the `Fill` the mapped object answered, so a page the
    // block cache had to load is a major fault and one it held is minor
    // (`docs/BUGS.md` BUG-005).
    wire[64..72].copy_from_slice(&faults.0.to_le_bytes()); // ru_minflt
    wire[72..80].copy_from_slice(&faults.1.to_le_bytes()); // ru_majflt
    // Linux's `struct rusage` puts the two switch counters last:
    // `ru_nvcsw` at 128 and `ru_nivcsw` at 136, after ten counters this
    // kernel does not measure (the page-fault pair, block I/O, IPC).
    // They are written rather than skipped so the record's layout is the ABI's
    // and not this kernel's convenience: a caller reading `ru_nvcsw` asks a
    // question the kernel can answer, and zero would be the wrong one in a
    // busy program (measured on Linux 7.2.14: 200 sleeps give `+200`).
    wire[128..136].copy_from_slice(&switches.0.to_le_bytes()); // ru_nvcsw
    wire[136..144].copy_from_slice(&switches.1.to_le_bytes()); // ru_nivcsw

    // `write_user` is that range copy: page by page, refusing a page it cannot
    // have after writing the ones before it. The host build has no page tables
    // and no user walk, so the tests' own memory is written directly - the same
    // split `buffer_ok` makes, for the same reason.
    let written = if from_user {
        crate::sched::write_user(usage, &wire)
    } else {
        unsafe {
            core::ptr::copy_nonoverlapping(wire.as_ptr(), usage as *mut u8, RUSAGE_BYTES);
        }
        true
    };
    if written { None } else { Some(err::EFAULT) }
}

// ---------------------------------------------------------------------------
// ptrace(2): the tracer's half
// ---------------------------------------------------------------------------

/// The tracee's user register file, in the ABI's field order, as the gate's
/// frame will restore it.
///
/// The file itself is the machine's to read, and this asks for it through
/// `hal`, which is the only layer that knows which slot of the gate frame
/// holds which register.
///
/// `result` is passed in rather than read: it is the value the ABI's result
/// slot must *show* at the stop being taken. At a syscall exit that is the
/// call's return value, which the gate has not written into the frame yet; at
/// an entry it is whatever the machine answers for that moment
/// ([`crate::hal::syscall_entry_result_slot`]) - the call's number on x86_64,
/// where `syscall` left it in `rax`, and the first argument on aarch64, where
/// the number is in `x8` and the slot was never the number's to begin with.
/// The caller is the only one that knows which of those it is holding.
///
/// The file is written into a zeroed buffer, so the slots the machine leaves
/// alone - the segment registers long mode ignores, and the user GS base this
/// kernel never sets - read as the zero the CPU would ignore anyway.
fn capture_frame(regs_ptr: *mut (), result: usize) -> AbiRegs {
    let mut regs = [0u64; crate::hal::ABI_REG_COUNT];
    // SAFETY: the caller hands the gate's own frame for this task, which is the
    // contract `hal::capture_user_regs` documents.
    unsafe {
        crate::hal::capture_user_regs(regs_ptr, result, crate::sched::current_tls(), &mut regs);
    }
    regs
}

/// Write a register file back into the gate's frame and answer the value the
/// gate should return to ring 3.
///
/// The inverse of [`capture_frame`], and likewise the machine's to perform:
/// `hal`'s `restore_user_regs` puts each slot where its own frame needs it - on
/// x86_64 that means `rcx`/`r11`, which is where `sysretq` takes the return
/// address and the flags from - and answers the ABI's `rax`. That value is
/// *returned* rather than written into the frame, and that is not a shortcut:
/// the gate stores the dispatch's result into the `rax` slot after this
/// function's caller returns, so the only way a tracer's `PTRACE_SETREGS` can
/// change what the tracee sees there is for the new value to *be* the result.
///
/// The thread pointer comes back separately, because installing it is the
/// scheduler's and not the machine's - and because not every machine's register
/// file *has* one. It is seeded with the value the task is running with, so a
/// machine that has no such slot leaves it alone rather than answering with a
/// zero the caller invented; x86_64's frame carries `fs_base` and overwrites it
/// either way. Measured: with a zero seed, the first signal handler delivered on
/// aarch64 left the task's `TPIDR_EL0` at 0 and the very next `println!` faulted
/// reading musl's `errno` at `0x58` - NULL plus the offset the libc keeps it at.
fn apply_frame(regs_ptr: *mut (), regs: &AbiRegs) -> usize {
    let mut tls = crate::sched::current_tls();
    // SAFETY: as [`capture_frame`].
    let rax = unsafe { crate::hal::restore_user_regs(regs_ptr, regs, &mut tls) };
    if crate::sched::current_tls() != tls {
        crate::sched::set_current_tls(tls);
    }
    rax as usize
}

/// The call's number *after* a tracer has seen the frame, written back into the
/// frame the gate reads.
///
/// The write-back is the whole of making a redirect stick. On x86_64
/// `restore_user_regs` does not carry `orig_rax` - the number and the result
/// share `rax`, and the result is the gate's to write after the handler - so a
/// number a tracer wrote into the register file would be dropped here, before
/// the gate ever saw it. On aarch64 `restore_user_regs` already carried `x8`,
/// and this writes the same value a second time rather than a different one.
fn number_after_stop(regs_ptr: *mut (), regs: &AbiRegs) -> u64 {
    let nr = regs[abi::uregs::NUMBER];
    // SAFETY: the same gate frame `capture_frame` was handed.
    unsafe { crate::hal::set_syscall_number(regs_ptr, nr) };
    nr
}

/// The tracee's half of a syscall-entry stop: show the tracer the call before it
/// is made, and answer the number and the arguments the tracee will actually
/// make it with.
///
/// Re-reading both rather than returning what was handed in is the point of the
/// exercise: a tracer that rewrote `rdi` - or the number - at the stop meant to
/// change the call, and a kernel that then made the call with the old value
/// would be ignoring it. Redirecting the number is what a syscall-table sandbox
/// is built from, and Linux honours it at this stop (measured on the developer's
/// 7.2 kernel: a judged `getpid` whose number slot was rewritten to `getppid`
/// answered its parent's pid, and the stop after it read the new number back).
pub(crate) fn syscall_entry_stop(
    regs_ptr: *mut (),
    nr: u64,
    args: [usize; ARG_COUNT],
) -> (u64, [usize; ARG_COUNT]) {
    if !crate::sched::has_tracer(crate::sched::current()) {
        return (nr, args);
    }
    // A null frame is a call the kernel made on its own behalf: no register
    // file exists for a tracer to have rewritten.
    let Some(ctx) = (unsafe { crate::hal::user_context(regs_ptr, 0) }) else {
        return (nr, args);
    };
    let (ip, sp) = (ctx.ip() as u64, ctx.sp() as u64);
    // What the ABI's result slot must read at *this* moment, which is not the
    // number on both machines: see `Gate::syscall_entry_result_slot`. Asking the
    // machine rather than writing `nr` here is what keeps the tracee's first
    // argument - the same slot on aarch64 - from being replaced by the call's
    // number, a substitution the discharge below would then make the call with.
    // SAFETY: the same gate frame `ctx` came from.
    let slot = unsafe { crate::hal::syscall_entry_result_slot(regs_ptr, nr as usize) };
    let mut regs = capture_frame(regs_ptr, slot);
    let wide = args.map(|arg| arg as u64);
    crate::sched::stop_at_syscall(true, &mut regs, nr, &wide, ip, sp);
    apply_frame(regs_ptr, &regs);
    // Both halves of the call are the frame's now, not the ones handed in.
    let nr = number_after_stop(regs_ptr, &regs);
    // SAFETY: the same gate frame `capture_frame` was just handed.
    let args = unsafe { crate::hal::syscall_args(regs_ptr) };
    (nr, args)
}

/// The tracee's half of a seccomp stop: hold the task before a
/// `SECCOMP_RET_TRACE`-selected call is made, and let the tracer see the frame.
///
/// The frame is still the syscall-entry one, so the result slot is what
/// `syscall_entry_stop` leaves there - the call's number, not a result. That is
/// why this asks the machine for the slot rather than writing a zero: a tracer
/// that reads `rax` at a seccomp stop on x86_64 must find the syscall number,
/// exactly as it would at an entry stop.
pub(crate) fn seccomp_trace_stop(regs_ptr: *mut (), nr: u64, message: u64) {
    // A null frame is a call the kernel made on its own behalf, with no
    // register file for a tracer to look at. The call proceeds untraced rather
    // than faulting on the null.
    if regs_ptr.is_null() {
        return;
    }
    // SAFETY: `regs_ptr` is the gate's own frame for this task, which is the
    // contract the callers of the syscall stops already hold.
    let slot = unsafe { crate::hal::syscall_entry_result_slot(regs_ptr, nr as usize) };
    let mut regs = capture_frame(regs_ptr, slot);
    crate::sched::seccomp_trap(&mut regs, message);
    apply_frame(regs_ptr, &regs);
    // A tracer that redirected the call rewrote the number slot, and it has to
    // reach the frame the gate reads next - see [`number_after_stop`] for why
    // the frame does not carry it on its own.
    number_after_stop(regs_ptr, &regs);
}

/// The tracee's half of a syscall-exit stop. The result goes in and comes back,
/// possibly rewritten: at this stop `rax` *is* the result, and a tracer that
/// changed it changed what the tracee sees.
pub(crate) fn syscall_exit_stop(
    regs_ptr: *mut (),
    nr: u64,
    args: [usize; ARG_COUNT],
    ret: isize,
) -> isize {
    if !crate::sched::has_tracer(crate::sched::current()) {
        return ret;
    }
    let Some(ctx) = (unsafe { crate::hal::user_context(regs_ptr, 0) }) else {
        return ret;
    };
    let (ip, sp) = (ctx.ip() as u64, ctx.sp() as u64);
    let mut regs = capture_frame(regs_ptr, ret as usize);
    let wide = args.map(|arg| arg as u64);
    crate::sched::stop_at_syscall(false, &mut regs, nr, &wide, ip, sp);
    let ret = apply_frame(regs_ptr, &regs) as isize;
    // A legacy (no `PTRACE_O_TRACEEXEC`) execve owes a plain `SIGTRAP` **after**
    // this exit stop - Linux's measured order is entry, exit, trap
    // (the probe_legacy.c probe). The debt is independent of
    // whether the exit stop was reported: a `PTRACE_CONT` resume suppresses that
    // stop and not the trap.
    if crate::sched::legacy_exec_trap_owed() {
        let mut trap = capture_frame(regs_ptr, ret as usize);
        crate::sched::legacy_exec_trap(&mut trap);
        apply_frame(regs_ptr, &trap);
    }
    ret
}

/// Read one `struct iovec` - a base and a length - out of the caller's memory.
fn read_iovec(at: usize) -> Option<(usize, usize)> {
    let mut raw = [0u8; 16];
    if !crate::sched::read_user(at, &mut raw) {
        return None;
    }
    Some((
        usize::from_le_bytes(raw[0..8].try_into().unwrap()),
        usize::from_le_bytes(raw[8..16].try_into().unwrap()),
    ))
}

/// `ptrace(request, pid, addr, data)` — one task observing and steering another.
///
/// The request word is the call's whole shape: `pid` is the target, and `addr`
/// and `data` mean whatever that particular request says they mean. What is
/// implemented here is the subset a tracer actually reaches - everything
/// `strace` and a debugger need for syscall tracing, memory reading and register
/// editing - and the requests beyond it answer `EIO`, which is Linux's answer
/// for a request it does not know.
///
/// The tracee does the stopping; this is only the tracer's half, and the two
/// meet in the scheduler. `PTRACE_TRACEME` writes the link from the tracee's own
/// call, `PTRACE_ATTACH` writes it from here and stops the target, and from then
/// on every syscall boundary and every signal in the tracee's life arrives here
/// as a `wait(2)` event.
///
/// Served on both machines, and the gate it used to carry was the stale kind.
/// What the request words name is one protocol (`abi`'s table is the same
/// numbers on both), and the only part that is really the machine's is *which
/// slot of the register file a role lives in* - the result, the instruction
/// pointer, the stack pointer - which `abi::uregs` answers per column
/// (`RESULT`/`IP`/`STACK`). Everything else here reads the target through the
/// scheduler (`trace_regs`, `set_trace_regs`, `read_user_of`), and both machines
/// implement `hal::capture_user_regs`/`restore_user_regs`, so nothing below
/// names a register.
#[allow(clippy::too_many_lines)]
pub(super) fn handle_ptrace(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (request, pid, addr, data) = (args[0], args[1] as isize, args[2], args[3]);
    let me = crate::sched::current();

    if request == abi::PTRACE_TRACEME {
        // The tracee hands *itself* over, and the only tracer it may name is the
        // task that spawned it. A task with no parent - init, or a kernel task
        // that somehow got here - has nobody to hand itself to.
        return match crate::sched::parent_of(me) {
            Some(parent) if crate::sched::set_tracer(me, parent, false) => 0,
            _ => err::EPERM,
        };
    }

    let Some(id) = pid_task(pid) else {
        return err::ESRCH;
    };

    if request == abi::PTRACE_ATTACH {
        // Attaching is the pair of a `TRACEME` and a `SIGSTOP`: the link is
        // written by the tracer rather than offered by the tracee, and the stop
        // that follows is what makes the new tracer's first `wait` return.
        //
        // The permission question comes first, because it is the one Linux asks
        // before it writes anything: `ptrace_may_access`, whose policy is
        // `crate::cred`. A live task that is not this caller's thread group
        // needs a matching uid *and* a dumpable target, unless the caller holds
        // `CAP_SYS_PTRACE` - which root does, so nothing that attached before
        // stops attaching. What the check now honours is the process that made
        // itself non-dumpable with `PR_SET_DUMPABLE(0)`, which is a thing a
        // program on this machine can finally do. A pid that names no live task
        // is still `ESRCH`, and the three-way answer keeps the two errnos
        // apart.
        match crate::sched::may_inspect(id) {
            None => return err::ESRCH,
            Some(false) => return err::EPERM,
            Some(true) => {}
        }
        if !crate::sched::set_tracer(id, me, false) {
            return err::ESRCH;
        }
        crate::sched::send_signal(id, crate::sched::signal::SIGSTOP);
        return 0;
    }

    // `PTRACE_SEIZE` is **not** `ATTACH` spelled differently, and the difference
    // is the whole reason crashpad prefers it. Measured on Linux 7.3.4
    // (the s.c probe): `SEIZE` writes the link **without stopping
    // the tracee** - `waitpid(WNOHANG)` still answers 0 afterwards - and the
    // tracer asks for a stop explicitly with `PTRACE_INTERRUPT`. So there is no
    // `SIGSTOP` here; the stop is the interrupt's job.
    //
    // The options word is this request's `data` (Linux takes `PTRACE_O_*` at
    // seize time, where `ATTACH` takes none and `SETOPTIONS` sets them later);
    // it is stored so a later `INTERRUPT` stop reports the events the tracer
    // asked for. A bit the kernel does not know is **`EIO` here**, not the
    // `EINVAL` `SETOPTIONS` answers - measured (the p.c probe:
    // `SEIZE(child, 0x200)` reads `EIO` 5), which is Linux judging the request
    // word before it looks at the options table. A second `SEIZE` on an
    // already-traced task is `EPERM` on Linux (measured), not a quiet
    // re-attach.
    if request == abi::PTRACE_SEIZE {
        match crate::sched::may_inspect(id) {
            None => return err::ESRCH,
            Some(false) => return err::EPERM,
            Some(true) => {}
        }
        // `SEIZE` on a task that already has a tracer: Linux answers `EPERM`
        // (measured - a second `SEIZE` of the same child reads `EPERM`), and
        // so does a tracee that is the caller itself.
        if crate::sched::tracer_of(id).is_some() || id == me {
            return err::EPERM;
        }
        if data & !abi::PTRACE_OPTIONS_KNOWN != 0 {
            return err::EIO;
        }
        if !crate::sched::set_tracer(id, me, true) {
            return err::ESRCH;
        }
        crate::sched::set_trace_options(id, data);
        return 0;
    }

    // `PTRACE_INTERRUPT` asks a **seized** tracee to stop now. The stop it
    // produces is `SIGTRAP` carrying `PTRACE_EVENT_STOP`, not the `SIGSTOP` an
    // `ATTACH` uses (measured: `WSTOPSIG` 5, `status >> 8 == 0x8005`), which is
    // how a tracer tells "I asked you to pause" from "you attached".
    //
    // The two refusals are different questions and Linux keeps them apart: a
    // target with no tracer at all is `ESRCH`, while one that was merely
    // `ATTACH`ed is `EIO` (the p.c probe: `ATTACH` then `INTERRUPT`
    // reads `EIO` 5) - the request is only meaningful for the seized pair.
    if request == abi::PTRACE_INTERRUPT {
        if crate::sched::tracer_of(id) != Some(me) {
            return err::ESRCH;
        }
        if !crate::sched::is_seized(id) {
            return err::EIO;
        }
        // The request is recorded, not acted on: the stop belongs to the tracee,
        // and this runs in the tracer. The scheduler honours it when the tracee is
        // next handed the CPU, which is where the `SIGTRAP` stop is taken.
        if !crate::sched::request_interrupt(id) {
            return err::ESRCH;
        }
        return 0;
    }

    // `PTRACE_LISTEN` leaves a seized tracee stopped in its **group stop** and
    // tells the tracer about the next stop rather than resuming it - the call
    // crashpad makes after `SEIZE`+`INTERRUPT` so a crashing client can be
    // watched without being resumed. Its refusals are measured
    // (the l1.c/l2.c/l3.c probes): a tracee that is running, one held
    // at an `INTERRUPT` stop, and one merely `ATTACH`ed are all `EIO`; a target
    // that is not this caller's tracee is `ESRCH`.
    if request == abi::PTRACE_LISTEN {
        if crate::sched::tracer_of(id) != Some(me) {
            return err::ESRCH;
        }
        return match crate::sched::listen_traced(id) {
            Ok(()) => 0,
            Err(e) => e,
        };
    }

    // Everything else has to find a link already made. The check is `ours`
    // rather than "is my tracee" because of a race that is not hypothetical:
    // a tracer sets its options in the instruction after `fork`, and the child -
    // which is the side that calls `TRACEME` - may not have reached it yet. A
    // child of the caller is close enough, since that is the only task that
    // could be calling `TRACEME` on this caller a moment later.
    let ours = crate::sched::tracer_of(id) == Some(me) || crate::sched::parent_of(id) == Some(me);
    if !ours {
        return err::ESRCH;
    }

    match request {
        // A word out of the tracee's memory. `PEEKTEXT` and `PEEKDATA` are the
        // same request to a machine without separate I and D spaces, which is
        // every machine this kernel runs on.
        //
        // The word goes through `data`, a pointer, and the call returns 0.
        // That is the *syscall* ABI; every libc's variadic `ptrace` wrapper
        // passes a local's address and turns the 0 into the word the man page
        // describes. A kernel that answered the word directly looked right
        // through those wrappers and failed the raw call `t-ptrace` makes
        // (`ptrace(PEEKDATA, pid, addr, 0)` is `EFAULT` on Linux, because zero
        // is not a writable address).
        abi::PTRACE_PEEKTEXT | abi::PTRACE_PEEKDATA => {
            let Some(root) = crate::sched::space_root_of(id) else {
                return err::ESRCH;
            };
            let mut word = [0u8; 8];
            if !crate::sched::read_user_of(root, addr, &mut word) {
                return err::EIO;
            }
            if !buffer_ok(data, 8, true, from_user) {
                return err::EFAULT;
            }
            unsafe { core::ptr::copy_nonoverlapping(word.as_ptr(), data as *mut u8, 8) };
            0
        }
        // And the writing half. The value arrives in `data` by value, not
        // through a pointer - one of the few places `ptrace`'s arguments do not
        // mean what they look like.
        abi::PTRACE_POKETEXT | abi::PTRACE_POKEDATA => {
            let Some(root) = crate::sched::space_root_of(id) else {
                return err::ESRCH;
            };
            if !crate::sched::write_user_of(root, addr, &(data as u64).to_le_bytes()) {
                return err::EIO;
            }
            0
        }
        // The `user` structure's register area. `addr` is a *byte offset* into
        // it, and on both machines the register file is that structure's first
        // member (`user_regs_struct` here, `user_pt_regs` there), so an offset
        // inside the register file is the only one that names anything.
        abi::PTRACE_PEEKUSER | abi::PTRACE_POKEUSER => {
            // `struct user` is not only the register file: the debug-register
            // area sits at byte 848, past the 216-byte file, and it is what a
            // debugger arms a hardware breakpoint or a data watchpoint with.
            // Linux's offsets and refusals are measured (the dr2.c probe):
            // `DR0..DR3` at 848/856/864/872, `DR4`/`DR5` at 880/888 answering a
            // zero read and `EIO` on a write, `DR6` at 896, `DR7` at 904, and
            // anything at or past `sizeof(struct user)` (912) `EIO`.
            if addr >= abi::debugregs::OFFSET {
                if !abi::debugregs::SUPPORTED {
                    return err::EIO;
                }
                if addr % 8 != 0 || addr >= abi::debugregs::BYTES {
                    return err::EIO;
                }
                let slot = (addr - abi::debugregs::OFFSET) / 8;
                if addr == abi::debugregs::DR4 || addr == abi::debugregs::DR5 {
                    if request == abi::PTRACE_POKEUSER {
                        return err::EIO;
                    }
                    if !buffer_ok(data, 8, true, from_user) {
                        return err::EFAULT;
                    }
                    unsafe { (data as *mut u64).write_unaligned(0) };
                    return 0;
                }
                let Some(mut regs) = crate::sched::trace_debug_regs(id) else {
                    return err::ESRCH;
                };
                if request == abi::PTRACE_PEEKUSER {
                    if !buffer_ok(data, 8, true, from_user) {
                        return err::EFAULT;
                    }
                    unsafe { (data as *mut u64).write_unaligned(abi::debugreg_words(&regs)[slot]) };
                    return 0;
                }
                if !abi::debugreg_set(&mut regs, slot, data as u64) {
                    return err::EIO;
                }
                return if crate::sched::set_trace_debug_regs(id, &regs) {
                    0
                } else {
                    err::ESRCH
                };
            }
            // `addr` is a caller-supplied byte offset; adding the 8-byte word
            // length must not wrap, or a huge offset slips past the bound here
            // and `regs[addr / 8]` indexes out of the register file. Overflow
            // (checked_add yields None) is out of range, same as too-large.
            if addr
                .checked_add(8)
                .is_none_or(|end| end > abi::uregs::BYTES)
            {
                return err::EIO;
            }
            let Some(mut regs) = crate::sched::trace_regs(id) else {
                return err::ESRCH;
            };
            if request == abi::PTRACE_PEEKUSER {
                // And this one answers the same way `PEEKDATA` does: the value
                // is written through the `data` pointer and the call returns 0
                // (the libc wrapper turns that into the word it promised).
                if !buffer_ok(data, 8, true, from_user) {
                    return err::EFAULT;
                }
                unsafe { (data as *mut u64).write_unaligned(regs[addr / 8]) };
                return 0;
            }
            regs[addr / 8] = data as u64;
            if crate::sched::set_trace_regs(id, &regs) {
                0
            } else {
                err::ESRCH
            }
        }
        abi::PTRACE_GETREGS => {
            let Some(regs) = crate::sched::trace_regs(id) else {
                return err::ESRCH;
            };
            if !buffer_ok(data, abi::uregs::BYTES, true, from_user) {
                return err::EFAULT;
            }
            abi::write_user_regs(data, &regs);
            0
        }
        abi::PTRACE_SETREGS => {
            if !buffer_ok(data, abi::uregs::BYTES, false, from_user) {
                return err::EFAULT;
            }
            if crate::sched::set_trace_regs(id, &abi::read_user_regs(data)) {
                0
            } else {
                err::ESRCH
            }
        }
        // The same register set, named by number and reached through an
        // `iovec`. Newer tracers prefer this spelling; `strace` tries it first
        // and falls back to `GETREGS`, so both answering is what keeps it from
        // printing an error on its way to working.
        abi::PTRACE_GETREGSET | abi::PTRACE_SETREGSET => {
            // `NT_PRFPREG` is the **other** register set a tracer asks for by
            // name, and refusing it with `EIO` is what made crashpad's ptrace
            // path fail twelve times on the Chromium run: `EIO` means "this
            // kernel does not know the request", so a tracer concludes the whole
            // mechanism is absent rather than that one set is.
            //
            // `PTRACE_GETFPREGS`/`SETFPREGS` beside it already carry the same
            // bytes, so the two spellings answer the same thing now - which is
            // what a tracer that tries either must be able to rely on.
            // aarch64 names its debug slots through `NT_ARM_HW_BREAK` /
            // `NT_ARM_HW_WATCH`, a `struct user_hwdebug_state` in the same
            // `iovec` this door already reads. The shape is the machine's:
            // x86_64 has no such note type and its `POKEUSER` table is a
            // different ABI, which is why this arm is compiled only here.
            #[cfg(target_arch = "aarch64")]
            if addr == abi::debugregs::NT_ARM_HW_WATCH || addr == abi::debugregs::NT_ARM_HW_BREAK {
                let Some((base, len)) = read_iovec(data) else {
                    return err::EFAULT;
                };
                if len < abi::debugregs::HWDEBUG_BYTES {
                    // Linux answers `EINVAL` for a short `u_hwdebug_state`, the
                    // same way it refuses a short `NT_PRSTATUS` rather than
                    // truncating it.
                    return err::EINVAL;
                }
                let watch = addr == abi::debugregs::NT_ARM_HW_WATCH;
                if request == abi::PTRACE_GETREGSET {
                    let Some(regs) = crate::sched::trace_debug_regs(id) else {
                        return err::ESRCH;
                    };
                    if !buffer_ok(base, abi::debugregs::HWDEBUG_BYTES, true, from_user) {
                        return err::EFAULT;
                    }
                    // SAFETY: `base` was bounds-checked against the caller's
                    // `iovec`, and a zeroed buffer is what the ABI says an
                    // unused slot holds.
                    unsafe {
                        core::ptr::write_bytes(base as *mut u8, 0, abi::debugregs::HWDEBUG_BYTES);
                        (base as *mut u32).write_unaligned(abi::debugregs::HWDEBUG_SLOTS << 8);
                    }
                    for i in 0..4 {
                        let (a, c) = if watch {
                            (regs.watch_address[i], regs.watch_control[i])
                        } else {
                            (regs.address[i], regs.break_control[i])
                        };
                        let slot = base + 8 + i * 16;
                        // SAFETY: the slot lies inside the bounds-checked
                        // buffer (`8 + 16*16` bytes).
                        unsafe {
                            (slot as *mut u64).write_unaligned(a);
                            ((slot + 8) as *mut u32).write_unaligned(c);
                        }
                    }
                } else {
                    if !buffer_ok(base, abi::debugregs::HWDEBUG_BYTES, false, from_user) {
                        return err::EFAULT;
                    }
                    let mut regs = crate::sched::trace_debug_regs(id).unwrap_or_default();
                    for i in 0..4 {
                        let slot = base + 8 + i * 16;
                        // SAFETY: bounds-checked above.
                        let a = unsafe { (slot as *const u64).read_unaligned() };
                        let c = unsafe { ((slot + 8) as *const u32).read_unaligned() };
                        // Linux's `arch_bp_generic_fields` refuses an armed slot
                        // whose address is not aligned to its access width; a
                        // four-byte-only implementation can only judge the 4-byte
                        // case, and a misaligned address would make the CPU
                        // compare bytes the caller did not name. `EINVAL`.
                        if c & 1 != 0 && a & 3 != 0 {
                            return err::EINVAL;
                        }
                        if watch {
                            regs.watch_address[i] = a;
                            regs.watch_control[i] = c;
                        } else {
                            regs.address[i] = a;
                            regs.break_control[i] = c;
                        }
                    }
                    if !crate::sched::set_trace_debug_regs(id, &regs) {
                        return err::ESRCH;
                    }
                }
                if let Some(at) = data
                    .checked_add(8)
                    .filter(|at| buffer_ok(*at, 8, true, from_user))
                {
                    // SAFETY: the `iovec`'s length word is the caller's and was
                    // bounds-checked; the ABI leaves the count actually moved.
                    unsafe {
                        (at as *mut u64).write_unaligned(abi::debugregs::HWDEBUG_BYTES as u64)
                    };
                }
                return 0;
            }
            if addr == abi::NT_PRFPREG {
                let Some((base, len)) = read_iovec(data) else {
                    return err::EFAULT;
                };
                // The `iov_len` contract, measured on Linux 7.3.4
                // (the q.c probe) rather than assumed:
                //
                // | offered | Linux |
                // |---|---|
                // | 512 (exact) | `0`, `iov_len` 512 |
                // | 1024 (roomy) | `0`, `iov_len` **512** - the size moved |
                // | 216 (short) | `0`, `iov_len` 216 - truncated, **not** refused |
                // | 0 | `0`, `iov_len` 0 |
                //
                // So the answer is the caller's own length, clamped down to the
                // register set's; a short buffer is *served* truncated. This
                // path used to refuse a short buffer with `EIO`, which is the
                // shape that makes a tracer believe the set is missing.
                let moved = len.min(abi::FPREGS_BYTES);
                if request == abi::PTRACE_GETREGSET {
                    let Some(fpu) = crate::sched::trace_fpu(id) else {
                        return err::ESRCH;
                    };
                    if moved != 0 && !buffer_ok(base, moved, true, from_user) {
                        return err::EFAULT;
                    }
                    // Truncated to what the caller offered, which is Linux's
                    // "the output data is truncated" and the reason a tracer
                    // with a smaller struct still gets an answer.
                    abi::write_user_fpregs(base, &fpu, moved);
                } else {
                    if moved != 0 && !buffer_ok(base, moved, false, from_user) {
                        return err::EFAULT;
                    }
                    if !crate::sched::set_trace_fpu(id, &abi::read_user_fpregs(base)) {
                        return err::ESRCH;
                    }
                }
                if let Some(at) = data
                    .checked_add(8)
                    .filter(|at| buffer_ok(*at, 8, true, from_user))
                {
                    unsafe { (at as *mut u64).write_unaligned(moved as u64) };
                }
                return 0;
            }
            if addr != abi::NT_PRSTATUS {
                // An unrecognised note type is `EINVAL`, measured - not `EIO`,
                // which is what this answered and which a tracer reads as "the
                // kernel does not know ptrace at all" rather than "not this
                // register set" (the q.c probe: `which=99` is
                // `EINVAL` 22).
                return err::EINVAL;
            }
            let Some((base, len)) = read_iovec(data) else {
                return err::EFAULT;
            };
            if len < abi::uregs::BYTES {
                // Measured (the q.c probe): a **short** `NT_PRSTATUS`
                // buffer is `EINVAL` (22), not `EIO` and not a truncated success
                // - the general-register set is the one Linux refuses to cut
                // down, unlike `NT_PRFPREG` above, which it truncates. Both
                // facts are Linux's and they disagree, which is exactly why
                // each was measured instead of generalised from the other.
                return err::EINVAL;
            }
            let moved = abi::uregs::BYTES;
            if request == abi::PTRACE_GETREGSET {
                let Some(regs) = crate::sched::trace_regs(id) else {
                    return err::ESRCH;
                };
                if moved != 0 && !buffer_ok(base, moved, true, from_user) {
                    return err::EFAULT;
                }
                abi::write_user_regs(base, &regs);
            } else {
                if !buffer_ok(base, abi::uregs::BYTES, false, from_user) {
                    return err::EFAULT;
                }
                if !crate::sched::set_trace_regs(id, &abi::read_user_regs(base)) {
                    return err::ESRCH;
                }
            }
            // The length that was actually moved goes back into the caller's
            // `iovec`, the way Linux leaves it: it is how a tracer tells a full
            // answer from a truncated one, and a kernel that left the field
            // untouched would be answering a question the caller cannot read.
            if !buffer_ok(data, 16, true, from_user) {
                return err::EFAULT;
            }
            unsafe { ((data + 8) as *mut u64).write_unaligned(moved as u64) };
            0
        }
        // The syscall this stop is a boundary of. `addr` is the size of the
        // buffer at `data` and not an address - the other place `ptrace`'s
        // arguments do not mean what they look like. Linux's return value is
        // the number of bytes the *stop* has available, not the number the
        // caller asked to receive: `NONE` reports 24 (`through arch`), `ENTRY`
        // 80 (through `args`), `EXIT` 33 (through `is_error`). A smaller buffer
        // is truncated rather than refused - `man 2 ptrace` says "the output
        // data is truncated", and `strace`'s startup probe branches on the
        // returned size. Refusing a short buffer is the shape that made it
        // stop asking for this structure for the rest of a session.
        abi::PTRACE_GET_SYSCALL_INFO => {
            // The full record is built here and only the caller's prefix is
            // copied, because writing 80 bytes into a buffer the caller
            // declared shorter would be the overflow Linux avoids.
            let mut record = [0u8; abi::SYSCALL_INFO_BYTES];
            let at = record.as_mut_ptr() as usize;
            let available = match crate::sched::trace_syscall(id) {
                Some((entry, nr, call_args, ip, sp)) => {
                    // At an exit stop the result is in the saved register file,
                    // where `syscall_exit_stop` put it - so a tracer that
                    // rewrote the result slot sees its own value here too.
                    let ret = crate::sched::trace_regs(id)
                        .map_or(0, |regs| regs[abi::uregs::RESULT] as i64)
                        as isize;
                    abi::write_syscall_info(
                        at,
                        entry,
                        nr,
                        &call_args,
                        ip,
                        sp,
                        if entry { 0 } else { ret },
                    );
                    if entry {
                        abi::SYSCALL_INFO_ENTRY_BYTES
                    } else {
                        abi::SYSCALL_INFO_EXIT_BYTES
                    }
                }
                None => {
                    // Not a syscall stop at all. The operation byte says exactly
                    // that, which is far more use to a tracer than the previous
                    // call's arguments offered as if they were this stop's.
                    //
                    // `ip` and `sp` are the task's own even here. The structure
                    // carries them at every stop, and a tracer reads them as the
                    // proof that the kernel filled it in: `strace`'s startup
                    // probe rejects a `NONE` answer whose `ip` or `sp` is zero:
                    //
                    //     if (psi_size < expected_none_size ||
                    //         info->op != PTRACE_SYSCALL_INFO_NONE ||
                    //         !info->arch ||
                    //         !info->instruction_pointer ||
                    //         !info->stack_pointer) {
                    //             debug_func_msg("... signal stop mismatch");
                    //
                    // where `expected_none_size` is this 24, not the 80 the
                    // whole union needs. A larger answer is what made it stop
                    // asking for this structure for the rest of the session,
                    // assume the stops alternate, and report every return value
                    // as the *next* call's number.
                    let (ip, sp) = crate::sched::trace_regs(id).map_or((0, 0), |regs| {
                        (regs[abi::uregs::IP], regs[abi::uregs::STACK])
                    });
                    abi::write_syscall_info(at, true, 0, &[0; 6], ip, sp, 0);
                    unsafe { (at as *mut u8).write_unaligned(abi::SYSCALL_INFO_NONE) };
                    abi::SYSCALL_INFO_NONE_BYTES
                }
            };
            let copy = core::cmp::min(addr, available);
            if !buffer_ok(data, copy, true, from_user) {
                return err::EFAULT;
            }
            unsafe {
                core::ptr::copy_nonoverlapping(record.as_ptr(), data as *mut u8, copy);
            }
            available as isize
        }
        abi::PTRACE_SETOPTIONS => {
            // The bits this kernel understands. A request naming one it does
            // not is `EINVAL` rather than a shrug: the tracer would otherwise
            // wait for a stop that would never come, which is the worst kind of
            // wrong answer. The option table is the ABI's, so its mask is too.
            if data & !abi::PTRACE_OPTIONS_KNOWN != 0 {
                return err::EINVAL;
            }
            if crate::sched::set_trace_options(id, data) {
                0
            } else {
                err::ESRCH
            }
        }
        // The message an event carries, which the stop itself holds: a fork, a
        // vfork or a clone reports the *new child's* pid there, an exec the tid
        // the task had before it exec'd, and every other kind of stop carries
        // nothing because there is no event for a message to belong to.
        //
        // Reading it off the stop rather than off the task is what makes the
        // answer belong to the question. A tracer asks this while the tracee
        // sits in a particular stop, and a task that has been stopped twice has
        // two different answers - only the second of which is still true of it.
        //
        // The value is an `unsigned long`, not the four bytes a pid needs:
        // `ptrace(2)` says so, and a tracer that declares it as one has eight
        // bytes there to be written.
        abi::PTRACE_GETEVENTMSG => {
            let Some(stop) = crate::sched::stop_of(id) else {
                return err::ESRCH;
            };
            if !buffer_ok(data, 8, true, from_user) {
                return err::EFAULT;
            }
            unsafe { (data as *mut u64).write_unaligned(stop.message) };
            0
        }
        // The `siginfo_t` of the stop.
        //
        // Which kind of stop it is *is* the `si_code`, and that is not
        // decoration: a tracer tells the three kinds of `SIGTRAP` stop apart by
        // it. A ptrace event carries `SIGTRAP | (event << 8)`, a syscall
        // boundary carries plain `SIGTRAP`, and a signal that was sent to the
        // tracee carries the code of whoever sent it.
        //
        // Answering `SI_USER` for all three - which this used to - hands a
        // tracer an exec event that reads as "somebody sent the tracee a
        // SIGTRAP", and a tracer that acts on that difference does not finish
        // the `execve` the event was reporting.
        abi::PTRACE_GETSIGINFO => {
            let Some(stop) = crate::sched::stop_of(id) else {
                return err::ESRCH;
            };
            if !buffer_ok(data, abi::SIGINFO_BYTES, true, from_user) {
                return err::EFAULT;
            }
            let code = if stop.event != 0 {
                // A ptrace event: the event number sits above the signal.
                ((stop.event as i32) << 8) | crate::sched::signal::SIGTRAP as i32
            } else if stop.delivering.is_some() {
                SI_USER
            } else {
                // A syscall boundary, or the exec trap when the tracer did not
                // ask for the event: a trap, not a signal anybody sent.
                crate::sched::signal::SIGTRAP as i32
            };
            // **The record, not a synthesised one.** Linux answers the
            // `siginfo_t` the tracee is about to be handed: a CPU fault's
            // `si_code`/`si_addr`, a sender's `si_pid`/`si_uid`/`si_value`, a
            // timer's handle. This door used to zero the struct and write only
            // `si_signo` and a code guessed from the stop's kind, so
            // `si_addr` read `0` for every `SIGSEGV` - measured in the guest
            // by the tracer this investigation built (`BYTES ... addr=0x0`
            // beside the kernel's own `addr=0x3f033ff8`), and the field a crash
            // tracer reads first. The record is rendered through the same
            // `SignalInfo::to_wire` the handler's frame and `sigtimedwait` use,
            // because three writers spelling one union is how they come to
            // disagree.
            //
            // Only a stop whose reason **is** a signal carries one: a syscall
            // boundary's `stop.signal` is `SIGTRAP | 0x80` when the tracer asked
            // for `TRACESYSGOOD`, which is not a signal number at all - asking
            // the one-slot table with `0x85` would clamp onto `SIGRTMAX`'s record
            // and describe a signal nobody sent.
            let record = if stop.event == 0 && stop.signal <= 64 {
                crate::sched::pending_record_of(id, stop.signal)
            } else {
                None
            };
            if let Some(record) = record {
                let wire = crate::hal::SignalInfo {
                    signo: record.signo,
                    errno: record.errno,
                    code: record.code,
                    pid: record.pid,
                    uid: record.uid,
                    value: record.value,
                    status: record.status,
                    utime: record.utime,
                    stime: record.stime,
                    addr: record.addr,
                    fault: record.fault,
                    tid: record.tid,
                    overrun: record.overrun,
                };
                let bytes = wire.to_wire();
                // SAFETY: `buffer_ok(data, abi::SIGINFO_BYTES, true, from_user)`
                // checked the whole user buffer above, and `to_wire` answers
                // exactly that many bytes.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        data as *mut u8,
                        abi::SIGINFO_BYTES,
                    );
                }
                return 0;
            }
            // No record behind the stop: a syscall boundary, an exec trap, or a
            // signal whose record has been freed. Nothing but the signal number
            // and the stop's kind is known then, and saying so is better than
            // inventing a union.
            unsafe { core::ptr::write_bytes(data as *mut u8, 0, abi::SIGINFO_BYTES) };
            unsafe {
                (data as *mut i32).write_unaligned(stop.signal as i32);
                ((data + 8) as *mut i32).write_unaligned(code);
            }
            0
        }
        // `PTRACE_SETSIGINFO`: the tracer would replace the `siginfo_t` the
        // tracee sees on the next delivery. This kernel does not carry a custom
        // siginfo into a signal frame - the tracee's delivered signal is the one
        // named on the resume, synthesized from its number - so the honest answer
        // is `EOPNOTSUPP`, the §4.4 "an action this machine does not implement"
        // refusal a probing tracer falls back from. The old arm returned `0` for
        // any `pid` while reading nothing: a not-a-tracee got a success where
        // Linux answers `ESRCH`, a bad buffer a success where Linux answers
        // `EFAULT` (it copies the struct first), and a good one a success that
        // silently discarded it - the worst §4.2 shape of all three. The checks
        // run in Linux's order: attach state, then the copy, then the refusal.
        abi::PTRACE_SETSIGINFO => {
            if crate::sched::stop_of(id).is_none() {
                return err::ESRCH;
            }
            if !buffer_ok(data, abi::SIGINFO_BYTES, false, from_user) {
                return err::EFAULT;
            }
            err::EOPNOTSUPP
        }
        // Letting the tracee go on. `SYSCALL` re-arms the syscall trace and
        // `CONT` does not; `SINGLESTEP` runs **one instruction** and stops
        // again, which is the machine's step flag (`hal::STEP_BIT`) rather than
        // a syscall boundary.
        //
        // This used to answer `SINGLESTEP` as `SYSCALL` - "stops at the next
        // boundaries rather than none at all" - and that is not the same
        // contract: a tracee sitting on a `syscall` instruction never advances,
        // so a probe built on it reported the same `rip` for three hundred
        // thousand steps (`docs/notes/07-chromium-analysis.md` §4e). A tracer
        // that cannot step cannot inspect an instruction stream at all, which is
        // what `gdb` and every unwinder do first.
        abi::PTRACE_CONT | abi::PTRACE_SYSCALL | abi::PTRACE_SINGLESTEP => {
            let arm = request == abi::PTRACE_SYSCALL;
            let step = request == abi::PTRACE_SINGLESTEP;
            if crate::sched::resume_traced_with(id, data as u8, arm, step) {
                0
            } else {
                err::ESRCH
            }
        }
        // `PTRACE_KILL` is a `SIGKILL` that is also a resume: a stopped tracee
        // cannot die where it stands, so killing it means letting it run far
        // enough to be killed.
        abi::PTRACE_KILL => {
            if crate::sched::resume_traced(id, crate::sched::signal::SIGKILL, false) {
                0
            } else {
                err::ESRCH
            }
        }
        abi::PTRACE_DETACH => {
            if crate::sched::detach_traced(id, data as u8) {
                0
            } else {
                err::ESRCH
            }
        }
        // The floating-point register file. The state exists per task like the
        // integer one does - it has to, or two programs would share one physical
        // register file - and what a tracer gets here is the same block the
        // context switch moves, spelled the way each machine's ABI spells it:
        // on x86_64 `user_fpregs_struct` *is* the 512-byte `fxsave` image, while
        // aarch64's `user_fpsimd_state` is the switch's 528 bytes with the
        // `fpsr`/`fpcr` pair in the other order (`abi`'s conversion says where).
        //
        // The size is not a parameter the way it is for `GET_SYSCALL_INFO`: that
        // structure has a union in it whose length the caller chooses, while
        // this one is fixed, and a buffer smaller than the registers is a tracer
        // about to act on registers it did not read (`EFAULT` here, checked by
        // `buffer_ok`'s length).
        abi::PTRACE_GETFPREGS => {
            if !buffer_ok(data, abi::FPREGS_BYTES, true, from_user) {
                return err::EFAULT;
            }
            let Some(fpu) = crate::sched::trace_fpu(id) else {
                return err::ESRCH;
            };
            abi::write_user_fpregs(data, &fpu, abi::FPREGS_BYTES);
            0
        }
        abi::PTRACE_SETFPREGS => {
            if !buffer_ok(data, abi::FPREGS_BYTES, false, from_user) {
                return err::EFAULT;
            }
            let fpu = abi::read_user_fpregs(data);
            if crate::sched::set_trace_fpu(id, &fpu) {
                0
            } else {
                err::ESRCH
            }
        }
        // A request this kernel does not know: Linux's own answer, and the one
        // a tracer's feature probe is written to read.
        _ => err::EIO,
    }
}

/// `process_vm_readv(pid, local_iov, liovcnt, remote_iov, riovcnt, flags)` —
/// bulk memory reading across processes.
///
/// `strace` reaches for this before falling back to `PTRACE_PEEKDATA`: a word
/// per call is fine for a `stat` structure and hopeless for a long `execve`
/// argument vector. The pair of iovec arrays are in the *caller's* memory and
/// the iovecs themselves name the two address spaces - local ones here, remote
/// ones in the target.
///
/// Served on both machines, and the gate it used to carry was stale: nothing
/// here is x86_64's. It walks the two arrays ([`transfer_iovs`], always
/// ungated), asks the scheduler for the target's address-space root
/// ([`crate::sched::space_root_of`]) and the permission `PTRACE_ATTACH` would
/// ask ([`crate::sched::may_inspect`]), and hands each chunk to
/// [`crate::sched::read_user_of`]. The `ptrace` *handler* beside it stays
/// gated because the x86 request numbers and `user_regs_struct` really are the
/// architecture's; this pair is not that, and the aarch64 number table has
/// named `PROCESS_VM_READV`/`PROCESS_VM_WRITEV` all along.
pub(super) fn handle_process_vm_readv(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (pid, local, local_count, remote, remote_count, flags) = (
        args[0] as isize,
        args[1],
        args[2],
        args[3],
        args[4],
        args[5],
    );
    if flags != 0 {
        return err::EINVAL;
    }
    let Some(id) = pid_task(pid) else {
        return err::ESRCH;
    };
    let Some(root) = crate::sched::space_root_of(id) else {
        return err::ESRCH;
    };
    // The same question `PTRACE_ATTACH` asks, because it is the same thing:
    // Linux refuses a read of another process's memory that a ptrace attach
    // could not get - `EPERM` for a task outside the caller's thread group with
    // no uid in common, or one that is not dumpable.
    if crate::sched::may_inspect(id) == Some(false) {
        return err::EPERM;
    }
    match transfer_iovs(
        local,
        local_count,
        remote,
        remote_count,
        from_user,
        Cross::FromRemote,
        |at, bytes| crate::sched::read_user_of(root, at, bytes),
    ) {
        Ok(moved) => moved as isize,
        Err(e) => e,
    }
}

/// The writing half: `process_vm_writev`. Served wherever the reading half is,
/// for the same reason and with the same permission check.
pub(super) fn handle_process_vm_writev(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (pid, local, local_count, remote, remote_count, flags) = (
        args[0] as isize,
        args[1],
        args[2],
        args[3],
        args[4],
        args[5],
    );
    if flags != 0 {
        return err::EINVAL;
    }
    let Some(id) = pid_task(pid) else {
        return err::ESRCH;
    };
    let Some(root) = crate::sched::space_root_of(id) else {
        return err::ESRCH;
    };
    // As in the reading half: the write is gated on the same question, so a
    // process cannot write into memory it may not read.
    if crate::sched::may_inspect(id) == Some(false) {
        return err::EPERM;
    }
    match transfer_iovs(
        local,
        local_count,
        remote,
        remote_count,
        from_user,
        Cross::ToRemote,
        |at, bytes| crate::sched::write_user_of(root, at, bytes),
    ) {
        Ok(moved) => moved as isize,
        Err(e) => e,
    }
}

/// Which way the bytes cross in a `process_vm_*` call. The two calls differ in
/// nothing else - the same two iovec arrays, walked the same way - so one
/// routine does both and the flag decides which side is read and which written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cross {
    /// `process_vm_readv`: the remote task's memory is the source.
    FromRemote,
    /// `process_vm_writev`: the remote task's memory is the destination.
    ToRemote,
}

/// Walk two iovec arrays in step and hand each pair to `move_remote`, answering
/// how many bytes crossed.
///
/// The two arrays are *not* required to be the same shape: Linux walks them as
/// two cursors and moves the smaller of the two remainders at each step, which
/// is how a caller can name one long range on one side and several short ones on
/// the other. Pairing the iovecs up by index instead, which is the obvious
/// simplification, silently mangles exactly those transfers.
fn transfer_iovs(
    local: usize,
    local_count: usize,
    remote: usize,
    remote_count: usize,
    from_user: bool,
    cross: Cross,
    mut move_remote: impl FnMut(usize, &mut [u8]) -> bool,
) -> Result<usize, isize> {
    const IOVEC_BYTES: usize = 16;
    const CHUNK: usize = 512;
    if local == 0 || remote == 0 {
        return Err(err::EFAULT);
    }
    if local_count > 1024 || remote_count > 1024 {
        return Err(err::EINVAL);
    }
    if !buffer_ok(local, local_count * IOVEC_BYTES, false, from_user)
        || !buffer_ok(remote, remote_count * IOVEC_BYTES, false, from_user)
    {
        return Err(err::EFAULT);
    }

    let mut moved = 0usize;
    let mut piece = [0u8; CHUNK];
    let (mut li, mut ri) = (0usize, 0usize);
    let (mut lat, mut lleft) = (0usize, 0usize);
    let (mut rat, mut rleft) = (0usize, 0usize);

    loop {
        if lleft == 0 {
            if li >= local_count {
                break;
            }
            let Some((base, len)) = read_iovec(local + li * IOVEC_BYTES) else {
                return Err(err::EFAULT);
            };
            li += 1;
            lat = base;
            lleft = len;
        }
        if rleft == 0 {
            if ri >= remote_count {
                break;
            }
            let Some((base, len)) = read_iovec(remote + ri * IOVEC_BYTES) else {
                return Err(err::EFAULT);
            };
            ri += 1;
            rat = base;
            rleft = len;
        }
        // A zero-length iovec is a step, not a stop: the cursor above has
        // already moved past it, and the loop comes back round for the next.
        let chunk = lleft.min(rleft).min(CHUNK);
        if chunk == 0 {
            continue;
        }
        // Only the local side is the caller's own memory, so only it is checked
        // with the pointer rules every other syscall uses. The remote side
        // belongs to another process entirely: `move_remote` reaches it by
        // translation and is the one that knows whether it is reachable.
        let local_ok = if cross == Cross::FromRemote {
            buffer_ok(lat, chunk, true, from_user)
        } else {
            buffer_ok(lat, chunk, false, from_user)
        };
        if !local_ok {
            // A transfer that stopped partway is not a failure. Linux answers
            // with however many bytes did cross, and a tracer reading a string
            // that ends beside an unmapped page depends on exactly that -
            // answering `EFAULT` where a short answer was available turns a
            // truncated string into an error. Only a transfer that moved
            // nothing at all is reported as one.
            return if moved > 0 {
                Ok(moved)
            } else {
                Err(err::EFAULT)
            };
        }
        let ok = match cross {
            // Reading *from* the remote task: it fills the buffer, the caller
            // gets it. Reading the local side first here - which looks like the
            // same statement in a different order - would take the caller's
            // uninitialised bytes for the answer and then overwrite them.
            Cross::FromRemote => {
                move_remote(rat, &mut piece[..chunk])
                    && crate::sched::write_user(lat, &piece[..chunk])
            }
            Cross::ToRemote => {
                crate::sched::read_user(lat, &mut piece[..chunk])
                    && move_remote(rat, &mut piece[..chunk])
            }
        };
        if !ok {
            // The same rule as above: a page that could not be reached ends the
            // transfer where it stands rather than discarding what crossed.
            return if moved > 0 {
                Ok(moved)
            } else {
                Err(err::EFAULT)
            };
        }
        moved += chunk;
        lat += chunk;
        lleft -= chunk;
        rat += chunk;
        rleft -= chunk;
    }
    Ok(moved)
}

/// Get the parent process ID.
///
/// The task table records who spawned whom in ring 3, so the answer is real:
/// the spawner's id, or 0 for init and the tasks nobody spawned - which is
/// also what Linux reports for init.
///
/// The *group* of the spawner, because that is the word Linux answers with:
/// `getppid` is `task_tgid_vnr(current->real_parent)`, so a child forked by a
/// non-leader thread is named to its **group** rather than to that thread's
/// own tid. Measured on a current host (`docs/notes/probes/probe_children_owner.c`,
/// Linux 7.2.11): the child of a thread read `getppid` as the group's leader,
/// and the same number through `status`'s `PPid` and `stat`'s field 4 - which
/// is why one accessor (`sched::parent_group_of`) answers all three.
pub(super) fn handle_getppid() -> isize {
    // The parent's number *in the caller's namespace* - which is Linux's rule
    // and the one a container's init meets: the task that unshared has a parent
    // outside the new namespace, and the new namespace has no number for it, so
    // the answer is 0 rather than a number from a namespace the caller cannot
    // see.
    crate::sched::parent_group_of(crate::sched::current())
        .and_then(crate::sched::pid_number_of)
        .map_or(0, |n| n as isize)
}

/// The identity a set-uid or set-group-id exec switches to, or `None` when the
/// file grants neither.
///
/// The bits are read from the file that is about to run, and everything they
/// do not name is left as the caller had it: a set-uid-only file raises the
/// effective *user* id and leaves the group alone. The saved ids move with the
/// effective ones, because that is what lets the program drop the privilege
/// and take it back - the dance a helper does around the one call it needs
/// root for, and the reason a saved id exists at all.
fn setuid_identity(inode: &Arc<dyn crate::vfs::Inode>) -> Option<crate::sched::Identity> {
    // Only a regular file carries the bits: a directory or a device named by
    // `execve` is refused long before this point, and a filesystem that keeps
    // no modes has no bits to read.
    if inode.metadata().kind != crate::vfs::NodeKind::File || !inode.keeps_modes() {
        return None;
    }
    let mode = inode.mode();
    let owner = inode.owner();
    let mut id = crate::sched::current_identity();
    let mut changed = false;
    if mode & crate::vfs::S_ISUID != 0 && id.euid != owner.0 {
        id.euid = owner.0;
        id.suid = owner.0;
        changed = true;
    }
    if mode & crate::vfs::S_ISGID != 0 && id.egid != owner.1 {
        id.egid = owner.1;
        id.sgid = owner.1;
        changed = true;
    }
    if changed { Some(id) } else { None }
}

/// `execve(path, argv, envp)` — replace the current process image.
///
/// Parses the ELF, tears down the old address space, loads the new image,
/// and patches the syscall return frame so the process enters the new image
/// on `sysretq`. This is a real execve: it replaces the caller and never
/// returns.
/// `execve(path, argv, envp)` — replace the calling process's image.
///
/// The one piece of interpretation the kernel does for a program: a file that
/// begins with `#!` is not an executable, it is the *name* of the thing that
/// runs it plus the file to hand it. Resolving that here rather than in a
/// library is what makes `./script.sh` work where `sh script.sh` does, and it
/// is the difference between a package's install trigger running and the
/// install failing with `Exec format error`.
pub(super) fn handle_execve(
    args: [usize; ARG_COUNT],
    cwd: &Arc<dyn crate::vfs::Inode>,
    regs_ptr: *mut (),
) -> isize {
    let path = match cstr_arg(args[0], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    // The name has to be executable by the caller before a byte of it is
    // read, and the check comes after the argument strings for the reason
    // Linux puts it there: a caller with a bad `argv` pointer hears EFAULT
    // about its own arguments, not EACCES about a file it never reached.
    let inode = match crate::vfs::resolve_opt(&path, Some(cwd.clone())) {
        Ok(inode) => inode,
        Err(e) => return err_of(e),
    };
    exec_inode(args, cwd, regs_ptr, inode, path, 1, 2)
}

/// `execveat(dirfd, path, argv, envp, flags)` — `execve` with a directory
/// descriptor, and the one door that can run a **descriptor's own file**.
///
/// Measured on Linux 7.3.4 (the exat.c probe):
///
///   * a relative name plus a dirfd is served, exactly as `execve` serves the
///     same name resolved against its cwd;
///   * `AT_EMPTY_PATH` with an empty name runs the file the descriptor holds -
///     this is how a caller execs something it has already opened and checked,
///     and it is what musl's `fexecve` is built from;
///   * a descriptor the table does not hold is `EBADF`, and it is judged
///     **before** the empty name (measured: `(-1, "", AT_EMPTY_PATH)` is
///     `EBADF`, not `ENOENT`);
///   * an empty name **without** `AT_EMPTY_PATH` is `ENOENT`, which is the
///     same pair rule `linkat` has;
///   * an unknown flag bit is `EINVAL`, and `AT_SYMLINK_NOFOLLOW` is accepted.
///
/// The `AT_SYMLINK_NOFOLLOW` half has nothing extra to do: the resolution this
/// door uses walks the name and lands on what it reaches, which is what the
/// flag *prevents* - and this kernel's resolver takes the final component as
/// the file either way for an exec, because Linux does not follow a link at the
/// end of an `execve` path when the caller said not to. Recorded rather than
/// approximated: no claim in `t-execveat` distinguishes it, because the only
/// way to see the difference is a symlink whose target is a different program.
pub(super) fn handle_execveat(
    args: [usize; ARG_COUNT],
    cwd: &Arc<dyn crate::vfs::Inode>,
    regs_ptr: *mut (),
) -> isize {
    let flags = args[4];
    const AT_EMPTY_PATH: usize = crate::syscall::linux::abi::AT_EMPTY_PATH;
    const AT_SYMLINK_NOFOLLOW: usize = crate::syscall::linux::abi::AT_SYMLINK_NOFOLLOW;
    if flags & !(AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW) != 0 {
        return err::EINVAL;
    }
    let path = match cstr_arg(args[1], true) {
        Ok(path) => path,
        Err(e) => return e,
    };
    if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return err::ENOENT;
        }
        let file = match crate::sched::current_fds().clone_at(args[0] as i32) {
            Ok(file) => file,
            Err(e) => return err_of(e),
        };
        // The name the process will report as its own: the path this
        // descriptor was opened by. `/proc/<pid>/exe` reads it back, and a
        // descriptor with no name falls back to the kind's spelling.
        let name = file.label().unwrap_or_else(|| file.display_name());
        let inode = file.inode();
        return exec_inode(args, cwd, regs_ptr, inode, name, 2, 3);
    }
    // A real name: resolve it against the dirfd, which is what makes this door
    // `execve`-with-a-directory-descriptor rather than a descriptor call.
    let base = match super::fs::base_for(args[0] as i32, &path, cwd) {
        Ok(base) => base,
        Err(e) => return e,
    };
    let inode = match crate::vfs::resolve_opt(&path, Some(base)) {
        Ok(inode) => inode,
        Err(e) => return err_of(e),
    };
    exec_inode(args, cwd, regs_ptr, inode, path, 2, 3)
}

/// The body both exec doors share, given the file to run and the name to report.
///
/// `argv_at`/`envp_at` are the *register* slots the two arrays arrive in, which
/// differ between the doors (`execve` has `path` first, `execveat` `dirfd` and
/// `path`), so the caller names them rather than the indices being shared.
fn exec_inode(
    args: [usize; ARG_COUNT],
    cwd: &Arc<dyn crate::vfs::Inode>,
    regs_ptr: *mut (),
    inode: Arc<dyn crate::vfs::Inode>,
    path: alloc::string::String,
    argv_at: usize,
    envp_at: usize,
) -> isize {
    // `/proc/<pid>/exe` reports an **absolute canonical** pathname, whatever the
    // caller passed to `execve`. Measured on Linux 7.3.4
    // (the rex.c probe, invoked as `./rexprobe` from `/tmp`):
    // `readlink(/proc/self/exe)` answers `/tmp/rexprobe` - not `./rexprobe` -
    // and the same absolute path when invoked absolutely.
    //
    // This kernel used to store the caller's raw argument, and the difference is
    // observable: measured in the guest (the lane's serial log), a
    // program exec'd as `./probe-exepath` from `/bin` read back
    // `exe=./probe-exepath` where Linux answers `/bin/probe-exepath`. A program
    // that locates its own resources with `dirname(readlink(...))` then looks in
    // the wrong directory - the shape Chromium showed when it tried
    // `/proc/self/chrome_100_percent.pak`.
    //
    // Normalised **once, here**, so both exec doors share it; the `execveat`
    // empty-path arm already hands over the descriptor's own label, which is
    // absolute by construction.
    let path = if path.starts_with('/') {
        crate::vfs::path::normalize(&path)
    } else {
        let cwd_path = crate::sched::current_cwd_path();
        crate::vfs::path::normalize(&alloc::format!("{}/{path}", cwd_path.trim_end_matches('/')))
    };
    // **`/proc/self/exe` names a path, not a string.** A process that re-execs
    // itself through its own magic link - which is how a crash handler respawns
    // and what a zygote does - must come back with the *real* pathname it is
    // running from, because `task.exe` is what `/proc/<pid>/exe` reports and what
    // everything downstream derives from it: `comm`, and a resource loader's
    // `dirname(readlink("/proc/self/exe"))`.
    //
    // Measured on Linux 7.3.4 (the t.c probe): a program exec'd
    // via `/proc/self/exe` reads `/home/mp/.../t` back and has `comm` `t`.
    // Measured here before this fix (`probe-selfexec` in the guest): the child
    // read `/proc/self/exe` back **as its own path** - a self-reference that
    // never resolves - and its `comm` became `exe`. That is exactly the shape
    // Chromium showed: `exe[780]` in the trap lines and
    // `Failed to load /proc/self/chrome_100_percent.pak`, because `dirname` of
    // the literal string is `/proc/self`.
    //
    // The substitution is narrow on purpose: only the machine's own magic links
    // are replaced, and only by the path the running image was started from.
    // Any other path keeps the caller's spelling, because that is what Linux
    // reports for it.
    // **Two different questions, and Linux answers them differently.** Measured
    // on 7.3.4 (the t.c/e.c probes):
    //
    //   * `AT_EXECFN` keeps the **caller's spelling** - a child exec'd through
    //     `/proc/self/exe` reads `AT_EXECFN == "/proc/self/exe"`;
    //   * `/proc/<pid>/exe` reports the **resolved path** - that same child
    //     reads `/home/mp/.../t`, and its `comm` is the file's name.
    //
    // So the literal string survives in one place and is replaced in the other.
    // Feeding both from one value is what made a re-exec'd Chromium child
    // report `/proc/self/exe` as its own path: its `comm` became `exe` (the
    // `exe[780]` in its trap lines) and its resource loader took `dirname` of
    // the literal, which is `/proc/self` - the
    // `Failed to load /proc/self/chrome_100_percent.pak` in its stderr.
    let execfn = path.clone();
    let path = match path.as_str() {
        "/proc/self/exe" | "/proc/thread-self/exe" => {
            let real = crate::sched::current_exe();
            if real.is_empty() { path } else { real }
        }
        _ => path,
    };
    let mut argv = match argv_arg(args[argv_at], crate::syscall::MAX_ARG_STR) {
        Ok(argv) => argv,
        Err(e) => return e,
    };
    if argv.is_empty() {
        let name = path.rsplit('/').next().unwrap_or(&path);
        argv.push(String::from(name));
    }
    let envp = match argv_arg(args[envp_at], crate::syscall::MAX_ARG_STR) {
        Ok(envp) => envp,
        Err(e) => return e,
    };
    if let Err(e) = crate::vfs::may_access(&inode, crate::vfs::X_OK) {
        return err_of(e);
    }
    // An executable being opened for execution is `FAN_OPEN_EXEC`, not the
    // plain open's event; the news lands before a byte of the image is read,
    // which is where Linux's `fsnotify_open_exec` sits too.
    crate::vfs::fanotify::notice_open_exec(&inode);
    // Only the start of the file is read here, because only the start decides
    // what the file is: a `#!` line makes it a script, anything else is handed
    // to the loader as bytes it reads itself. The rest of the image is read by
    // `exec_replace` page by page (item 272) - a program can be larger than the
    // largest allocation this kernel can serve, and reading it whole to find out
    // it was a program is how the chromium launcher answered "No space left on
    // device" for a 296 MB binary on a machine with 549 MB free.
    let mut prefix = [0u8; crate::binfmt::BINPRM_BUF_SIZE];
    let read = match inode.read_at(0, &mut prefix) {
        Ok(read) => read,
        Err(e) => return err_of(e),
    };
    let prefix = &prefix[..read];
    // A `#!` file is a script rather than a program, and Linux does not honour
    // the set-uid bits on one: the bits that count belong to the interpreter,
    // and a kernel that honoured the script's would let anyone who can write
    // into a set-uid-owned script choose what runs with that authority.
    let is_script = prefix.starts_with(b"#!");

    // A script is run by its interpreter, and the kernel is where that is
    // discovered: the file's first two bytes say so. The chain is followed
    // exactly as the kernel's own spawns follow it - one resolver, so the two
    // paths can never disagree about what a script is.
    //
    // The resolver is handed the prefix, not the file: a shebang line is read
    // from the first bytes, and the interpreter's own image is read where the
    // resolver reads it. A script larger than this kernel can hold is therefore
    // a script that runs.
    let (source, argv): (
        alloc::boxed::Box<dyn crate::mm::elf::Source>,
        alloc::vec::Vec<String>,
    ) = if is_script {
        let (bytes, argv) =
            match crate::sched::resolve_script(prefix.to_vec(), argv, Some(cwd.clone()), &path) {
                Ok(r) => r,
                Err(crate::sched::SpawnError::NoSlot) => return err::EAGAIN,
                Err(crate::sched::SpawnError::Loop) => return err::ELOOP,
                // Linux reports a missing interpreter as "the file was not
                // found", not as a malformed executable: the script itself was
                // fine, and it is the path it names that could not be followed.
                Err(crate::sched::SpawnError::NoInterpreter) => return err::ENOENT,
                // A `#!` chain is resolved before an image is placed, so this
                // arm is the machine's refusal reaching a door that has not
                // built an address space yet: `ENOMEM`, not `ENOEXEC`.
                Err(crate::sched::SpawnError::OutOfMemory) => return err::ENOMEM,
                Err(_) => return err::ENOEXEC,
            };
        (alloc::boxed::Box::new(bytes), argv)
    } else {
        (
            alloc::boxed::Box::new(crate::vfs::InodeSource::new(inode.clone())),
            argv,
        )
    };

    // A set-uid or set-group-id file promises that the program runs with the
    // file's authority rather than the caller's, and honouring that promise is
    // what makes an installed helper work at all: a `doas` that never becomes
    // root refuses to run for exactly the reason it was installed.
    //
    // The switch happens before the exec so the auxv the new image reads
    // describes the identity it actually has, and it is undone when the exec
    // fails - Linux does not hand the privilege to a process that never became
    // the program, and leaving it raised would be a way to ask for root with a
    // file that will not load.
    let before = crate::sched::current_identity();
    let switched = if is_script {
        None
    } else {
        setuid_identity(&inode)
    };
    if let Some(ref id) = switched {
        crate::sched::set_current_identity(id.clone());
    }
    let outcome = crate::sched::exec_replace(&*source, &argv, &envp, &path, &execfn);
    if outcome.is_err() && switched.is_some() {
        crate::sched::set_current_identity(before);
    }
    match outcome {
        Ok((entry, new_rsp)) => {
            // The old image is gone; `execve` must not *return* into it. It
            // returns normally only as a number, so the way it takes the process
            // to the new program is to rewrite the trap frame the syscall gate
            // will `ret`/`eret` out through - the entry becomes the new program's
            // first instruction, the stack pointer its new stack, and the caller
            // sees no return value at all.
            //
            // *Which* registers say that is the machine's, and each machine's
            // `hal::Gate` knows its own, so what is left here is the one
            // machine-neutral thing there is to say about this call: it does not
            // return.
            if !regs_ptr.is_null() {
                // SAFETY: `regs_ptr` is the gate's own frame for this task.
                unsafe { crate::hal::set_exec_return(regs_ptr, entry, new_rsp) };
            }
            // A traced task traps here, on the *new* image's first instruction:
            // by the time `execve` could otherwise "return" the old program is
            // gone, so the trap is the only honest way to tell a tracer that the
            // exec happened. It is also what a tracer is waiting for the very
            // first time - `strace`'s child calls `PTRACE_TRACEME` and then
            // `execv`s, and this stop is how the tracer learns the program
            // started. A no-op for a task no tracer has touched.
            if !regs_ptr.is_null() && crate::sched::has_tracer(crate::sched::current()) {
                let mut regs = capture_frame(regs_ptr, 0);
                crate::sched::exec_trap(&mut regs);
                apply_frame(regs_ptr, &regs);
            }
            0 // execve succeeds; the frame patches make it "not return"
        }
        Err(crate::sched::SpawnError::NoSlot) => err::EAGAIN,
        Err(crate::sched::SpawnError::NotExecutable) => err::ENOEXEC,
        Err(crate::sched::SpawnError::ArgsTooBig) => err::E2BIG,
        Err(crate::sched::SpawnError::BadFd) => err::EBADF,
        // Linux reports a missing or unloadable interpreter as "the file was
        // not found", not as a malformed executable: the program itself was
        // fine, and it is the path it names that could not be followed.
        Err(crate::sched::SpawnError::NoInterpreter) => err::ENOENT,
        Err(crate::sched::SpawnError::Loop) => err::ELOOP,
        // The image was fine and the machine could not place it: Linux answers
        // an `execve` that cannot allocate with `ENOMEM` (`docs/notes/` §8.0.3).
        Err(crate::sched::SpawnError::OutOfMemory) => err::ENOMEM,
    }
}

/// `nanosleep(req, rem)` — req is a `struct timespec { tv_sec, tv_nsec }`.
///
/// The request is validated the way Linux validates it: the caller's `req`
/// must be readable and `tv_nsec` must stay below a billion. `rem` is never
/// written — nothing interrupts the sleep, and Linux writes the remaining
/// time only when it does.
pub(super) fn handle_nanosleep(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let req = args[0];
    // Linux's `get_timespec64` on a NULL request is `EFAULT`, not a successful
    // sleep of no time. Answering zero here told a caller that asked nothing
    // that it had waited - the one shape this ABI must never produce.
    if req == 0 {
        return err::EFAULT;
    }
    sleep_for_timespec(req, args[1], from_user)
}

/// `clock_nanosleep(clk_id, flags, req, rem)`.
///
/// The relative form (flags = 0) sleeps exactly as `nanosleep` does, whatever
/// clock it names: mpos keeps one clock. The **absolute** form
/// (`TIMER_ABSTIME`) is served on the wall clocks (`CLOCK_REALTIME`,
/// `CLOCK_TAI`, the realtime alarm clock) through the loop that follows a
/// settled clock, and on the clocks whose timeline is this kernel's counter
/// (`CLOCK_MONOTONIC`/`CLOCK_BOOTTIME`, the boottime alarm clock) as a fixed
/// deadline - a deadline already past returns at once on either kind.
///
/// The **raw** door follows Linux's negative errno convention (`-EINVAL`,
/// `-EINTR`). The positive error `clock_nanosleep(3)` documents belongs to the
/// C API, where the libc negates the kernel's value: measured raw on the host
/// (the cns-probe), `syscall(SYS_clock_nanosleep, 999, …)` answers -1 with
/// errno 22, while the libc function answers 22. Returning the positive form
/// from the kernel double-negates it - std's `thread::sleep` asserted
/// `left: -4, right: 4` on an interrupted sleep.
pub(super) fn handle_clock_nanosleep(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const TIMER_ABSTIME: usize = 0x1;
    let (clk_id, flags, req) = (args[0], args[1], args[2]);
    // A clock this kernel does not keep is `EINVAL` before anything else, the way
    // Linux answers it (measured: `clock_nanosleep(999, ...)` is `EINVAL`; only
    // the ids `clock_gettime` names are sleepable). The old handler discarded
    // `clk_id`, so a request to sleep on a nonexistent clock slept on the
    // default and answered `0` - a success for a clock never named. (Unrecognised
    // *flag* bits past `TIMER_ABSTIME` are ignored here and by Linux alike, per
    // the same measurement, so they need no gate.)
    // The class table, measured on the host (the cns-probe,
    // probe_cpu_nanosleep.c and probe_alarm_nanosleep.c, 7.3.x): the
    // REALTIME/MONOTONIC/BOOTTIME/TAI group sleeps; the process CPU clock
    // (`2`) sleeps the group's own CPU time, and its absolute form is served
    // too (a past instant returns at once); the **thread** CPU clock (`3`)
    // answers `EINVAL` for every form - measured, not "blocks for ever": even
    // a zero request and a clock named through `pthread_getcpuclockid` are
    // refused; the raw and coarse clocks (4..=6) answer `EOPNOTSUPP` ("this
    // clock exists, and it cannot sleep"); and the alarm pair (8, 9) is
    // `CAP_WAKE_ALARM`'s - served as its base clock with the bit, `EPERM`
    // without it. The refusal order is the host's: the thread clock's
    // `EINVAL` and a bogus id's `EINVAL` come before the request pointer
    // (`NULL` with either is still `EINVAL`), while the process clock's
    // `EFAULT` comes after the class is found served; and the alarm gate sits
    // **after** the request too (measured as uid 1000: a null pointer is
    // `EFAULT` and a malformed `tv_nsec` `EINVAL`, both before `EPERM`).
    match clk_id {
        0 | 1 | 2 | 7 | 8 | 9 | 11 => {}
        3 => return err::EINVAL,
        4..=6 => return err::EOPNOTSUPP,
        _ => return err::EINVAL,
    }
    // The pointer is read before the absolute form is judged, which is Linux's
    // order: `clock_nanosleep(0, TIMER_ABSTIME, NULL, ...)` is `EFAULT`, not a
    // refusal for the clock.
    if req == 0 {
        return err::EFAULT;
    }
    if clk_id == 2 {
        // `CLOCK_PROCESS_CPUTIME_ID`'s span is **CPU time**, so the wait is
        // run down by the group's own ticks rather than by the wall clock -
        // a different kind of deadline, and the reason this arm comes before
        // the flags judgement below.
        return sleep_for_cpu_timespec(req, flags & TIMER_ABSTIME != 0, args[3], from_user);
    }
    // The alarm pair is `CAP_WAKE_ALARM`'s, and the check sits where Linux's
    // does: after the request, before the clock's absolute form. With the
    // capability the timer sleeps on its base clock - `8` is wall time, `9`
    // boottime - which for the **relative** form is the same span every
    // relative sleep above takes, and for the absolute form is that clock's
    // own instant: `9` on the monotonic counter this kernel keeps, `8` on the
    // wall clock the loop below follows.
    if matches!(clk_id, 8 | 9)
        && !crate::sched::current_credentials().capable(crate::cred::CAP_WAKE_ALARM)
    {
        return alarm_nanosleep_gate(req, from_user);
    }
    if flags & TIMER_ABSTIME != 0 {
        // The wall clocks' absolute form names a wall instant, and this
        // kernel keeps a sleep that follows a settled clock now
        // ([`sleep_until_wall_timespec`], Linux's `clock_nanosleep` on a
        // realtime hrtimer). The monotonic pair and the boottime alarm clock
        // name instants on the counter the wait is measured against.
        if matches!(clk_id, 0 | 8 | 11) {
            return sleep_until_wall_timespec(req, from_user);
        }
        if !matches!(clk_id, 1 | 7 | 9) {
            return err::EINVAL;
        }
        return sleep_until_timespec(req, from_user);
    }
    // `clock_nanosleep(clk_id, flags, req, rem)` - the remainder rides in the
    // fourth argument, one along from `nanosleep`'s.
    sleep_for_timespec(req, args[3], from_user)
}

/// The alarm pair's capability gate on `clock_nanosleep`, judged where Linux
/// judges it: **after** the request (measured as uid 1000 on the host, the
/// `probe_alarm_nanosleep.c` probe: `NULL` is `EFAULT` and a malformed
/// `tv_nsec` is `EINVAL`, both before `EPERM`), and before the clock's own
/// absolute form. The valid request answers `EPERM`; the caller that holds
/// `CAP_WAKE_ALARM` never reaches this door and is served by the base clock.
fn alarm_nanosleep_gate(req: usize, from_user: bool) -> isize {
    if !buffer_ok(req, 16, false, from_user) {
        return err::EFAULT;
    }
    let (tv_sec, tv_nsec) = unsafe {
        (
            (req as *const i64).read_unaligned(),
            ((req + 8) as *const i64).read_unaligned(),
        )
    };
    // The same validator the relative sleep uses: a negative second or a
    // `tv_nsec` outside `[0, 1e9)` is `EINVAL`.
    if let Err(e) = abi::nanosleep_ms(tv_sec, tv_nsec) {
        return e;
    }
    err::EPERM
}

/// `clock_nanosleep`'s absolute form on the clocks whose timeline is this
/// kernel's counter - `CLOCK_MONOTONIC`, `CLOCK_BOOTTIME`, and the boottime
/// alarm clock's base: `tv_sec`/`tv_nsec` name the instant, not a span, and a
/// deadline already past returns at once (measured on the host: a past
/// absolute deadline answers 0). `rem` is **unused** under `TIMER_ABSTIME` -
/// Linux's contract - so an interrupted wait writes nothing back.
fn sleep_until_timespec(req: usize, from_user: bool) -> isize {
    if !buffer_ok(req, 16, false, from_user) {
        return err::EFAULT;
    }
    let (tv_sec, tv_nsec) = unsafe {
        (
            (req as *const i64).read_unaligned(),
            ((req + 8) as *const i64).read_unaligned(),
        )
    };
    // Linux's `timespec64_valid`: a negative second or a nanosecond outside
    // `[0, 1e9)` is `EINVAL` before the deadline is compared.
    if tv_sec < 0 || !(0..1_000_000_000).contains(&tv_nsec) {
        return err::EINVAL;
    }
    let deadline = (tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(tv_nsec as u64);
    if deadline <= crate::hal::since_boot_nanos() {
        return 0;
    }
    match crate::sched::block_until_nanos(|| false, deadline) {
        crate::sched::WaitEnd::Interrupted => err::EINTR,
        _ => 0,
    }
}

/// `clock_nanosleep`'s absolute form on the **wall** clocks
/// (`CLOCK_REALTIME`, `CLOCK_TAI`, and the realtime alarm clock's base): the
/// caller names an instant on a clock `settimeofday` can move, so the wait
/// keeps the instant and recomputes its deadline when the clock is set
/// (Linux's realtime hrtimer). A forward set past the instant ends the sleep
/// at once; a backward one pushes it out by the span the clock took away.
/// `rem` is unused under `TIMER_ABSTIME`, the same contract the monotonic
/// absolute form has.
fn sleep_until_wall_timespec(req: usize, from_user: bool) -> isize {
    if !buffer_ok(req, 16, false, from_user) {
        return err::EFAULT;
    }
    let (tv_sec, tv_nsec) = unsafe {
        (
            (req as *const i64).read_unaligned(),
            ((req + 8) as *const i64).read_unaligned(),
        )
    };
    if tv_sec < 0 || !(0..1_000_000_000).contains(&tv_nsec) {
        return err::EINVAL;
    }
    let instant = (tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(tv_nsec as u64);
    match crate::sched::sleep_until_wall(instant) {
        crate::sched::WaitEnd::Interrupted => err::EINTR,
        _ => 0,
    }
}

/// `clock_nanosleep` on `CLOCK_PROCESS_CPUTIME_ID`: the span is **CPU time**,
/// so it is run down by the group's own `utime + stime` rather than by the
/// wall clock.
///
/// Measured on the host (the `probe_cpu_nanosleep.c` probe, 7.3.x): a 20 ms
/// relative request returns 0 after the group (a burning sibling thread)
/// spent that much CPU; an absolute instant already past returns 0 at once; a
/// future one waits for the CPU to reach it; and a signal ends the wait with
/// `EINTR`, `rem` carrying the CPU time still owed for a **relative** request
/// (measured `4.0068 s` of a 5 s request a second in) but left untouched for
/// an absolute one (measured: a 7.777777777 s sentinel came back unchanged).
/// The thread clock is refused `EINVAL` by [`handle_clock_nanosleep`]'s class
/// table before this function can be reached.
///
/// The conversion to the kernel's tick is `abi::timespec_ticks` - valid, and
/// rounded **up** - because the CPU clock's own readings are whole ticks:
/// there is no sub-tick CPU time to name, and rounding down would sleep short
/// of what the caller asked for.
fn sleep_for_cpu_timespec(req: usize, absolute: bool, rem: usize, from_user: bool) -> isize {
    if !buffer_ok(req, 16, false, from_user) {
        return err::EFAULT;
    }
    let (tv_sec, tv_nsec) = unsafe {
        (
            (req as *const i64).read_unaligned(),
            ((req + 8) as *const i64).read_unaligned(),
        )
    };
    let value_ticks = match abi::timespec_ticks(tv_sec, tv_nsec, crate::hal::TICK_HZ as u64) {
        Ok(ticks) => ticks,
        Err(e) => return e,
    };
    let now = || {
        let (utime, stime, _, _) = crate::sched::current_cpu_ticks();
        utime.saturating_add(stime)
    };
    let current = now();
    let target = if absolute {
        value_ticks
    } else {
        current.saturating_add(value_ticks)
    };
    // A past absolute instant and a zero span are both "already there".
    if target <= current {
        return 0;
    }
    match crate::sched::sleep_until_process_cpu(target) {
        crate::sched::WaitEnd::Interrupted => {
            if !absolute && rem != 0 {
                if !buffer_ok(rem, 16, true, from_user) {
                    return err::EFAULT;
                }
                let left = target.saturating_sub(now());
                let left_ns = left.saturating_mul(crate::hal::ns_per_tick());
                let (sec, nsec) = (left_ns / 1_000_000_000, left_ns % 1_000_000_000);
                unsafe {
                    (rem as *mut i64).write_unaligned(sec as i64);
                    ((rem + 8) as *mut i64).write_unaligned(nsec as i64);
                }
            }
            err::EINTR
        }
        _ => 0,
    }
}

/// Sleep out the `struct timespec` at `req`, with Linux's validation: the
/// pointer must be readable and `tv_nsec` must stay below a second.
///
/// A catchable signal ends the sleep with `EINTR`, and `rem` - when the caller
/// left one - is handed the time that was *left*, which is the whole reason the
/// call takes a second pointer. Measured on Linux: a 5 s `nanosleep` with a
/// `SIGALRM` at 100 ms answers `-1/EINTR` at 100 ms with `rem` holding about
/// 4.9 s, and it does so whether or not the disposition has `SA_RESTART` -
/// `nanosleep` is on `signal(7)`'s never-restarted list, so it is the `rem`
/// rather than a rewind that makes a retry cheap. Missing it is visible in
/// musl, whose `sleep()` is `nanosleep(&ts, &ts)` in a loop: without the
/// remainder, every signal doubles the sleep the caller asked for.
///
/// The remaining-time write is validated at the moment it happens, not up
/// front, which is Linux's order too: a `rem` nobody could write is not an
/// error until there is something to put in it, and then the failing copy is
/// what comes back (`EFAULT`).
fn sleep_for_timespec(req: usize, rem: usize, from_user: bool) -> isize {
    if !buffer_ok(req, 16, false, from_user) {
        return err::EFAULT;
    }
    let (tv_sec, tv_nsec) = unsafe {
        (
            (req as *const i64).read_unaligned(),
            ((req + 8) as *const i64).read_unaligned(),
        )
    };
    // The `tv_nsec < 1s` check and the truncate-to-milliseconds fold are the
    // man page's contract, spelled in `abi` - nanosleep truncates where
    // ppoll rounds up, and that distinction lives in the one place.
    let total_ms = match abi::nanosleep_ms(tv_sec, tv_nsec) {
        Ok(ms) => ms,
        Err(e) => return e,
    };
    if total_ms == 0 {
        return 0;
    }
    // Nanoseconds, not ticks: Linux's `nanosleep` does not round the duration up
    // to a timer period, and this machine can now end a wait between ticks
    // (`docs/notes/` §10.7). The deadline is absolute so the `rem` an
    // interrupted sleep reports is the part of *this* wait still to run.
    let total_ns = total_ms.saturating_mul(1_000_000);
    let deadline = crate::hal::since_boot_nanos().saturating_add(total_ns);
    match crate::sched::block_until_nanos(|| false, deadline) {
        crate::sched::WaitEnd::Interrupted => {
            if rem != 0 {
                if !buffer_ok(rem, 16, true, from_user) {
                    return err::EFAULT;
                }
                let left = deadline.saturating_sub(crate::hal::since_boot_nanos());
                let (sec, nsec) = (left / 1_000_000_000, left % 1_000_000_000);
                unsafe {
                    (rem as *mut i64).write_unaligned(sec as i64);
                    ((rem + 8) as *mut i64).write_unaligned(nsec as i64);
                }
            }
            err::EINTR
        }
        // The clock ran out: the condition is never true, so the only other
        // ending is the deadline itself.
        _ => 0,
    }
}

/// `fork()` — duplicate the calling process.
///
/// The child returns 0 from this call and the parent gets the child's pid; both
/// carry on from the instruction after the `syscall`. `regs_ptr` is the gate's
/// register frame, and it is the whole reason this handler needs it: the child
/// must resume with exactly the caller's registers, so the kernel has to
/// reconstruct that file and hand it to the new task.
///
/// A null frame means the call did not come through the `syscall` gate (the
/// kernel's own in-process tests, for instance), and there is no register file
/// to resume from; that is an honest `EINVAL` rather than a half-made child.
///
/// `vfork` reaches this same handler and is answered as a `fork`. That is a
/// divergence in one visible respect only: Linux suspends the calling process
/// until the child execs or exits, and this does not. Everything else holds - the
/// child is a real process with its own image, and the `fork`-then-`execve` pair
/// every `vfork` user writes behaves identically. Suspending the parent is a
/// scheduling feature for an optimisation this kernel does not make (there is no
/// page-table sharing to avoid), so there is nothing to gain by faking it.
pub(super) fn handle_fork(nr: u64, _args: [usize; ARG_COUNT], regs_ptr: *mut ()) -> isize {
    // SAFETY: the caller hands the gate's own frame for this task, which is the
    // contract `hal::user_context` documents.
    let ctx = match unsafe { crate::hal::user_context(regs_ptr, 0) } {
        Some(ctx) => ctx,
        None => return err::EINVAL,
    };
    let child = if nr == super::nr::VFORK {
        crate::sched::vfork(&ctx)
    } else {
        crate::sched::fork(&ctx)
    };
    if child <= 0 {
        return child;
    }
    tell_tracer_of_child(regs_ptr);
    // The scheduler's door already answered the child's number **in the
    // caller's namespace** - what a `wait` will report and what `kill`
    // accepts (`crate::sched::fork`'s tail). Converting again here read the
    // number as a slot: inside a pid namespace a live task at that slot turned
    // the answer into *its* number, and the parent's `wait` for the child it
    // had just made resolved a stranger (`docs/notes/` §8.0.58).
    child
}

/// Tell the tracer, if there is one, that this task has just made a child.
///
/// The `(event, message)` pair is what the scheduler recorded at the creation,
/// taken once - see `sched::attach_new_child`, which also stops the child
/// before it can run. The *stop* is raised here rather than at the creation
/// because a stop is a change to the registers this task will return through,
/// and the frame those live in is reachable only from the syscall layer. Doing
/// it here also puts it in the right place in the call: `PTRACE_EVENT_CLONE`
/// belongs inside the `clone` that caused it, and the call's ordinary exit stop
/// still follows, exactly as it does after an exec trap.
fn tell_tracer_of_child(regs_ptr: *mut ()) {
    if regs_ptr.is_null() {
        return;
    }
    let Some((event, child)) = crate::sched::take_pending_event(crate::sched::current()) else {
        return;
    };
    let mut regs = capture_frame(regs_ptr, 0);
    crate::sched::fork_trap(&mut regs, event, child);
    apply_frame(regs_ptr, &regs);
}

/// `clone(flags, child_stack, parent_tid, child_tid, tls)` — create a process or
/// a thread.
///
/// On x86_64 the arguments arrive as: `rdi` = flags, `rsi` = the child's stack,
/// `rdx` = where the parent wants the child's tid written, `r10` = where the
/// child wants its own tid written, `r8` = the child's TLS descriptor.
///
/// The call is `fork` with knobs: `fork` is `clone` with a zero flag word, and
/// each set bit names a part of the caller the child should *share* instead of
/// copying. The flag word is checked the way Linux checks it - an unknown bit,
/// or a combination whose pieces need each other (`CLONE_THREAD` implies
/// `CLONE_SIGHAND`, which implies `CLONE_VM`), is `EINVAL` before anything is
/// created.
///
/// A process-shaped request - anything without `CLONE_THREAD` - is built here in
/// full: the child returns from the call with 0 in `rax` on the stack the caller
/// chose, with the tid writes and the TLS the flags name. `CLONE_THREAD` asks for
/// a thread and is served: the scheduler gives it the parent's `Mm` (a counted
/// share of one address space, `spawn_thread`), which is the reference counting
/// this comment used to say was missing. `CLONE_VM` without `CLONE_THREAD` is the
/// spawn shape - see [`crate::sched::clone`].
#[allow(clippy::too_many_lines)]
pub(super) fn handle_clone(args: [usize; ARG_COUNT], regs_ptr: *mut ()) -> isize {
    handle_clone_impl(args, regs_ptr)
}

fn handle_clone_impl(args: [usize; ARG_COUNT], regs_ptr: *mut ()) -> isize {
    let (flags, child_stack, parent_tid, child_tid, tls) =
        (args[0], args[1], args[2], args[3], args[4]);

    // The flag word is checked before anything is created: the low byte is
    // the child's exit signal rather than a flag (a word like
    // `CLONE_VM|CLONE_VFORK|SIGCHLD` - exactly what a libc's `posix_spawn`
    // passes - carries a plain signal number in it), the known bits are the
    // ones this kernel understands, the THREAD⇒SIGHAND⇒VM dependency chain
    // holds, and a tid flag without a place to write the tid is refused.
    // All of it is the clone(2) man page's contract, spelled in `abi` and
    // tested on the host.
    let (exit_signal, flags) = match abi::validate_clone_flags(flags, parent_tid, child_tid) {
        Ok(split) => split,
        Err(e) => return e,
    };
    // `CLONE_CHILD_CLEARTID` names the word the child zeroes at its exit, and
    // that writer runs with the task table borrowed. The check above asked
    // whether the caller's mapping *permits* the write; this brings the page
    // in, before the child's address space is copied, so the exit write never
    // has to ask a frame-backed object for bytes under the borrow
    // (`docs/notes/` §3.126).
    if flags & crate::abi::CLONE_CHILD_CLEARTID != 0 {
        crate::sched::prefault_clear_tid(child_tid, true);
    }
    // A fork child is announced by its parent's `wait`, not by a signal, so the
    // byte is not *delivered* on a death here - that half stays named in
    // `docs/uapi/` §5.2. It is not discarded either: it is the child's *kind*,
    // and `wait`'s `__WCLONE`/`__WALL` bits read it back at the other end, where
    // a "clone" child (born to report nothing or something other than
    // `SIGCHLD`) is `ECHILD` to a wait that did not ask for one
    // (`sched::ChildKind`, measured in `docs/notes/probes/probe_wclone.c`).
    // `CLONE_THREAD` is the one word whose byte is not a statement about a
    // waitable child - Linux rewrites it away, and a thread here is not its
    // creator's child at all - so the thread door's own literal sets that one.

    // SAFETY: the caller hands the gate's own frame for this task.
    let ctx = match unsafe { crate::hal::user_context(regs_ptr, 0) } {
        Some(ctx) => ctx,
        None => return err::EINVAL,
    };

    // A thread's stack is its own, so `child_stack` picks where it starts; a
    // process ignores the argument and returns from the call on its own stack,
    // exactly as `fork` does.
    // The child's mount namespace first: its copy is the heaviest creation
    // here (every mount record the parent holds, and a place in the machine's
    // live set), and a refusal must happen before any other object or task
    // slot exists. `MountTable::copy` adopts it in the parent's user
    // namespace, which is the owner the copy has always had on this door.
    let mnt_ns = if flags & crate::abi::CLONE_NEWNS != 0 {
        let current = crate::sched::current_mount_table();
        let copied = match current {
            Some(table) => table.copy(crate::sched::current_user_ns()),
            None => crate::vfs::mount::machine_table().copy(crate::sched::current_user_ns()),
        };
        match copied {
            Ok(table) => Some(table),
            Err(crate::vfs::mount::CopyRefusal::Namespaces) => return crate::err::ENOSPC,
            Err(crate::vfs::mount::CopyRefusal::Memory) => return crate::err::ENOMEM,
        }
    } else {
        None
    };
    // The child's IPC namespace, first because it is the one creation here that
    // has a **live** ceiling and can refuse: Linux's answer at its own ceiling
    // is `ENOSPC`, measured through both doors (`probe_ipcns_limit.c`). Making
    // it before the net namespace means a net refusal below drops this object
    // and returns its place, so neither door leaks a reservation.
    let ipc_ns = if flags & crate::abi::CLONE_NEWIPC != 0 {
        match crate::vfs::ns::IpcNs::fresh(crate::sched::current_user_ns()) {
            Some(ns) => Some(ns),
            None => return crate::err::ENOSPC,
        }
    } else {
        None
    };
    // A fresh network namespace for the child. Inherited descriptors are no
    // problem: a socket remembers the stack it was made in (`net`'s `HOMES`), so
    // one the child inherits goes on working against *that* stack, exactly as it
    // does on Linux. Minted here rather than in the scheduler, because making a
    // namespace means naming `net` and `sched` must not (see `Task::net_ns`).
    let net_ns = if flags & crate::abi::CLONE_NEWNET != 0 {
        // Made by the calling task, so owned by the user namespace it stands in.
        let Some(id) = crate::net::mint_namespace(crate::sched::current_user_ns()) else {
            return crate::err::ENOMEM;
        };
        Some(id)
    } else {
        None
    };
    let request = crate::sched::CloneRequest {
        exit_signal: exit_signal as u8,
        flags,
        child_stack,
        child_tid,
        tls,
        net_ns,
        ipc_ns,
        mnt_ns,
        // `clone(2)` has no cgroup descriptor argument: Linux accepts the bit
        // in the flag word and ignores it, so the child is placed where its
        // parent is grouped (`validate_clone_flags` keeps the bit known for
        // exactly that reason).
        cgroup: None,
    };
    let child = crate::sched::clone(&ctx, request);
    if child < 0 {
        return child;
    }
    // The number this door answers with, and the one `CLONE_PARENT_SETTID`
    // stores, are the same question: the child's pid **in the caller's**
    // namespace. Measured on a current host (`docs/notes/probes/probe_pid_numbers.c`):
    // a `clone(CLONE_NEWPID|CLONE_PARENT_SETTID)` child is `1` to itself, the
    // parent's word says the parent's number for it, and a `wait4(-1)` reports
    // that same number - so all three agree, which is what lets one door's
    // answer be used in another's call. The scheduler's door already answered
    // it once; a second conversion reads the number as a slot
    // (`docs/notes/` §8.0.58).
    let number = child;
    if flags & nr::CLONE_PARENT_SETTID != 0 {
        unsafe { (parent_tid as *mut i32).write_unaligned(number as i32) };
    }
    // The tracer announcement is a no-op for a task no tracer has touched,
    // which is every task on a machine without one: `tell_tracer_of_child`
    // finds no pending event and returns.
    tell_tracer_of_child(regs_ptr);
    number
}

/// `clone3(args, size)` - `clone` with an extensible argument struct, and the
/// one door `CLONE_PIDFD` is spelled through.
///
/// The measured contract (the probe_clone3.c/probe_clone3b.c/probe_clone3c.c/probe_clone3d.c/probe_clone3e.c/probe_clone3f.c/probe_clone3g.c probes, Linux
/// 7.2.11), with the rules themselves spelled in [`abi::clone3_verdict`]:
///
/// * `size` decides how much of the struct is read, and it is decided *before*
///   the pointer: a bogus pointer with `size = 8` is `EINVAL`, with `size = 64`
///   it is `EFAULT`. A `size` past the struct's last version is allowed only
///   while every byte past it is zero, which is `E2BIG` otherwise.
/// * the struct's `stack` is the **base** of the child's stack, not the top
///   `clone(2)` names: the child starts at `stack + stack_size`. Both fields are
///   set or neither is; a fork-shaped call with neither inherits the caller's
///   stack pointer.
/// * the `exit_signal` is a field of its own (0 through 64), so unlike
///   `clone(2)` there is no low byte to split off the flag word.
/// * `CLONE_PIDFD` delivers the new child's descriptor through the struct's
///   `pidfd` field, so the caller gets the process and a name for it in one
///   call - the pid-reuse window between a returned pid and a later
///   `pidfd_open` does not exist. The descriptor is the same one
///   [`handle_pidfd_open`] mints (one helper, so the two doors cannot
///   disagree), and a child whose descriptor cannot be delivered is killed
///   rather than left without a name.
/// * a bad `parent_tid` pointer is *not* an error: Linux's `put_user` result is
///   ignored (a pointer of `1` starts the child and answers success), so this
///   writes when the destination is writable and skips it otherwise.
pub(super) fn handle_clone3(args: [usize; ARG_COUNT], regs_ptr: *mut (), from_user: bool) -> isize {
    let (uargs, size) = (args[0], args[1]);

    let read_len = match abi::clone3_read_len(size) {
        Ok(read_len) => read_len,
        Err(e) => return e,
    };
    if !buffer_ok(uargs, read_len, false, from_user) {
        return err::EFAULT;
    }
    // The bytes past the last version this kernel knows must be zero. They are
    // read - Linux's `copy_struct_from_user` reads them too - so an unreadable
    // one is `EFAULT` and a nonzero one is `E2BIG`. Walked in `MAX_IO` chunks so
    // the page check above can bound each one.
    if size > abi::CLONE_ARGS_SIZE_VER2 {
        let mut at = abi::CLONE_ARGS_SIZE_VER2;
        while at < size {
            let chunk = (size - at).min(crate::uaccess::MAX_IO);
            let Some(ptr) = uargs.checked_add(at) else {
                return err::EFAULT;
            };
            if !buffer_ok(ptr, chunk, false, from_user) {
                return err::EFAULT;
            }
            for i in 0..chunk {
                if unsafe { *(ptr as *const u8).add(i) } != 0 {
                    return err::E2BIG;
                }
            }
            at += chunk;
        }
    }
    // The struct's own 88 bytes, zero-filled where the caller's `size` stopped:
    // that zero-fill is what makes an older caller's absent fields read as the
    // defaults Linux's `copy_struct_from_user` gives them.
    let mut bytes = [0u8; abi::CLONE_ARGS_SIZE_VER2];
    unsafe {
        core::ptr::copy_nonoverlapping(uargs as *const u8, bytes.as_mut_ptr(), read_len);
    }
    let plan = match abi::clone3_verdict(&abi::CloneArgs::from_bytes(&bytes)) {
        Ok(plan) => plan,
        Err(e) => return e,
    };
    // `clone3`'s tid fields are not checked the way `clone(2)`'s are: the
    // struct is read and a destination the caller cannot write is left to fail
    // its own `put_user`, as Linux leaves it. A destination the caller *can*
    // write is still the word the child zeroes at its exit, and that writer
    // runs with the task table borrowed - so bring the page in here, where a
    // fault may sleep and may read the file behind a mapping (`docs/notes/`
    // §3.126).
    if plan.flags & nr::CLONE_CHILD_CLEARTID != 0 {
        crate::sched::prefault_clear_tid(plan.child_tid, from_user);
    }
    // `CLONE_PIDFD` writes the descriptor through the struct, so its
    // destination is asked about before anything is created: a caller that
    // cannot receive it is refused rather than left with a child it has no name
    // for. (`pidfd = 0` was already `EFAULT` in the verdict, which is where
    // Linux's own failed write lands.)
    let wants_pidfd = plan.flags & nr::CLONE_PIDFD != 0;
    if wants_pidfd && !buffer_ok(plan.pidfd, 4, true, from_user) {
        return err::EFAULT;
    }
    // `CLONE_INTO_CGROUP`: the descriptor names the group the child is born
    // in, so it is resolved *here* - the file table is this layer's, and the
    // tree's own answer (which groups a descriptor may name, and who may
    // attach a task to one) is `cgroupfs`'s. Asked after the field rules and
    // the pidfd destination above, which is the order the measurements show:
    // a bad descriptor beside `exit_signal = 99` is `EINVAL`, and beside
    // `pidfd = 0` it is `EFAULT` (`docs/notes/probes/probe_clone3_order.c`).
    let cgroup = if plan.flags & nr::CLONE_INTO_CGROUP != 0 {
        let file = match crate::sched::current_fds().clone_at(plan.cgroup as i32) {
            Ok(file) => file,
            // No such descriptor: Linux's `fget` refusal, before the node is
            // even looked at.
            Err(_) => return err::EBADF,
        };
        match crate::vfs::cgroupfs::clone_target(&file.inode()) {
            Ok(group) => Some(group),
            // `EBADF` for a node that is not a group directory, `ENOENT` for a
            // group that is gone or hidden, `EACCES` from the attach
            // permission - each the tree's own word, mapped where every other
            // `VfsError` in this file is.
            Err(e) => return err_of(e),
        }
    } else {
        None
    };

    // SAFETY: the caller hands the gate's own frame for this task.
    let ctx = match unsafe { crate::hal::user_context(regs_ptr, 0) } {
        Some(ctx) => ctx,
        None => return err::EINVAL,
    };
    // The mount namespace first, for the reason `handle_clone` gives: its copy
    // is the heaviest creation and can be refused, so the refusal must come
    // before any other object or task slot exists.
    let mnt_ns = if plan.flags & crate::abi::CLONE_NEWNS != 0 {
        let current = crate::sched::current_mount_table();
        let copied = match current {
            Some(table) => table.copy(crate::sched::current_user_ns()),
            None => crate::vfs::mount::machine_table().copy(crate::sched::current_user_ns()),
        };
        match copied {
            Ok(table) => Some(table),
            Err(crate::vfs::mount::CopyRefusal::Namespaces) => return crate::err::ENOSPC,
            Err(crate::vfs::mount::CopyRefusal::Memory) => return crate::err::ENOMEM,
        }
    } else {
        None
    };
    // The IPC namespace next, for the reason `handle_clone` gives: it is the
    // creation with a live ceiling and `ENOSPC` as its refusal, and a later net
    // refusal drops it rather than leaking the place.
    let ipc_ns = if plan.flags & crate::abi::CLONE_NEWIPC != 0 {
        match crate::vfs::ns::IpcNs::fresh(crate::sched::current_user_ns()) {
            Some(ns) => Some(ns),
            None => return crate::err::ENOSPC,
        }
    } else {
        None
    };
    // A fresh network namespace for the child, made here for the same reason
    // `handle_clone` makes it: naming `net` belongs to this layer, not `sched`.
    let net_ns = if plan.flags & crate::abi::CLONE_NEWNET != 0 {
        let Some(id) = crate::net::mint_namespace(crate::sched::current_user_ns()) else {
            return crate::err::ENOMEM;
        };
        Some(id)
    } else {
        None
    };
    let request = crate::sched::CloneRequest {
        exit_signal: plan.exit_signal,
        flags: plan.flags,
        child_stack: plan.child_stack,
        child_tid: plan.child_tid,
        tls: plan.tls,
        net_ns,
        ipc_ns,
        mnt_ns,
        cgroup,
    };
    let child = crate::sched::clone(&ctx, request);
    if child < 0 {
        return child;
    }
    // The answer and the `CLONE_PARENT_SETTID` word: both the child's number in
    // the **caller's** namespace (`clone`'s tail carries the measurement). The
    // scheduler's door answered it once; converting again would read the
    // number as a slot (`docs/notes/` §8.0.58).
    let number = child;

    // `CLONE_PARENT_SETTID`: the child's number goes into the caller's memory,
    // before the child has run. A destination the caller cannot write is skipped
    // rather than refused - Linux ignores the failed `put_user`.
    if plan.flags & nr::CLONE_PARENT_SETTID != 0
        && plan.parent_tid != 0
        && buffer_ok(plan.parent_tid, 4, true, from_user)
    {
        unsafe { (plan.parent_tid as *mut i32).write_unaligned(number as i32) };
    }
    // `CLONE_PIDFD`: the descriptor is minted after the child exists, because a
    // pidfd names a task that is there - and it is written before this returns,
    // so the caller has one name for the child and no window in which the number
    // could have been reused.
    // The field is only a destination when the flag names it: a nonzero `pidfd`
    // without `CLONE_PIDFD` is Linux's to ignore, and the pin checks that it is
    // left untouched.
    if wants_pidfd {
        let Some(id) = pid_task(child as isize) else {
            return err::ESRCH;
        };
        match pidfd_for_task(id, 0) {
            Ok(fd) => unsafe { (plan.pidfd as *mut i32).write_unaligned(fd) },
            Err(e) => {
                // Linux kills the child when it cannot hand the descriptor over.
                // The caller reaps it through the ordinary `wait`, so this is a
                // process it can see and not one it was never told about.
                let _ = crate::sched::send_signal(id, crate::sched::signal::SIGKILL);
                return e;
            }
        }
    }
    // The tracer announcement is a no-op for a task no tracer has touched: the
    // same call the legacy door makes, so a tracer watching `PTRACE_O_TRACEFORK`
    // sees a `clone3` child the way it sees a `fork` one.
    tell_tracer_of_child(regs_ptr);
    number
}

/// Send a signal to a process, or to a whole process group. Used by `kill`.
///
/// `tkill` has its own door ([`handle_tkill`]): it names a thread and this one
/// names a process, and the two numbers outlive their threads differently.
///
/// Linux reads the id's *sign*: a positive value names one process, -1 names
/// every process the caller may signal, any other negative value names a
/// group by number, and zero names the caller's group. A shell leans on the
/// negative case to stop a job - and on the signal-0 case, which delivers
/// nothing and only asks whether the target is there.
///
/// The -1 case is the one that is *not* a group (`kill_every_process` carries
/// the measured set), and it is why the two negative shapes are answered by
/// two different questions rather than one: a group is one authority, and the
/// whole machine is a set of them.
pub(super) fn handle_kill(args: [usize; ARG_COUNT]) -> isize {
    let (id, sig) = (args[0] as isize, args[1]);
    if sig > crate::sched::signal::MAX_SIGNAL as usize {
        return err::EINVAL;
    }
    match id {
        // `kill(-1)`: every process the caller may signal, not a group. The
        // two shapes are different questions - a group is one authority, the
        // machine is a set of them - which is why this arm is first.
        -1 => kill_every_process(sig),
        n if n < 0 => {
            // A group number is a *pid* number in the caller's namespace -
            // the number of the process that leads the group - so it is
            // resolved there too and the group is the one that task leads.
            let Some(leader) = pid_task(n.unsigned_abs() as isize) else {
                return err::ESRCH;
            };
            match crate::sched::pgid_of(leader) {
                Some(pgid) => kill_group(pgid, sig),
                None => err::ESRCH,
            }
        }
        0 => kill_group(crate::sched::current_pgid(), sig),
        n => {
            // A positive number names a **process**, and a process outlives the
            // thread that carries its number: `named_process` answers the live
            // thread to put the copy on, or `Gone` when the group is a zombie
            // whose number is still owned. Resolving the slot and then asking
            // `send_signal` is what made this door answer `ESRCH` for a
            // leaderless group whose worker was parked - the shape that left a
            // program unable to kill the group it had just orphaned, measured
            // as `kill(6, 0) = -1 errno=3` where Linux answers 0
            // (`docs/notes/` §6.77e).
            let Some(named) = crate::sched::named_process(n as u32) else {
                return err::ESRCH;
            };
            // Who may signal whom is one rule, shared with `tgkill`'s other
            // half and with the two doors that carry a record. Measured on a
            // current host first (the probe_killperm.c probe): uid 1000's
            // `kill(1, 0)` is `EPERM`, while its own child's is 0. Asked about
            // the slot the number resolved to, because a zombie's credentials
            // are still its own.
            if !crate::sched::may_signal(sig as u8, named.slot()) {
                return err::EPERM;
            }
            match named {
                // The number is owned and nothing is left to take a copy: a
                // success to the sender, which is Linux's answer for a zombie
                // (`kill(<zombie>, 0) = 0`, measured) and for a group leader
                // that exited under a live group.
                crate::sched::Named::Gone(_) => 0,
                crate::sched::Named::Thread(target) => {
                    // `send_signal` would put the copy on `target`'s own pending
                    // set whatever its mask says - and `target` is the *leader*
                    // whenever the leader is alive, so a leader that blocks the
                    // signal kept the only copy while a worker parked in a futex
                    // was never woken (measured on this machine: the handler
                    // never ran and both threads stayed parked,
                    // `docs/notes/` §2.12). A `kill` names a process, and Linux
                    // hands a process-directed signal to a thread that may take
                    // it.
                    let group = crate::sched::thread_group_of(target).unwrap_or(target);
                    if crate::sched::send_signal_process(group, sig as u8) {
                        0
                    } else {
                        err::ESRCH
                    }
                }
            }
        }
    }
}

/// `tkill(tid, sig)` — a signal to one thread, named by its own number.
///
/// The same two arguments as `kill`, and a different question: `kill` names a
/// process and reaches whichever thread of it can take the copy, while `tkill`
/// names a thread and a thread's number dies with the thread - except when that
/// thread leads the group, whose number is the group's number and outlives it.
/// Both halves are measured on a current host
/// (`docs/notes/probes/probe_kill_leaderless.c`, Linux 7.2.11): `tkill(<dead leader>,
/// 0)` = 0 with the surviving worker's handler never running, `tkill(<dead
/// worker>, 0)` = -1 `ESRCH` whether that thread waits to be joined or has been.
///
/// It is a separate door from `kill`'s for exactly that reason. Sharing one
/// made this machine answer `ESRCH` for a dead leader's number where Linux
/// answers 0, and - worse - would have delivered a thread-aimed copy to a
/// sibling the caller did not name (`docs/notes/` §6.77e).
pub(super) fn handle_tkill(args: [usize; ARG_COUNT]) -> isize {
    let (tid, sig) = (args[0] as isize, args[1]);
    if sig > crate::sched::signal::MAX_SIGNAL as usize {
        return err::EINVAL;
    }
    let Some(named) = crate::sched::named_thread(tid as u32) else {
        return err::ESRCH;
    };
    if !crate::sched::may_signal(sig as u8, named.slot()) {
        return err::EPERM;
    }
    match named {
        crate::sched::Named::Gone(_) => 0,
        crate::sched::Named::Thread(target) => {
            // `SI_TKILL`, not `SI_USER`: the code names which door raised the
            // signal, and a receiver reads it. Measured on 7.3.4
            // (the t4.c probe): `tgkill(self)` and `tkill(self)`
            // arrive as -6 while `kill(self)` is 0. This kernel answered 0 for
            // all of them, so a receiver could not tell the doors apart.
            if crate::sched::send_signal_tkill(target, sig as u8) {
                0
            } else {
                err::ESRCH
            }
        }
    }
}

/// `kill(-1)`'s branch: every process the caller may signal, rather than one
/// group. `crate::sched::send_signal_every_process` owns the set and carries
/// the measurement (`docs/notes/probes/probe_kill_neg1.c`, Linux 7.2.11), and the
/// two answers this door adds are Linux's:
///
/// * `ESRCH` when there was no candidate at all - a lone caller reads it
///   (measured), which is a set question and not an existence one;
/// * 0 as soon as one process was a candidate, **even if** the signal it took
///   was discarded by that process's own disposition or by the namespace-init
///   rule, because `kill` reports delivery and not effect. A target outside
///   the caller's authority is skipped inside the loop and never answers
///   `EPERM`: Linux's `kill_something_info` counts it and carries on.
fn kill_every_process(sig: usize) -> isize {
    match crate::sched::send_signal_every_process(sig as u8) {
        crate::sched::GroupSend::NoGroup => err::ESRCH,
        // `Refused` cannot come out of this door: a member the caller may not
        // signal is skipped rather than deciding the call.
        crate::sched::GroupSend::Refused | crate::sched::GroupSend::Delivered => 0,
    }
}

/// `kill`'s group branch, where a group is not one authority: a member the
/// caller may not signal is skipped rather than turning the whole call into
/// `EPERM`, which is Linux's `kill_pgrp`. The three answers are three errnos:
/// no group at all, no member this caller may signal, and at least one it may.
fn kill_group(pgid: crate::sched::TaskId, sig: usize) -> isize {
    match crate::sched::send_signal_group_checked(pgid, sig as u8) {
        crate::sched::GroupSend::NoGroup => err::ESRCH,
        crate::sched::GroupSend::Refused => err::EPERM,
        crate::sched::GroupSend::Delivered => 0,
    }
}

/// `pidfd_open(pid, flags)` — a descriptor that names a process, not a number.
///
/// The measured contract (`docs/notes/` §15.86, the probe_pidfd*.c probe):
///
/// * the only flag Linux accepts is `O_NONBLOCK`, and it is validated before
///   the pid is looked at - `O_CLOEXEC` is `EINVAL`, because the descriptor is
///   already close-on-exec without being asked;
/// * `pid <= 0` is `EINVAL`, a number naming no task here is `ESRCH`, and a
///   **non-leader tid** is `ENOENT` (a pidfd names a thread group);
/// * the descriptor is always `FD_CLOEXEC`, whatever the flags word said;
/// * its `F_GETFL` is `O_RDWR` (`0x2`), plus `O_NONBLOCK` when asked for.
///
/// A zombie is a process: the descriptor opens on it, which is what lets a
/// parent that has not reaped yet be signalled through it.
pub(super) fn handle_pidfd_open(args: [usize; ARG_COUNT]) -> isize {
    let (pid, flags) = (args[0] as i32 as isize, args[1] as u32);
    if flags & !crate::vfs::file::O_NONBLOCK != 0 {
        return err::EINVAL;
    }
    if pid <= 0 {
        return err::EINVAL;
    }
    let Some(id) = pid_task(pid) else {
        return err::ESRCH;
    };
    match pidfd_for_task(id, flags) {
        Ok(fd) => fd as isize,
        Err(e) => e,
    }
}

/// Mint a pidfd naming `id` and install it at the lowest free descriptor, with
/// `FD_CLOEXEC` set. The one place a pidfd's descriptor is built, shared by
/// `pidfd_open` and `clone3`'s `CLONE_PIDFD` so the two doors cannot disagree
/// about what a pidfd is, what its flags are or when a task has none.
///
/// `status_flags` is the `F_SETFL` half `pidfd_open` may ask for (`O_NONBLOCK`
/// alone); `clone3` has no such word and passes none. `Err(ENOENT)` is a task
/// that exists but does not lead its group - Linux's own answer for "that is a
/// thread, not a process".
fn pidfd_for_task(id: crate::sched::TaskId, status_flags: u32) -> Result<i32, isize> {
    let Some((id, generation)) = crate::sched::pidfd_identity(id) else {
        return Err(err::ENOENT);
    };
    let file = Arc::new(crate::vfs::File::new(crate::vfs::pidfd::PidFd::new(
        id, generation,
    )));
    // `set_status` keeps only the `F_SETFL` half, which is exactly the one bit
    // `pidfd_open` accepts; the access mode stays `O_RDWR` from `File::new`, the
    // mode Linux's `F_GETFL` reports for this descriptor.
    file.set_status(status_flags);
    let fd = match crate::sched::current_fds().install(file) {
        Ok(fd) => fd,
        Err(e) => return Err(err_of(e)),
    };
    // Not a failure the caller can act on - and Linux sets it unconditionally.
    let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    Ok(fd)
}

/// `pidfd_getfd(pidfd, targetfd, flags)` — duplicate one of the named
/// process's descriptors into the caller's own table.
///
/// The measured contract (the probe_pidfd_getfd.c/probe_pidfd_getfd2.c probes, Linux 7.2.11):
///
/// * the order is **flags → pidfd descriptor → task → permission → target
///   fd**, which is not the order the arguments are written in. A bad flag
///   word is `EINVAL` even beside a bad pidfd; a number that names nothing or
///   a file that is not a pidfd is `EBADF`; a reaped pidfd, a zombie and a
///   leader that exited under a live worker are all `ESRCH`; a non-dumpable
///   target of the same uid is `EPERM`, and it outranks the target fd - a
///   nonexistent fd beside a non-dumpable target is `EPERM`; only then is a
///   missing target descriptor `EBADF`.
/// * `flags` is unused and must be zero - Linux reads a non-zero word as
///   `EINVAL`, not as a set of bits to honour.
/// * the new number is the lowest free one and carries `FD_CLOEXEC`
///   unconditionally. It names the **same open file description**, so two
///   fetches of one target share their offset and a read through either
///   advances both; it is not a copy of the descriptor's state.
/// * a live, same-uid process is enough. A parent relation is not required,
///   which is what makes this a descriptor door rather than a child-only one;
///   the authority is [`crate::sched::may_inspect`]'s own `ptrace` rule.
pub(super) fn handle_pidfd_getfd(args: [usize; ARG_COUNT]) -> isize {
    let (pidfd, target_fd, flags) = (args[0] as i32, args[1] as i32, args[2] as u32);
    if flags != 0 {
        return err::EINVAL;
    }
    let file = match crate::sched::current_fds().clone_at(pidfd) {
        Ok(file) => file,
        Err(_) => return err::EBADF,
    };
    let inode = file.inode();
    let Some(pidfd) = inode.as_pidfd() else {
        return err::EBADF;
    };
    let (id, generation) = (pidfd.id(), pidfd.generation());
    // The generation is checked before the permission question, so a slot that
    // has been handed to another tenant is "gone" rather than "somebody else's
    // process, which may be inspectable".
    if !crate::sched::pidfd_still_names(id, generation) {
        return err::ESRCH;
    }
    // `None` is a task that has exited - a zombie's descriptors are already
    // closed, and Linux answers `ESRCH` rather than `EBADF`.
    match crate::sched::may_inspect(id) {
        None => return err::ESRCH,
        Some(false) => return err::EPERM,
        Some(true) => {}
    }
    let Some(files) = crate::sched::pidfd_fd_table(id, generation) else {
        return err::ESRCH;
    };
    let target = match files.clone_at(target_fd) {
        Ok(file) => file,
        Err(_) => return err::EBADF,
    };
    let fd = match crate::sched::current_fds().install(target) {
        Ok(fd) => fd,
        Err(e) => return err_of(e),
    };
    // Always close-on-exec, the one flag this door spends whether or not the
    // caller asked for it (measured: `F_GETFD` has `FD_CLOEXEC` on every
    // successful fetch).
    let _ = crate::sched::current_fds().fd_flags_set(fd, crate::vfs::file::FD_CLOEXEC);
    fd as isize
}

/// `process_madvise(pidfd, iovec, vlen, advice, flags)` — `madvise(2)` at the
/// address space a pidfd names.
///
/// It is the pidfd family's last call, and the shape below is measured on a
/// current host before any of it was written (`docs/notes/probes/probe_process_madvise.c`,
/// `probe3.c` through `probe8.c`, Linux 7.2.11). The measurements that decide
/// the code:
///
/// * **the answer is bytes, not zero.** Linux returns the sum of the iovec
///   lengths it served — 4096 for one page, 8192 for two, `0x7fff_f000` after
///   the `MAX_RW_COUNT` clamp — and a caller sizes its next call from that
///   number. Answering `0` would read as "nothing was advised" beside a hint
///   that *was* handed over.
/// * **the refusal order does not follow the arguments.** The flags word is
///   first (non-zero `EINVAL` even beside a bad descriptor, a bad advice and a
///   bad iovec), then `vlen` above `IOV_MAX` (1024), then the whole iovec array
///   — imported and validated before the descriptor is looked at, so a bad
///   iovec beside `pidfd = -1` is `EFAULT`, not `EBADF`. Only then the pidfd
///   (`EBADF`), the task (`ESRCH` for one already dead), the authority question
///   (`EPERM` for a process this caller may not inspect — measured against pid
///   1, *before* the advice is even looked at), and last the advice vocabulary.
/// * **the import's three refusals are three different rules** and all three
///   are measured: a length above `SSIZE_MAX` is a negative `ssize_t`
///   (`EINVAL`), a length above `MAX_RW_COUNT` is clamped (so `0xffff_ffff`
///   is *served*, as `0x7fff_f000` bytes), and an address whose clamped range
///   leaves user space is `EFAULT` — with user space ending one page under
///   `USER_LIMIT`, because Linux's `TASK_SIZE_MAX` is an inclusive top byte.
/// * **an advice must be one Linux allows across a process boundary**, and that
///   set is four — `WILLNEED`, `COLD`, `PAGEOUT`, `COLLAPSE` — not `madvise`'s
///   whole vocabulary: a same-uid child answered `EPERM` for those four and
///   `EINVAL` for every other advice, `DONTNEED` included, because the
///   vocabulary gate runs before the `CAP_SYS_NICE` one. `DONTNEED` never
///   crosses, which is also the reason this kernel does not need a
///   cross-process page-drop API to answer it truthfully: Linux refuses it.
/// * **the per-iovec walk stops at the first hole, and what it did is kept.**
///   A range with an unmapped page answers `ENOMEM`; mapped ranges before the
///   hole are still dropped by a `DONTNEED` (measured: a dirtied page reads
///   back zero after the call that answered `ENOMEM`), and errors after a
///   completed iovec are answered with the byte count instead (a good iovec
///   then a hole answers `4096`). A page is part of the range iff its *start*
///   is before the range's end — the range is not rounded up to a page.
///
/// Two deliberate gaps are named rather than approximated, because the
/// behaviour behind them cannot be observed here: a **cross-process** hint is
/// answered from the argument shape alone, because this kernel has no per-other
/// address-space range query to ask whether the target's mapping covers the
/// range (its own address space is the only one a syscall can walk). And
/// `MADV_COLLAPSE` is `EOPNOTSUPP` — collapsing a range is a promise this
/// kernel has no huge-page pool to keep, and `EOPNOTSUPP` is the honest answer
/// for "present, cannot do that" (§3's rule 2), which a caller falls back from
/// exactly as it would from a Linux whose THP is unavailable. Both are in
/// `docs/notes/` §6.10 with their measurements.
///
/// The iovec array is read twice rather than copied: 1024 `struct iovec`s are
/// 16 KiB, which is most of a kernel stack, and the two passes cannot disagree
/// because this handler never yields the CPU between them. The first pass is
/// what Linux's `import_iovec` does — the whole array's refusal class is
/// decided before anything is acted on — and the second is the walk.
pub(super) fn handle_process_madvise(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    use crate::mm::pframe::PAGE_SIZE;
    const IOVEC_BYTES: usize = 16;
    const IOV_MAX: usize = 1024;

    let (pidfd, vec, vlen, advice, flags) = (args[0] as i32, args[1], args[2], args[3], args[4]);
    // The flags word is refused before anything else - measured with every
    // other argument broken at once, and still EINVAL.
    if flags != 0 {
        return err::EINVAL;
    }
    // Linux's IOV_MAX: more descriptors than an import can describe is EINVAL,
    // and it is decided before the array is touched (measured: vlen 1025 beside
    // an unreadable pointer is EINVAL, not EFAULT).
    if vlen > IOV_MAX {
        return err::EINVAL;
    }
    let task_size_max = USER_LIMIT - PAGE_SIZE;
    // The whole array first: unreadable memory is EFAULT, and the per-iovec
    // refusals are decided here rather than while serving, because Linux's
    // import does the same - "one good iovec then one past the address space"
    // measures EFAULT and not a partial success.
    if !buffer_ok(vec, vlen * IOVEC_BYTES, false, from_user) {
        return err::EFAULT;
    }
    for index in 0..vlen {
        let Some((base, len)) = read_iovec(vec + index * IOVEC_BYTES) else {
            return err::EFAULT;
        };
        if let Err(refusal) = abi::process_madvise_import(base, len, task_size_max) {
            return refusal;
        }
    }
    let file = match crate::sched::current_fds().clone_at(pidfd) {
        Ok(file) => file,
        Err(_) => return err::EBADF,
    };
    // The inode outlives the pidfd borrow (`pidfd_send_signal`'s `Arc`
    // comment); a descriptor that is not a pidfd is EBADF, like a number that
    // names nothing.
    let inode = file.inode();
    let Some(named) = inode.as_pidfd() else {
        return err::EBADF;
    };
    let (id, generation) = (named.id(), named.generation());
    if !crate::sched::pidfd_still_names(id, generation) {
        return err::ESRCH;
    }
    // Authority comes before the advice word, which is measured against pid 1:
    // a caller that may not inspect the target gets EPERM for an advice it
    // would have got EINVAL for, and for vlen 0 as well.
    match crate::sched::may_inspect(id) {
        None => return err::ESRCH,
        Some(false) => return err::EPERM,
        Some(true) => {}
    }
    // The syscall-level advice gate, which runs even when there is nothing to
    // advise: `vlen 0` beside advice `5` is still EINVAL, while `23`, `24`,
    // `25`, `100`, `101`, `102` and `103` answer `0` there. That union is what
    // Linux gates on — `madvise`'s recognised vocabulary *plus* the four
    // advices that may cross a process boundary — and it is not the same set
    // as either half.
    if !abi::madvise_advice_is_known(advice) && !abi::process_madvise_advice_is_served(advice) {
        return err::EINVAL;
    }
    let own = id == crate::sched::current_tgid();
    if !own {
        if !abi::process_madvise_advice_is_served(advice) {
            return err::EINVAL;
        }
        if !crate::sched::current_credentials().capable(crate::cred::CAP_SYS_NICE) {
            return err::EPERM;
        }
    }
    let mut advised = 0usize;
    for index in 0..vlen {
        // Re-read rather than remembered: see the note above on stack size.
        // Nothing between the two passes can change the array - no park, no
        // yield - so this is the same array the first pass validated.
        let Some((base, len)) = read_iovec(vec + index * IOVEC_BYTES) else {
            return err::EFAULT;
        };
        let len = match abi::process_madvise_import(base, len, task_size_max) {
            Ok(len) => len,
            Err(refusal) => return refusal,
        };
        // A zero-length iovec is not a range: Linux skips it entirely, so not
        // even the alignment of its base is looked at (measured: an unaligned
        // base with `len 0` answers `0`, while the same base with a length is
        // EINVAL).
        if len == 0 {
            continue;
        }
        if base & (PAGE_SIZE - 1) != 0 {
            return advised_or_error(advised, err::EINVAL);
        }
        if own {
            // The target is this caller's own address space, so the full
            // `madvise` vocabulary applies - and only it: `MADV_COLLAPSE` is
            // in `process_madvise`'s cross set but was measured EINVAL here,
            // because a collapse this kernel cannot perform is not a hint
            // either. `MADV_DONTNEED` really drops, through the same
            // current-task walk `madvise` uses.
            if !abi::madvise_advice_is_known(advice) {
                return advised_or_error(advised, err::EINVAL);
            }
            let end = base + len;
            match first_hole(base, end) {
                Some(hole) => {
                    // What the range did before the hole stands: Linux drops
                    // the mapped page before it finds the next one missing and
                    // still answers ENOMEM.
                    if advice == abi::MADV_DONTNEED
                        && hole > base
                        && let Err(e) = crate::sched::madvise_dontneed(base, hole - base)
                    {
                        return advised_or_error(advised, e);
                    }
                    return advised_or_error(advised, err::ENOMEM);
                }
                None => {
                    if advice == abi::MADV_DONTNEED
                        && let Err(e) = crate::sched::madvise_dontneed(base, len)
                    {
                        return advised_or_error(advised, e);
                    }
                    // Every other known advice is the best-effort hint
                    // `madvise` already answers without work - the shared
                    // policy, restated nowhere.
                }
            }
        } else if advice == abi::MADV_COLLAPSE {
            // Cross-process and a promise this kernel cannot keep: no
            // huge-page pool exists to collapse anything into.
            return err::EOPNOTSUPP;
        }
        // A cross-process hint is answered from its shape alone - this kernel
        // cannot ask another address space about its mappings - and the byte
        // count is the promise the caller reads.
        advised += len;
    }
    advised as isize
}

/// The answer a walk that has already advised `advised` bytes gives when the
/// next range refuses: Linux reports the bytes it served, because a partial
/// success is not a failure (the probe6.c probe: a good iovec followed by a
/// hole answers `4096`), and only a walk that served nothing reports the error.
fn advised_or_error(advised: usize, error: isize) -> isize {
    if advised > 0 { advised as isize } else { error }
}

/// The first page of `base..end` that no mapping covers, in the shape the
/// measured Linux refuses with `ENOMEM`.
///
/// The `base..end` cut is deliberate: a page belongs to the range when its
/// *start* is before `end`, so a range that ends partway into a page still
/// asks about that page, and a range that starts partway into a page asks
/// about the page it starts in. Rounding `end` up instead would refuse the
/// last page of a range Linux serves.
///
/// The VMA table names the only *candidates*: a described range is mapped by
/// definition, so a hole can only be inside a gap — which is why this costs one
/// table sweep (the gap query already folds in the eager ranges the loader and
/// a private file mapping place without a description) and not a walk of every
/// page in the range. The pages a gap names still have to be confirmed one by
/// one, because the process's stack is placed as present frames with neither a
/// description nor an eager range, and `user_mapped` is the door that knows
/// about those. One 2 GiB `MADV_WILLNEED` over a single lazy mapping — the
/// measured shape that must *not* fail — therefore asks about that mapping
/// once, not half a million times.
fn first_hole(base: usize, end: usize) -> Option<usize> {
    use crate::mm::pframe::PAGE_SIZE;
    for (gap_start, gap_end) in crate::sched::vma_gaps(base, end) {
        let mut page = gap_start & !(PAGE_SIZE - 1);
        while page < gap_end && page < end {
            if !crate::sched::user_mapped(page) {
                return Some(page);
            }
            page += PAGE_SIZE;
        }
    }
    None
}

///
/// The refusal order is measured, and it is not the order the arguments are
/// written in (`docs/notes/probes/probe_pidfd6.c`, Linux 7.2.11):
///
/// 1. the flags word (`0`, `PIDFD_SIGNAL_THREAD`, `PIDFD_SIGNAL_THREAD_GROUP`,
///    `PIDFD_SIGNAL_PROCESS_GROUP` - `1`, `2`, `4` alone; `1|2` and everything
///    above `4` is `EINVAL`);
/// 2. the descriptor (`EBADF` for a number naming nothing or a file that is not
///    a pidfd);
/// 3. the record (`EFAULT` if it cannot be read), then `si_signo != sig`
///    (`EINVAL`), then a code that is the kernel's to make (`si_code >= 0` or
///    `SI_TKILL` is `EPERM` unless the target is the caller's own group);
/// 4. a signal number above `_NSIG` (`EINVAL`);
/// 5. whether the task is still there (`ESRCH`), and finally authority
///    (`EPERM`).
///
/// The scopes differ only in where the signal lands: `0`/`2` are the process
/// (one live thread, the leader preferred - this kernel has a pending set per
/// task where Linux has one per group), `1` is the named thread alone, and `4`
/// is the whole process group the target leads. A zombie is still a process to
/// scopes `0`/`1`/`2` - Linux answers 0 and the signal is never read - while
/// `4` needs a live leader, because a group is a thing only a live process can
/// lead (measured: `ESRCH` for a zombie, even with a live worker).
pub(super) fn handle_pidfd_send_signal(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    const SIGINFO_BYTES: usize = 128;
    const THREAD: u32 = 1;
    const THREAD_GROUP: u32 = 2;
    const PROCESS_GROUP: u32 = 4;

    let (fd, sig, uinfo, flags) = (args[0] as i32, args[1], args[2], args[3] as u32);
    // The scopes are a **choice**, not a bitmask: `0`, `1`, `2` and `4` are
    // each valid on their own, and every combination - `1|2`, `2|4`, `1|4` -
    // is `EINVAL` even though each bit is one Linux defines (measured,
    // the probe_flags.c probe, Linux 7.2.11: flags 3, 5, 6, 7 and 8 all
    // answer `EINVAL`, while 0 and 1 and 2 are accepted and 4 reaches the
    // group check). Testing the unknown-bit mask alone would accept 3, which
    // is why the set is spelled out.
    if !matches!(flags, 0 | THREAD | THREAD_GROUP | PROCESS_GROUP) {
        return err::EINVAL;
    }
    let file = match crate::sched::current_fds().clone_at(fd) {
        Ok(file) => file,
        Err(_) => return err::EBADF,
    };
    // The inode is held for as long as the pidfd is borrowed from it; without
    // the binding the `Arc` would be a temporary ending at the end of the
    // `let` statement.
    let inode = file.inode();
    let Some(pidfd) = inode.as_pidfd() else {
        return err::EBADF;
    };
    let (id, generation) = (pidfd.id(), pidfd.generation());

    let info = if uinfo == 0 {
        // No record: the plain `kill` shape, `SI_USER` naming the sender.
        let sender = crate::sched::pid_number_of(crate::sched::current_tgid())
            .map_or(crate::sched::current_tgid().0 as i32, |n| n as i32);
        let uid = crate::sched::current_identity().ruid as i32;
        crate::sched::signal::SigInfo::user(sig as u8, sender, uid)
    } else {
        if !buffer_ok(uinfo, SIGINFO_BYTES, false, from_user) {
            return err::EFAULT;
        }
        let (signo, si_errno, si_code, pid, uid, value) = unsafe {
            (
                (uinfo as *const i32).read_unaligned(),
                ((uinfo + 4) as *const i32).read_unaligned(),
                ((uinfo + 8) as *const i32).read_unaligned(),
                ((uinfo + 16) as *const i32).read_unaligned(),
                ((uinfo + 20) as *const i32).read_unaligned(),
                ((uinfo + 24) as *const u64).read_unaligned(),
            )
        };
        if signo != sig as i32 {
            return err::EINVAL;
        }
        let own_group = id == crate::sched::current_tgid();
        // A record whose code is the kernel's own is a record only the kernel
        // may make - unless the target is the caller's own group, where Linux
        // lets it through verbatim (measured: self with `SI_USER` and spoofed
        // `si_pid`/`si_uid` arrives unchanged, the probe_selfsig2.c probe).
        if !own_group && (si_code >= 0 || si_code == crate::sched::signal::SI_TKILL) {
            return err::EPERM;
        }
        crate::sched::signal::SigInfo::signed(sig as u8, si_errno, si_code, pid, uid, value)
    };
    // `sig == 0` is in range: it is the existence probe every signal door
    // accepts. The upper bound is Linux's `valid_signal`, asked *after* the
    // record's code so a forged kernel code outranks a bad signal number
    // (measured: `SI_USER` + `999` is `EPERM`, `SI_QUEUE` + `999` is
    // `EINVAL`).
    if sig > crate::sched::signal::MAX_SIGNAL as usize {
        return err::EINVAL;
    }

    if !crate::sched::pidfd_still_names(id, generation) {
        return err::ESRCH;
    }
    if flags & PROCESS_GROUP != 0 {
        // Only a live process leads a group, and only the group it leads is
        // the one named here. A leader that has exited is `ESRCH` even while a
        // worker keeps the group alive.
        if !crate::sched::pidfd_task_alive(id, generation) {
            return err::ESRCH;
        }
        let Some(pgid) = crate::sched::pgid_of(id) else {
            return err::ESRCH;
        };
        if pgid != id {
            return err::ESRCH;
        }
        return match crate::sched::send_signal_group_info(pgid, sig as u8, info) {
            crate::sched::GroupSend::NoGroup => err::ESRCH,
            crate::sched::GroupSend::Refused => err::EPERM,
            crate::sched::GroupSend::Delivered => 0,
        };
    }
    if !crate::sched::may_signal(sig as u8, id) {
        return err::EPERM;
    }
    if flags & THREAD == 0 {
        // A **process**-directed send, and the thread it lands on is
        // `process_signal_target`'s question: a copy handed to a leader that
        // blocks the signal waits where a parked sibling never reads it
        // (`docs/notes/` §2.12). `pidfd_live_member` answered "which task
        // represents this process", which is a different question.
        return match crate::sched::send_signal_process_info(id, sig as u8, info) {
            // The process is a zombie: there is nobody to take it, and Linux
            // still reports the send as having happened.
            crate::sched::Sent::NoTask => 0,
            crate::sched::Sent::QueueFull => err::EAGAIN,
            crate::sched::Sent::Taken => 0,
        };
    }
    // The named thread alone. An exited leader is a valid target that will
    // never read the signal, which Linux answers 0 for.
    if !crate::sched::pidfd_task_alive(id, generation) {
        return 0;
    }
    match crate::sched::send_signal_info(id, sig as u8, info) {
        crate::sched::Sent::NoTask => err::ESRCH,
        crate::sched::Sent::QueueFull => err::EAGAIN,
        crate::sched::Sent::Taken => 0,
    }
}

/// `setpgid(pid, pgid)` — move a task into a process group. A `pgid` of zero
/// means "the group led by `pid`", and both `pid` and `pgid` of zero are just
/// the caller.
pub(super) fn handle_setpgid(args: [usize; ARG_COUNT]) -> isize {
    let (pid, pgid) = (args[0] as isize, args[1] as isize);
    let me = crate::sched::current();
    let target = match pid {
        0 => me,
        n if n > 0 => match pid_task(n) {
            Some(id) => id,
            None => return err::ESRCH,
        },
        _ => return err::EINVAL,
    };
    let group = match pgid {
        0 => target,
        n if n > 0 => match pid_task(n) {
            Some(id) => id,
            None => return err::ESRCH,
        },
        _ => return err::EINVAL,
    };
    crate::sched::set_pgid(target, group)
}

/// `setsid()` — leave the caller's session and become a session leader with
/// its own process group. This kernel has process groups but no sessions, so
/// the whole of the call is: refuse if the caller already leads its group
/// (every member of it would have to move), otherwise make it the leader of a
/// group of its own.
///
/// This is what a getty calls before opening its tty - and busybox init's
/// respawned gettys are what put a login prompt on the serial line.
pub(super) fn handle_setsid(_args: [usize; ARG_COUNT]) -> isize {
    let me = crate::sched::current();
    // The caller is already the leader of its own group: on Linux every group
    // member would have to move for the session to split, so this is refused
    // rather than silently accepted.
    if crate::sched::pgid_of(me) == Some(me) {
        return err::EPERM;
    }
    match crate::sched::set_pgid(me, me) {
        0 => {
            // The session half of the call: the caller leads its own session
            // from here, and the controlling terminal it held belongs to the
            // session it just left. A getty re-acquires one with TIOCSCTTY
            // immediately after; that is the whole reason the two calls
            // travel together.
            crate::sched::become_session_leader();
            crate::sched::pid_number_of(me).unwrap_or_else(crate::sched::current_pid_number)
                as isize
        }
        e => e,
    }
}

/// `getsid(pid)` — the session a process belongs to.
///
/// This kernel has no sessions; a process's group leader stands in for one.
/// That is the answer a libc `setsid()` reads back to check its own work -
/// busybox getty calls setsid, then getsid, and an ENOSYS here turns into
/// "setsid: Function not implemented" on a getty that actually succeeded.
pub(super) fn handle_getsid(args: [usize; ARG_COUNT]) -> isize {
    let pid = args[0] as isize;
    let target = match pid {
        0 => crate::sched::current(),
        n if n > 0 => match pid_task(n) {
            Some(id) => id,
            None => return err::ESRCH,
        },
        _ => return err::EINVAL,
    };
    // Linux answers any live pid; only a dead one is ESRCH. The id answered is
    // the *caller's namespace's* number for the group's leader, which is the
    // number the caller could use in `kill(-n)`.
    match crate::sched::pgid_of(target).and_then(crate::sched::pid_number_of) {
        Some(n) => n as isize,
        None => err::ESRCH,
    }
}

/// `getpgid(pid)` and `getpgrp()` — which group a task is in.
pub(super) fn handle_getpgid(args: [usize; ARG_COUNT]) -> isize {
    let pid = args[0] as isize;
    let target = match pid {
        0 => crate::sched::current(),
        n if n > 0 => match pid_task(n) {
            Some(id) => id,
            None => return err::ESRCH,
        },
        _ => return err::EINVAL,
    };

    match crate::sched::pgid_of(target).and_then(crate::sched::pid_number_of) {
        Some(n) => n as isize,
        None => err::ESRCH,
    }
}

// ---- init's own calls: reboot, sigtimedwait, umask, sendfile -------------
//
// None of these had a handler while the machine was handed straight to a
// test script, and the first thing that ran after the handover - busybox
// init - asked for all of them within a second of starting.

// The `cmd` words of `reboot(2)` - magic numbers, not flag bits - and their
// classification into policy / stop / unknown live in `abi`, tested on the
// host. This side keeps only what a stop word *does*.

/// `reboot(cmd)` — what init asks of the machine.
///
/// The two policy words (ctrl-alt-del's disposition) are recorded nowhere and
/// answered with success, because this kernel has no console keyboard to wire
/// them to and nobody else reads them back. They are also the words a boot
/// actually sends: busybox `init` asks for `RB_DISABLE_CAD` a second into its
/// startup, so a machine that refuses the call prints a missing-call line on
/// every boot. The three stop words end the machine: QEMU's debug exit is the
/// closest thing to a reset this environment has, and `-no-reboot` turns it
/// into a clean shutdown either way. Anything else is refused, as Linux refuses
/// it.
///
/// Served on both machines. Its gate was the stale kind the entries around it
/// had: it was written when a stop word ended at the x86_64 `isa-debug-exit`
/// port, and that port is a `hal` capability now - a machine without
/// `mpos_qemu_debug_exit` halts, which is what `reboot` means on a machine with
/// no reset device. Nothing here reads a register frame, so there was never a
/// second body of code for the second machine to need, only a marker left
/// behind when the capability took the port's place.
pub(super) fn handle_reboot(args: [usize; ARG_COUNT]) -> isize {
    // `reboot(magic, magic2, cmd, arg)`: the magic words come first and the
    // command is the third argument. Reading `args[0]` as the command reads
    // `LINUX_REBOOT_MAGIC1` instead, classifies it as unknown and refuses -
    // which is a `poweroff -f` that prints "Invalid argument" and leaves the
    // machine up, and a test run that never reaches its end.
    let cmd = match abi::reboot_command(args) {
        // A command no kernel knows, whether or not it came with the magic.
        Ok(abi::RebootCmd::Unknown) => return err::EINVAL,
        Ok(cmd) => cmd,
        Err(e) => return e,
    };
    // Linux's gate, after the magic and before the command (`CAP_SYS_BOOT`):
    // a caller without it answers `EPERM` for every command, the CAD policy
    // included. Everything in this image that reboots is root and holds it.
    //
    // The namespace is the **initial** one for every caller this kernel can
    // have, which is the measured half of Linux's rule: `ns_capable` asks the
    // *pid* namespace's owner, and a caller with no pid namespace of its own -
    // which is every task here, and what the probe ran as - is refused by the
    // initial one (`docs/notes/probes/probe_capable_scope.sh`: a user-namespace root
    // gets `EPERM` for any command). The refinement is named in `docs/uapi/`
    // §5.2: a task in a pid namespace of its own asks *that* namespace's owner,
    // which this word cannot express. Nor is the order Linux's own, and that is
    // measured too: the same probe answers `EPERM` for a command whose magic is
    // invalid, so Linux asks the capability *before* the magic where this
    // kernel asks the magic first (also named in §5.2).
    if !crate::sched::current_credentials().capable(crate::cred::CAP_SYS_BOOT) {
        return err::EPERM;
    }
    if let abi::RebootCmd::Policy = cmd {
        return 0;
    }
    // The harness's test status, not an errno and not a machine: a run that
    // ends here reached its end, and the exit code is how the gate reads
    // that. Without a debug-exit device this halts.
    crate::println!("mpos: reboot(0x{:x}) - handing the machine back", args[2]);
    crate::hal::exit_qemu(crate::hal::TEST_EXIT_OK)
}

/// `rt_sigtimedwait(set, info, timeout, sigsetsize)` — wait for one signal
/// from a set and consume it without running any handler.
///
/// This is the door a daemon's main loop walks through: busybox init blocks
/// everything but SIGCHLD and parks here, so a child's exit is noticed the
/// moment the signal arrives rather than on a poll timer. Two kernel-side
/// rules give it its shape. The signal is taken straight off the pending
/// set: no disposition is consulted, which is what lets a daemon eat its own
/// SIGTERM. And the two unblockable signals are silently stripped from the
/// set, as Linux does: init waits on a full set minus SIGCHLD, which names
/// them both, and refusing the call would stop init from ever running.
///
/// A NULL timeout waits forever; a zero one checks and answers `EAGAIN`.
/// A fatal signal that arrives from *outside* the set still kills the waiter
/// on each pass, exactly as `block_until` does for every blocking call.
///
/// Served on both machines. Its gate was of the same stale kind as
/// `process_vm_*`'s: everything it touches - the pending set, the blocked
/// mask, the tick clock, the `siginfo_t` it fills in - is either the
/// scheduler's or the generic ABI's, and the second machine's number table has
/// named `RT_SIGTIMEDWAIT` (137 against x86_64's 128) all along. Nothing here
/// consults a register frame, which is what the ptrace and signal-*handler*
/// gates beside it are actually about.
pub(super) fn handle_rt_sigtimedwait(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    /// The bytes of `siginfo_t`: 128 on both machines, because the structure
    /// Linux reports a queued signal in is the generic `kernel_siginfo` -
    /// `si_signo`/`si_errno`/`si_code` at 0/4/8, `si_pid`/`si_uid` at 16/20 and
    /// the `union sigval` at 24 - and not one architecture's spelling of it.
    const SIGINFO_BYTES: usize = 128;

    let (set_ptr, info, timeout, sigsetsize) = (args[0], args[1], args[2], args[3]);
    if sigsetsize != 8 {
        return err::EINVAL;
    }
    // The set is not optional here, which is where this call parts company with
    // `rt_sigprocmask`: that one reads a null set as "just report the mask I
    // already have", while a wait has nothing to wait for without one. Linux
    // copies the set in, so a null pointer is `EFAULT` there; so it is here,
    // rather than being quietly read as an empty set.
    if set_ptr == 0 {
        return err::EFAULT;
    }
    if !buffer_ok(set_ptr, 8, true, from_user) {
        return err::EFAULT;
    }
    let wanted = unsafe { (set_ptr as *const u64).read_unaligned() };
    // The wire's set, converted to the kernel's mask arithmetic — the same
    // boundary `rt_sigprocmask` works at.
    let wanted = crate::sched::signal::from_wire(wanted)
        & !(crate::sched::signal::bit(crate::sched::signal::SIGKILL))
        & !(crate::sched::signal::bit(crate::sched::signal::SIGSTOP));

    // The timeout is a `struct timespec`, read to a nanosecond deadline. A
    // zero deadline is "check once" - the sleeps below never run and `EAGAIN`
    // comes back the first time round.
    let deadline = if timeout != 0 {
        if !buffer_ok(timeout, 16, true, from_user) {
            return err::EFAULT;
        }
        let sec = unsafe { (timeout as *const i64).read_unaligned() };
        let nsec = unsafe { ((timeout + 8) as *const i64).read_unaligned() };
        if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
            return err::EINVAL;
        }
        let ms = sec.saturating_mul(1_000) + nsec / 1_000_000;
        // The timeout is a duration on the clock `clock_gettime` answers, so
        // it is written against `since_boot_nanos` - not against the tick
        // counter, whose lag behind that clock would otherwise be a second
        // opinion the wait could disagree with itself over (§6.23).
        Some(crate::hal::since_boot_nanos().saturating_add(ms as u64 * 1_000_000))
    } else {
        None
    };

    loop {
        if let Some((sig, record)) = crate::sched::take_signal_in_set(wanted) {
            if info != 0 {
                if !buffer_ok(info, SIGINFO_BYTES, false, from_user) {
                    return err::EFAULT;
                }
                // The record the signal was queued with, not a generic one:
                // `si_code` is what a waiter branches on - musl's
                // `SIGEV_THREAD` helper only runs its callback for
                // `SI_TIMER`, which is the whole difference between a POSIX
                // timer working and a program that hangs waiting for a
                // timeout the kernel said it set.
                //
                // The renderer owns the union at offset 16 now: a sender's
                // `si_pid`/`si_uid`, or a CPU fault's `si_addr`, and the word
                // at 24 that its class selects. Three writers spelling the
                // layout themselves is how one of them comes to spell `1..=5`;
                // `sigtimedwait` renders the same bytes a handler's frame does
                // because they are the same record through a different door.
                //
                // A `SI_TIMER` record's `_timer` member - `si_timerid` at wire
                // offset 16 and `si_overrun` at 20 - is rendered by
                // `SignalInfo::to_wire`, from the two fields the timer's
                // expiry put on the record. This used to be left zero on the
                // argument that "no caller in this image reads them and
                // `timer_getoverrun` is the ABI the count is asked through";
                // the measurement refuted it. A `signalfd` reader asks for
                // both slots by name (`ssi_tid`, `ssi_overrun`) and a handler's
                // `siginfo_t` carries them at 16/20 - Linux 7.3.4 answers a
                // repeating timer's record with its handle and its missed
                // count, and `timer_getoverrun` agrees with the count
                // (the dump.c/life2.c probes).
                let wire = crate::hal::SignalInfo {
                    signo: record.signo,
                    errno: record.errno,
                    code: record.code,
                    pid: record.pid,
                    uid: record.uid,
                    value: record.value,
                    status: record.status,
                    utime: record.utime,
                    stime: record.stime,
                    addr: record.addr,
                    fault: record.fault,
                    tid: record.tid,
                    overrun: record.overrun,
                };
                let bytes = wire.to_wire();
                // SAFETY: `buffer_ok(info, SIGINFO_BYTES, false, from_user)`
                // checked the whole 128-byte user buffer above, and `to_wire`
                // answers exactly that many bytes.
                unsafe {
                    core::ptr::copy_nonoverlapping(bytes.as_ptr(), info as *mut u8, SIGINFO_BYTES);
                }
            }
            return sig as isize;
        }
        if let Some(sig) = crate::sched::take_fatal_signal() {
            crate::sched::die_of_fatal_signal(sig);
        }
        if let Some(end) = deadline
            && crate::hal::since_boot_nanos() >= end
        {
            return err::EAGAIN;
        }
        crate::sched::sleep_ticks(1);
    }
}

// `umask` and its creation mask live in `abi`: a set-and-report with no
// filesystem consumer is pure argument shaping.

/// `sendfile(out, in, offset, count)` — copy bytes between descriptors in the
/// kernel. The in-descriptor must be a file (anything `read_at` reaches); the
/// out-descriptor gets the bytes wherever a `write` would put them.
///
/// `offset` is an in-out `loff_t *`: NULL uses and advances the in-file's own
/// cursor, otherwise the position lives in the caller's word. The one caller
/// on this system asks for a short copy from a file to the console, and that
/// is the shape this serves.
pub(super) fn handle_sendfile(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (out_fd, in_fd, offset_ptr, count) = (args[0] as i32, args[1] as i32, args[2], args[3]);
    let fds = crate::sched::current_fds();
    let out = match fds.clone_at(out_fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    let input = match fds.clone_at(in_fd) {
        Ok(file) => file,
        Err(e) => return err_of(e),
    };
    // The two halves of `f_mode`, **before the count**: measured on Linux 7.3.4
    // (the sf.c probe), `sendfile(…, count=0)` over a write-only
    // source, a read-only destination or an `O_PATH` descriptor on either side
    // is `EBADF`, where the same zero count over two ordinary descriptors is
    // `0`. The comment below used to say the count was "asked first" - that was
    // true of the *directory* question and false of these, and conflating the
    // two left the door applying neither: this kernel read the source through
    // `Inode::read_at` directly, so `sendfile(out, O_PATH_fd, &off)` answered
    // **0** where Linux answers `EBADF` (measured on the guest).
    if input.check_readable().is_err() || out.check_writable().is_err() {
        return err::EBADF;
    }
    if count == 0 {
        return 0;
    }
    // A directory is not a source, and its answer is this call's rather than its
    // own read's: measured on a current host (`docs/notes/probes/probe_dir_io.c`, Linux
    // 7.2.9), `sendfile(/dev/null, dir, NULL, 16)` answers **`EINVAL`** (22)
    // where `read(dir, buf, 16)` on the same descriptor is `EISDIR` (21) - the
    // copy goes through the source's splice path, and a directory has none, so
    // the caller hears "this source cannot be sent" rather than "that is a
    // directory". The count is asked first *of this pair* for the same reason
    // the probe separates the two: `sendfile(dir, …, 0)` is `0` (re-measured
    // above, `sf.c`). Asked here, before the loop, so the answer does not depend
    // on how the chunking falls.
    if input.inode().metadata().kind == crate::vfs::NodeKind::Dir {
        return err::EINVAL;
    }

    let mut pos: u64 = if offset_ptr != 0 {
        if !buffer_ok(offset_ptr, 8, true, from_user) {
            return err::EFAULT;
        }
        unsafe { (offset_ptr as *const u64).read_unaligned() }
    } else {
        input.pos()
    };

    let mut sent: usize = 0;
    let mut chunk = [0u8; 4096];
    while sent < count {
        let want = (count - sent).min(chunk.len());
        let read = if offset_ptr != 0 {
            input.inode().read_at(pos, &mut chunk[..want])
        } else {
            input.read(&mut chunk[..want])
        };
        let n = match read {
            Ok(n) => n,
            Err(e) => {
                if sent > 0 {
                    break;
                }
                return err_of(e);
            }
        };
        if n == 0 {
            break;
        }
        let w = match out.write_quiet(&chunk[..n]) {
            Ok(w) => w,
            Err(e) => {
                if sent > 0 {
                    break;
                }
                // `sendfile` to a readerless pipe is EPIPE and SIGPIPE -
                // measured on a current host (`docs/notes/probes/probe_sigpipe3.c`,
                // Linux 7.2.11: -1/EPIPE with the handler run).
                if e == crate::vfs::VfsError::BrokenPipe {
                    super::fs::raise_sigpipe(out_fd, false);
                }
                return err_of(e);
            }
        };
        if w == 0 {
            break;
        }
        pos += w as u64;
        sent += w;
    }

    if offset_ptr != 0 {
        if !buffer_ok(offset_ptr, 8, false, from_user) {
            return err::EFAULT;
        }
        unsafe { (offset_ptr as *mut u64).write_unaligned(pos) };
    }
    // A copy out of a file is a read of it to a watcher: Linux's `do_sendfile`
    // ends in `fsnotify_access`, one record per call however many chunks it
    // cut the copy into. The source is read through `read_at`/`File::read`
    // rather than a read door, so nothing else here reports it.
    if sent > 0 {
        super::fs::notice_access(in_fd);
        // The destination was written, so a watcher on it hears `IN_MODIFY`,
        // also once per call - measured, `docs/notes/probes/probe_inotify_modify.c`
        // scenario O (a 10 KB sendfile is three chunks and one record). The
        // chunks are written through `write_quiet` so they do not each report
        // their own, and the one event is said here.
        super::fs::notice_modify(out_fd);
    }
    sent as isize
}

/// `madvise(addr, length, advice)` — a hint about a mapping.
///
/// A range that does not begin on a page boundary is not one the kernel can
/// locate, so it answers `EINVAL` the way Linux does.
///
/// `MADV_DONTNEED` is the one advice whose contract is about the pages rather
/// than a hint, and it is real now that a mapping is an address space: it drops
/// the pages the range has, and the next access refills them. What "refill"
/// means is what the backing decides, which is exactly Linux's rule - a private
/// anonymous page comes back as a fresh zero-filled one, and a page of a shared
/// or file-backed mapping comes back from the object behind it. The other
/// advisories stay the recognised no-ops they are, and `MADV_FREE` is
/// deliberately among them: its "the pages may be reclaimed but the contents are
/// still there until pressure" contract is a policy this kernel has no pressure
/// model for, and handing the frames back immediately would be *wrong* rather
/// than merely different.
pub(super) fn handle_madvise(args: [usize; ARG_COUNT]) -> isize {
    // Every door that rewrites the VMA table takes the address space's
    // placement lock, so none can land between another's reservation and
    // its description.
    crate::sched::with_placement(|| handle_madvise_locked(args))
}

fn handle_madvise_locked(args: [usize; ARG_COUNT]) -> isize {
    use crate::mm::pframe::PAGE_SIZE;
    let (addr, len, advice) = (args[0], args[1], args[2]);
    if addr & (PAGE_SIZE - 1) != 0 {
        return err::EINVAL;
    }
    // An advice the vocabulary does not name is EINVAL, the way Linux answers
    // a number no one gave it. Returning `0` for one was the accept-and-drop
    // this gate removes: a caller probing a hint it does not expect to be
    // supported gets the honest refusal and falls back, rather than a success
    // for a request this kernel was never asked to keep.
    if !super::abi::madvise_advice_is_known(advice) {
        return err::EINVAL;
    }
    // A range that runs past the address space is clamped rather than allowed
    // to take the machine down: the pages beyond it do not exist, and there is
    // nothing there to drop.
    let end = addr.saturating_add(len).min(USER_LIMIT);
    // A pinned page is not the advice's to take: `madvise_dontneed_free_valid_vma`
    // (`mm/madvise.c:886`) refuses `VM_LOCKED` with `EINVAL` for both advices,
    // and it is judged before the range is touched - measured, the contents
    // survive and `VmLck` does not move.
    if advice == super::abi::MADV_DONTNEED && len != 0 && end > addr {
        if crate::sched::locked_advice_refused(addr, end) {
            return err::EINVAL;
        }
        if let Err(e) = crate::sched::madvise_dontneed(addr, end - addr) {
            return e;
        }
    }
    // `MADV_FREE` is a no-op here (§5.2), but on a sealed read-only anonymous
    // page Linux refuses it with `EPERM` (measured) - and that refusal is not a
    // hint: it is the promise `mseal` made, so a caller that sees it knows the
    // pages it is about to let go of are the ones it sealed.
    if advice == super::abi::MADV_FREE && len != 0 && end > addr {
        if crate::sched::locked_advice_refused(addr, end) {
            return err::EINVAL;
        }
        if crate::sched::destructive_advice_refused(addr, end) {
            return err::EPERM;
        }
    }
    0
}

/// `mseal(addr, len, flags)` — seal a span so it cannot be unmapped, resized
/// or have its protections rewritten.
///
/// The shape is Linux's, measured on 7.2.11 (the probe*.c probe):
/// `flags` must be zero (`EINVAL` otherwise), the start must be page-aligned
/// (`EINVAL`), a length that rounds up past the address space is `EINVAL`
/// (`end < start`), and an empty span is a success that seals nothing. The
/// span itself must be **fully mapped** - a hole anywhere inside it is
/// `ENOMEM`, which is the answer for an unmapped address too, and the same
/// error covers both because a span with a hole in it is a span the caller did
/// not describe.
///
/// Sealing is idempotent: a sealed span may be sealed again and answers 0.
/// What the seal *does* is in `crate::sched::seal_user_range`, and what it
/// refuses afterwards is in the scheduler's mapping operations - `munmap`,
/// `mprotect`, `mremap` and a destructive `madvise` against a sealed read-only
/// anonymous page all answer `EPERM`, while a `munmap` that only *abuts* a
/// sealed span still works (measured: a four-page mapping whose first page is
/// sealed gives up pages 1..4 for free).
pub(super) fn handle_mseal(args: [usize; ARG_COUNT]) -> isize {
    // Every door that rewrites the VMA table takes the address space's
    // placement lock, so none can land between another's reservation and
    // its description.
    crate::sched::with_placement(|| handle_mseal_locked(args))
}

fn handle_mseal_locked(args: [usize; ARG_COUNT]) -> isize {
    use crate::mm::pframe::PAGE_SIZE;
    let (addr, len, flags) = (args[0], args[1], args[2]);
    if flags != 0 {
        return err::EINVAL;
    }
    if addr & (PAGE_SIZE - 1) != 0 {
        return err::EINVAL;
    }
    // `PAGE_ALIGN(len)` in Linux is `(len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)`;
    // the checked add is where a length that would wrap is refused, which is
    // Linux's `if (len && !len_aligned) return -EINVAL`.
    let Some(aligned) = len
        .checked_add(PAGE_SIZE - 1)
        .map(|len| len & !(PAGE_SIZE - 1))
    else {
        return err::EINVAL;
    };
    if aligned == 0 {
        // `mseal(start, 0, 0)`: Linux answers 0 and seals no page.
        return 0;
    }
    if addr.checked_add(aligned).is_none() {
        // Linux's `end = start + len_aligned; if (end < start) return -EINVAL`.
        return err::EINVAL;
    }
    // `seal_user_range` takes a length, not an end: passing `end` here would
    // add the address twice and seal a span nobody named (the first gate run
    // caught exactly that - every valid seal answered `ENOMEM`).
    match crate::sched::seal_user_range(addr, aligned) {
        Ok(()) => 0,
        Err(e) => e,
    }
}

/// `brk(addr)` — change the program break (heap end).
pub(super) fn handle_brk(args: [usize; ARG_COUNT]) -> isize {
    // Every door that rewrites the VMA table takes the address space's
    // placement lock, so none can land between another's reservation and
    // its description.
    crate::sched::with_placement(|| handle_brk_locked(args))
}

fn handle_brk_locked(args: [usize; ARG_COUNT]) -> isize {
    let addr = args[0];
    crate::sched::brk(addr)
}

use crate::mm::vm::MapFlags;

// The `mmap`/`mprotect`/`mremap` flag bits are Linux's numbering, pinned in
// `abi` with the rest of the flag words.
use super::abi::{
    MAP_ANONYMOUS, MAP_FIXED, MAP_FIXED_NOREPLACE, MAP_HUGETLB, MAP_LOCKED, MAP_SHARED,
    MREMAP_FIXED, MREMAP_MAYMOVE, PROT_EXEC, PROT_WRITE,
};
// One past the highest address a process may map: the *machine's* user span, not
// a shared figure. The two machines' values and the reason for them are written
// down in `mm::elf`, beside `MMAP_BASE`; this used to be a private `1 << 47`
// here, and on aarch64 that made every `MAP_FIXED` mapping above bit 47 - the
// mapping a dynamic loader makes for a shared library - answer `EINVAL`.
use crate::mm::elf::USER_LIMIT;

/// `mmap(addr, length, prot, flags, fd, offset)` — map memory, from a file or
/// from nothing.
///
/// What a mapping *is* depends on what backs it, and there are three shapes:
///
/// * **Anonymous.** Private memory is a range of the process's own, zero-filled
///   on first touch; `MAP_SHARED` makes it an unnamed object (`Memfd`) the pages
///   alias, so a `fork`ed child and its parent watch each other's writes through
///   it. Either way nothing is allocated here - the mapping is the address space,
///   and the pages arrive on the faults that need them (§5.1).
/// * **Frame-backed.** A node that answers [`crate::vfs::Inode::frame_backed`] -
///   a `memfd` descriptor, a dma-buf, the GPU framebuffer, a DRM dumb buffer -
///   hands out its own pages, and the mapping *is* those pages: a program
///   drawing into its mapping of the framebuffer is drawing on the screen. The
///   pages come from the object on the fault that asks for them, so the aliasing
///   the eager version gave is kept without mapping a screenful up front.
/// * **An ordinary file.** Read in at the moment the mapping is made: the pages
///   are private copies of what the file held, and nothing tracks the file
///   afterwards. That is the whole of `MAP_PRIVATE` for a reader, and it is what
///   the dynamic linker needs - it maps a shared object read-only, parses it,
///   and then `mprotect`s the pieces it wants writable.
///
/// The address handling is Linux's, and two details of it are load-bearing for
/// a real libc:
///
/// * `MAP_FIXED` *takes* the range. Whatever was mapped there is dropped first,
///   so the call cannot fail because something was in the way. musl's mallocng
///   depends on this: it claims the guard page of its heap by mapping
///   `PROT_NONE` over the first page of a range it has just grown with `brk`.
///   A kernel that refuses - or worse, asserts - breaks every musl program.
/// * Without `MAP_FIXED` the address is only a hint, and one that is still
///   *mapped* (a frame behind it) is simply not taken: the mapping goes
///   wherever there is room. Linux's actual rule for a plain hint is finer
///   than that, and now pinned here too: an unmapped hint whose range merely
///   overlaps an existing VMA - even a lazily-mapped hole inside it - is
///   refused with `EINVAL`, and only a range no VMA describes at all is
///   honoured exactly (`NOTES.md` §15.18). This matters because the same
///   overlap makes `brk(mm_brk)` answer `EINVAL` afterwards, which is how a
///   libc that wants a fixed-address region recovers: try the break, get the
///   refusal, map with `MAP_FIXED_NOREPLACE` instead.
///
/// `PROT_NONE` maps a range the process may not reach rather than leaving it
/// unmapped, so a later `mprotect` can hand it back with its permissions
/// changed - and, since the range has no pages either way, with nothing lost in
/// between.
pub(super) fn handle_mmap(args: [usize; ARG_COUNT]) -> isize {
    // The reservation `take_mmap_range` makes and the description that follows
    // it are one step: a `MAP_FIXED` at the reserved address between them took
    // the range back from under the plain call (and vice versa), and the caller
    // that got `0` lost its mapping (§8.0.56).
    crate::sched::with_placement(|| handle_mmap_impl(args))
}

fn handle_mmap_impl(args: [usize; ARG_COUNT]) -> isize {
    use crate::mm::pframe::PAGE_SIZE;

    let (addr, length, prot, flags, fd, offset) =
        (args[0], args[1], args[2], args[3], args[4] as i32, args[5]);

    let anon = flags & MAP_ANONYMOUS != 0;
    // Shared and private anonymous memory are different objects now. A private
    // range is the process's own pages, zero-filled on first touch. A *shared*
    // one is an anonymous object the mapping aliases - the unnamed `Memfd`
    // built below - so two mappings of it, or a parent and a child across a
    // `fork`, watch each other's writes through the very same frames. That is
    // the §5.1 gap closed: before the VMA table the mapping was a private range
    // that happened to be shared between threads, and a plain `fork` gave the
    // child a copy.
    let shared = flags & MAP_SHARED != 0;
    let fixed = flags & MAP_FIXED != 0;
    let no_replace = flags & MAP_FIXED_NOREPLACE != 0;

    if length == 0 {
        return err::EINVAL;
    }
    // `MAP_FIXED` takes the range and `MAP_FIXED_NOREPLACE` refuses to - asking
    // for both is not a thing a caller can mean, and Linux says so with `EINVAL`
    // rather than picking one.
    if fixed && no_replace {
        return err::EINVAL;
    }
    // There is no huge-page pool here. The honest answer to a caller that asked
    // for one is the `ENOMEM` Linux gives when the reserve is unavailable - not
    // a silent 4 KiB mapping that would let the caller believe it got huge pages.
    if flags & MAP_HUGETLB != 0 {
        return err::ENOMEM;
    }

    // What the mapping is filled from. The descriptor is ignored when the
    // mapping is anonymous, as Linux ignores it.
    let backing = if anon {
        None
    } else {
        // The offset of a file mapping is a page number, not a byte count, so
        // one that is not page-aligned has no meaning to honour.
        if !offset.is_multiple_of(PAGE_SIZE) {
            return err::EINVAL;
        }
        match crate::sched::current_fds().clone_at(fd) {
            Ok(file) => {
                // An `O_PATH` descriptor is `EBADF` here - before the mode
                // clauses below, because it has *no* mode to judge: `acc_mode =
                // 0` at the open means neither read nor write, and Linux's
                // `do_mmap` asks `FMODE_READ` of the file and finds none.
                // Measured on Linux 7.3.4 (the matrix.c probe,
                // `order6.c`): `EBADF` for `MAP_PRIVATE`/`MAP_SHARED`,
                // `PROT_READ`/`PROT_NONE`, and on a directory alike, while an
                // ordinary directory descriptor is `ENODEV` - so the two
                // refusals are one door's two questions and `EBADF` comes
                // first. This kernel **served** it: on the guest
                // `mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, O_PATH_fd, 0)`
                // answered an address, which made the descriptor that exists so
                // a caller may *name* a file a way to read its bytes - the last
                // and largest hole in item 297's enforcement.
                if file.is_path_only() {
                    return err::EBADF;
                }
                // The descriptor's own access mode is part of the request, and
                // Linux asks it before it asks the node anything - measured on
                // Linux 7.2.14 (the mat.c/n.c/o.c probes), where a
                // directory mapped `MAP_SHARED | PROT_WRITE` answers `EACCES`
                // while the same directory mapped `MAP_SHARED | PROT_READ`
                // answers `ENODEV`: the mode question comes first.
                //
                // Two clauses, and the second is the one a shape written from
                // intuition would miss. `MAP_SHARED` needs a writable
                // descriptor for a writable mapping, because the writes go to
                // the file. Every mapping needs a *readable* one - including
                // `PROT_NONE` and `PROT_EXEC`, which ask for no write at all -
                // because a mapping is a view of the file's bytes and an
                // `O_WRONLY` descriptor has no view to give. That is why
                // `O_WRONLY` is `EACCES` for every combination in the matrix,
                // while `O_RDONLY | MAP_PRIVATE | PROT_WRITE` is served: a
                // private write is the process's own copy, made from a read it
                // was allowed to do.
                let access = file.access();
                if shared && prot & PROT_WRITE != 0 && access == crate::vfs::file::ACC_RDONLY {
                    return err::EACCES;
                }
                if access == crate::vfs::file::ACC_WRONLY {
                    return err::EACCES;
                }
                Some(file)
            }
            Err(_) => return err::EBADF,
        }
    };

    let len = crate::mm::pframe::align_up(length, PAGE_SIZE);

    // An address a process can actually use: inside the lower half, on a page
    // boundary, and not wrapping.
    let want = (addr != 0
        && addr.is_multiple_of(PAGE_SIZE)
        && addr.checked_add(len).is_some_and(|end| end < USER_LIMIT))
    .then_some(addr);

    let base = match (fixed, want) {
        // Linux: a fixed request *takes* the range, replacing what is there.
        (true, Some(addr)) => {
            // `mseal`'s promise covers replacement too: measured, `MAP_FIXED`
            // over a sealed page is `EPERM` and the mapping stays.
            if let Err(e) = crate::sched::munmap_user(addr, len) {
                return e;
            }
            addr
        }
        // A fixed request for an address that cannot be honoured is an error,
        // not something to paper over by mapping elsewhere: the caller is
        // relying on the address.
        (true, None) => return err::EINVAL,
        // `MAP_FIXED_NOREPLACE`: the address is mandatory, but an occupied range
        // is refused with `EEXIST` rather than relocated. This is the whole
        // point of the flag over a plain hint - the caller will not accept the
        // mapping landing anywhere else - so an in-use address must not be
        // silently moved to a free run below.
        (false, Some(addr)) if no_replace => {
            if crate::sched::vma_range_free(addr, len) {
                addr
            } else {
                return err::EEXIST;
            }
        }
        // Without `MAP_FIXED` the address is a hint, and Linux takes it
        // exactly only when no VMA describes any part of the range: a hint
        // over anything that is somebody's address is *declined and
        // relocated*, not refused. What the hint answers to is the
        // descriptions, not the frames - a lazily-mapped span whose pages
        // have never arrived is as much in the way as a populated one - and
        // that is the measurement `NOTES.md` §15.18 exists for: a frame-only
        // check took a busy hint's answer for the whole rule, while real
        // Linux relocates a hint inside a lazy `PROT_NONE` span exactly as it
        // relocates one over a live mapping (re-measured on the run machine:
        // both answer a fresh page elsewhere, neither answers `EINVAL`).
        (false, Some(addr)) if !crate::sched::vma_range_free(addr, len) => {
            match crate::sched::take_mmap_range(len) {
                Some(base) => base,
                None => return err::ENOMEM,
            }
        }
        // A hint with nothing in the way is taken exactly: free of
        // descriptions, and therefore free of frames too.
        (false, Some(addr)) => addr,
        _ => match crate::sched::take_mmap_range(len) {
            Some(base) => base,
            None => return err::ENOMEM,
        },
    };

    // `MAP_LOCKED`, and the promise `mlockall(MCL_FUTURE)` made earlier: both
    // ask whether this mapping fits under `RLIMIT_MEMLOCK`, and Linux asks
    // before it installs anything (`mm/mmap.c:424-430`). The two doors differ
    // in their refusals, measured (the mapl2.c probe, and
    // the onf.c probe for the overrun): `MAP_LOCKED` with the limit
    // at 0 is `EPERM` - `can_do_mlock` - while a range that does not fit is
    // `EAGAIN`, the mmap-side error, not `mlock`'s own `ENOMEM`.
    let pin = flags & MAP_LOCKED != 0 || crate::sched::lock_future();
    if flags & MAP_LOCKED != 0 && !mmap_may_lock() {
        return err::EPERM;
    }
    if pin && !mmap_lock_admits(len) {
        return err::EAGAIN;
    }

    // Readable is what a present page is; `USER` is what makes it reachable
    // from ring 3 at all, and `PROT_NONE` is exactly the absence of that bit.
    let mut mf = MapFlags::READ;
    if prot & PROT_WRITE != 0 {
        mf |= MapFlags::WRITE;
    }
    if prot & PROT_EXEC != 0 {
        mf |= MapFlags::EXEC;
    }
    if prot != 0 {
        mf |= MapFlags::USER;
    }

    // The mapping is recorded, not filled: the address space *is* the mapping,
    // and the page behind an address appears the first time it is touched. That
    // is what makes a large `mmap` a statement about addresses rather than a
    // claim on memory - and it is the whole of §5.1/§5.2's prerequisite, since
    // a page that can arrive on a fault is a page `MADV_DONTNEED` may take away
    // again.
    // Linux's ceiling on how many descriptions one process may hold:
    // `max_map_count`, 65 530 by default, answered `ENOMEM` (measured on Linux
    // 7.2.11, `docs/notes/` §10.11). The question is asked on the path that
    // *adds* a description; a `MAP_FIXED` replacement re-describes a range the
    // caller already holds, so it is not asked.
    if !fixed && crate::sched::vma_count_reached() {
        return err::ENOMEM;
    }
    // The description itself is a heap node, and a `BTreeMap` insert cannot
    // hand back the node it failed to get - so the room is taken here, before
    // the insert, where a refusal is still `-ENOMEM`. Linux does the same thing
    // by the same means: it *attempts* the description's allocation and answers
    // its failure (`docs/notes/` §8.0.6). Held until this call returns, so the
    // block is not handed to anything else in between.
    let description_room = match crate::mm::description_room() {
        Some(room) => room,
        None => return err::ENOMEM,
    };

    match &backing {
        // A shared anonymous mapping is an *object*: an unnamed `Memfd`, which
        // is the same frame store a `memfd_create` descriptor is - real pages,
        // grown on demand, refcounted, and released when the last mapping of it
        // goes. Nobody holds a descriptor for this one, and nobody needs to:
        // the mapping's VMA is its only name, and `fork` copies that. Every
        // property the memfd path already has (aliasing, sharing, release) is
        // inherited rather than rebuilt for the anonymous case.
        None if shared => {
            let object = crate::vfs::memfd::Memfd::new(super::fs::next_anon_ino(), 0);
            object.set_len(len).ok();
            // Named as Linux names a mapping of a memfd with no name of its
            // own, which is what this object is: `/memfd: (deleted)` - measured
            // on Linux 7.2.7 for `mmap(MAP_SHARED, memfd_create("", 0))`. Linux
            // reaches the same *shape* through `/dev/zero (deleted)`, which is
            // an artefact of its own implementation; the object here really is a
            // memfd, and this is the truthful name for it.
            crate::sched::map_frames(
                base,
                len,
                mf,
                crate::vfs::MappedInode::new(object, None),
                0,
                true,
                Some(alloc::sync::Arc::from("/memfd: (deleted)")),
                description_room,
            );
        }
        // Private anonymous memory: frames of the process's own, zero-filled on
        // first touch.
        None => crate::sched::map_anon(base, len, mf, description_room),
        // A node whose mapping *is* anonymous memory: `/dev/zero`, and nothing
        // else this kernel serves. It is asked before the `ENODEV` arm below,
        // because it is the one character device that arm must not refuse, and
        // before the copy arms, because there are no bytes to copy - the
        // device's `read_at` invents them and its mapping hands out fresh zero
        // pages.
        //
        // Which of the two anonymous shapes it takes is the caller's flag, not
        // the node's: measured on Linux 7.2.14
        // (the w.c/v.c probes), a `MAP_SHARED` mapping of
        // `/dev/zero` is *not* aliased by a second one (`a[0] = 0xabc` leaves
        // `b[0] = 0`) and a `MAP_PRIVATE` one is independent of both, so both
        // answers are the same "fresh memory" with only the sharing bookkeeping
        // differing. The shared half therefore gets the unnamed `Memfd` the
        // `MAP_SHARED | MAP_ANONYMOUS` arm gets, and the private half
        // `map_anon` - with the file's name attached, which is the one thing
        // that differs from a plain anonymous mapping: Linux prints
        // `/dev/zero` beside those pages, and `maps` is where a program looks
        // to find out what it mapped.
        Some(file) if file.inode().maps_as_anonymous() => {
            let name = file
                .label()
                .map(|path| alloc::sync::Arc::from(path.as_str()));
            if shared {
                let object = crate::vfs::memfd::Memfd::new(super::fs::next_anon_ino(), 0);
                object.set_len(len).ok();
                crate::sched::map_frames(
                    base,
                    len,
                    mf,
                    crate::vfs::MappedInode::new(object, None),
                    0,
                    true,
                    Some(alloc::sync::Arc::from("/memfd: (deleted)")),
                    description_room,
                );
            } else {
                crate::sched::map_anon_named(base, len, mf, name, description_room);
            }
        }
        // A node that owns real pages: the mapping aliases them, and the page
        // each fault needs comes from `mmap_frame`. This is the memfd, the
        // framebuffer and a dma-buf - and, since a wl_shm pool and a scanout
        // both live or die by aliasing, the only shape those can be.
        Some(file) if file.inode().frame_backed() => {
            // The node gets to refuse the request before a frame is spent: an
            // `io_uring` ring serves three magic file offsets, and an offset
            // outside them (or a length past a region) is `EINVAL` here - the
            // answer Linux gives - rather than a fault on first touch.
            if let Err(e) = file.inode().mmap_validate(offset as u64, len as u64) {
                return err_of(e);
            }
            // The name the mapping reports, taken from the descriptor now
            // because taking it later means searching the filesystem tree for
            // the inode (see `File::display_name`). A descriptor that was never
            // opened by a path has none, and gets a blank column - which is what
            // Linux prints for a mapping it cannot name either.
            let name = file
                .label()
                .map(|path| alloc::sync::Arc::from(path.as_str()));
            crate::sched::map_frames(
                base,
                len,
                mf,
                crate::vfs::MappedInode::new(
                    file.inode(),
                    // The descriptor's own answer - what `fstat` reports, so the
                    // two files agree by construction.
                    Some(match file.dev() {
                        Some(dev) => dev,
                        None => match file.label() {
                            Some(path) => crate::vfs::mount::dev_of_path(&path),
                            None => crate::vfs::mount::dev_of_inode(&file.inode()),
                        },
                    }),
                ),
                offset,
                shared,
                name,
                description_room,
            );
        }
        // A node with no storage behind it cannot be mapped at all, and the
        // answer is Linux's: `ENODEV`, from a file whose `f_op->mmap` does not
        // exist. Measured on Linux 7.2.14 (the p.c/q.c probes): a
        // directory, a FIFO, a socket, `/dev/null` and every `procfs`/`sysfs`
        // file are `-1 ENODEV`, while `/etc/hostname` maps. Asked here, before
        // the two copy arms below, because both of them spend frames on a node
        // they cannot serve - and the private one spends them on a *fault*
        // instead, so the failure a program sees is a SIGSEGV on the page it
        // touched rather than an errno at the call. That is exactly how
        // `mkfontscale` died: it maps every entry of the directory it scans, a
        // directory was accepted, and the first read of it killed the process
        // (the lane's serial log's `PFDIAG`, and the guest's own
        // `strace`: `mmap(NULL, 4096, PROT_READ, MAP_PRIVATE, 4, 0)` on
        // `./.local`, `st_mode=S_IFDIR|0700`, then `killed by SIGSEGV`).
        Some(file) if !file.inode().mappable() => return err::ENODEV,
        // An ordinary file, mapped privately: the pages arrive on the faults
        // that need them, so `mmap` is a statement about addresses again -
        // measured, a 189 MB shared object cost 3.4 s *inside the call* while
        // this was an eager copy (`docs/notes/` §10.15, item 176). `MAP_SHARED`
        // keeps the copy below: sharing without writeback would alias a file
        // this kernel cannot write back to.
        Some(file) if !shared => {
            let name = file
                .label()
                .map(|path| alloc::sync::Arc::from(path.as_str()));
            // The descriptor's own device, resolved before the VMA exists: a
            // mapping's identity is compared under the VMA lock, and asking the
            // mount table from there takes the task table in the opposite order
            // (table -> vmas in faults and procfs) and deadlocks.
            let dev = match file.dev() {
                Some(dev) => dev,
                None => match file.label() {
                    Some(path) => crate::vfs::mount::dev_of_path(&path),
                    None => crate::vfs::mount::dev_of_inode(&file.inode()),
                },
            };
            crate::sched::map_frames(
                base,
                len,
                mf,
                crate::sched::FilePages::new(file.inode(), Some(dev)),
                offset,
                false,
                name,
                description_room,
            );
        }
        // An ordinary file, shared or with no paging path: the bytes are read
        // in now, because a mapping this kernel cannot page is a copy of what
        // the file held and nothing tracks the file afterwards.
        Some(file) => {
            let inode = file.inode();
            for page in (base..base + len).step_by(PAGE_SIZE) {
                // The pages of a replaced range are gone; these are fresh
                // ones, zeroed as POSIX promises, and the tail of a mapping
                // past the end of the file keeps the zeros a short read leaves.
                let frame = match crate::mm::alloc_frames(0) {
                    Some(frame) => frame,
                    None => return err::ENOMEM,
                };
                let dest = unsafe {
                    core::slice::from_raw_parts_mut(
                        crate::mm::phys_to_virt(frame) as *mut u8,
                        PAGE_SIZE,
                    )
                };
                dest.fill(0);

                let start = offset + (page - base);
                let mut done = 0;
                while done < PAGE_SIZE {
                    match inode.read_at((start + done) as u64, &mut dest[done..]) {
                        Ok(0) => break,
                        Ok(n) => done += n,
                        Err(_) => break,
                    }
                }

                if crate::sched::current_map_user(page, frame, mf) < 0 {
                    return err::ENOMEM;
                }
            }
            // Every page is present, so this mapping has no VMA and no fault
            // will ever describe it; it is recorded beside the table so that
            // `/proc/<pid>/maps` can report it - under the name of the file it
            // was copied from, **and with that file's own offset, device and
            // inode**, which are the columns a reader recovers a file's layout
            // from.
            //
            // The three numbers are not the mapping's paging state, and that is
            // the point: Linux's `maps` describes where each page's *bytes came
            // from*, not whether the kernel can page it back. A private copy of
            // a file still has to name the file, or every tool that attributes
            // an address to a file and an offset - `pmap`, a crash reporter, a
            // JIT symboliser - reads offset 0 for every line and attributes
            // every address to the ELF header (`docs/notes/`
            // `07-chromium-analysis.md` §4b).
            let name = file
                .label()
                .map(|path| alloc::sync::Arc::from(path.as_str()));
            // The same pair `FilePages`/`MappedInode` report, from the same
            // door - a device node's own `rdev` first, else the mount table -
            // so a mapping and `fstat` cannot disagree about which filesystem
            // holds the bytes.
            let packed = match file.dev() {
                Some(dev) => dev,
                None => match file.label() {
                    Some(path) => crate::vfs::mount::dev_of_path(&path),
                    None => crate::vfs::mount::dev_of_inode(&inode),
                },
            };
            let dev = (
                crate::uevent::major_of(packed),
                crate::uevent::minor_of(packed),
            );
            crate::sched::record_eager_range(
                base,
                base + len,
                mf,
                name,
                Some(crate::mm::vma::RangeFile {
                    offset: offset as u64,
                    dev,
                    inode: inode.metadata().ino,
                }),
            );
        }
    }

    if pin {
        crate::sched::set_locked(base, base + len, true);
    }

    base as isize
}

/// `can_do_mlock()` for the `mmap` door: a zero `RLIMIT_MEMLOCK` without
/// `CAP_IPC_LOCK` refuses every pin, and this one is `EPERM`.
fn mmap_may_lock() -> bool {
    if crate::sched::current_credentials().capable(crate::cred::CAP_IPC_LOCK) {
        return true;
    }
    !crate::sched::current_rlimit(crate::abi::RLIMIT_MEMLOCK).is_some_and(|limit| limit.cur == 0)
}

/// `mlock_future_ok` (`mm/mmap.c:231`): a mapping that will be pinned has to
/// fit under `RLIMIT_MEMLOCK` on top of what the process already holds.
fn mmap_lock_admits(len: usize) -> bool {
    if crate::sched::current_credentials().capable(crate::cred::CAP_IPC_LOCK) {
        return true;
    }
    let limit = match crate::sched::current_rlimit(crate::abi::RLIMIT_MEMLOCK) {
        Some(limit) if limit.cur != crate::abi::RLIM_INFINITY => limit.cur as usize,
        _ => 8 * 1024 * 1024,
    };
    let page = crate::mm::pframe::PAGE_SIZE;
    let locked = (crate::sched::locked_pages() + len.div_ceil(page)) * page;
    locked <= limit
}

/// `mremap(old, old_size, new_size, flags, new_address)` — resize or move a
/// mapping.
///
/// The pages are the *same frames* before and after: a move re-maps them at the
/// new address and takes the old address away, with nothing copied and nothing
/// given back to the allocator. That is what lets a caller keep what a mapping
/// held across the call, which is the whole point of asking.
///
/// Without `MREMAP_MAYMOVE` the mapping can only be resized where it is: a
/// shrink always works, a grow works when the pages above are free, and
/// anything else answers `ENOMEM`. That last answer is load-bearing: musl's
/// `pthread_getattr_np` finds the bottom of a stack by probing with `mremap`
/// and reading `ENOMEM` as "still inside the mapping" and a failure of any
/// other kind as "here is the edge".
pub(super) fn handle_mremap(args: [usize; ARG_COUNT]) -> isize {
    // Every door that rewrites the VMA table takes the address space's
    // placement lock, so none can land between another's reservation and
    // its description.
    crate::sched::with_placement(|| handle_mremap_locked(args))
}

fn handle_mremap_locked(args: [usize; ARG_COUNT]) -> isize {
    use crate::mm::pframe::PAGE_SIZE;

    let (old_addr, old_len, new_len, flags, new_addr) =
        (args[0], args[1], args[2], args[3], args[4]);

    if old_len == 0 || new_len == 0 || !old_addr.is_multiple_of(PAGE_SIZE) {
        return err::EINVAL;
    }
    let old = crate::mm::pframe::align_up(old_len, PAGE_SIZE);
    let new = crate::mm::pframe::align_up(new_len, PAGE_SIZE);
    if old_addr
        .checked_add(old)
        .is_none_or(|end| end >= USER_LIMIT)
    {
        return err::EINVAL;
    }
    // A sealed range cannot be resized or moved - measured: `mremap` with
    // `MREMAP_MAYMOVE` on a sealed page is `EPERM`, and nothing moves. Asked
    // once here rather than per branch: shrinking, growing in place and moving
    // are all a change to the same promise.
    if crate::sched::user_range_sealed(old_addr, old) {
        return err::EPERM;
    }
    let may_move = flags & MREMAP_MAYMOVE != 0;
    let to_fixed = flags & MREMAP_FIXED != 0;
    // Linux: asking for a destination is asking to move there.
    if to_fixed && !may_move {
        return err::EINVAL;
    }

    // Every page has to be part of the mapping: mremap moves mappings, and a
    // hole has nothing in it to move. A *lazily*-mapped page counts as mapped
    // even though no frame is behind it, which is why the two questions are
    // asked separately - the frame travels if there is one, and the VMA travels
    // either way, so an untouched page of the old range becomes an untouched
    // page of the new one rather than an `EFAULT`. Whether each page is
    // *reachable from ring 3* travels with it, and the VMA's permission word
    // is the record of that: `handle_mmap` stores exactly the caller's prot
    // into it (`PROT_NONE` is the absence of `USER`), every fault populates
    // from the VMA's own flags, and `mprotect` rewrites both halves together.
    // Reading the live PTE as well would disagree with the VMA for a lazily
    // mapped page - no entry exists yet to read - and refusing such a page on
    // its absent bits was this loop's bug (`NOTES.md` §15.18).
    let mut frames = alloc::vec::Vec::new();
    for page in (old_addr..old_addr + old).step_by(PAGE_SIZE) {
        if !crate::sched::user_mapped(page) {
            return err::EFAULT;
        }
        let frame = crate::sched::user_frame_at(page);
        let reachable =
            crate::sched::vma_prot_at(page).is_some_and(|prot| prot.contains(MapFlags::USER));
        frames.push((frame, reachable));
    }

    if !to_fixed {
        // A shrink, or a grow into the pages just above.
        if new <= old {
            if let Err(e) = crate::sched::munmap_user(old_addr + new, old - new) {
                return e;
            }
            return old_addr as isize;
        }
        // Linux grows only into pages its VMA says are free; the same
        // description check as the plain hint above. A grow over untouched
        // space inside an existing mapping is `ENOMEM` without MAYMOVE - what
        // musl's `pthread_getattr_np` reads as "still inside the mapping"
        // (`NOTES.md` §15.18).
        if crate::sched::vma_range_free(old_addr + old, new - old) {
            // The grown tail is fresh anonymous memory: the range is claimed
            // and its pages arrive as they are touched, which is the same
            // zeros the eager mapping used to hand over.
            let room = match crate::sched::reserve_description() {
                Ok(room) => room,
                Err(e) => return e,
            };
            crate::sched::map_anon(
                old_addr + old,
                new - old,
                MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
                room,
            );
            return old_addr as isize;
        }
        if !may_move {
            return err::ENOMEM;
        }
    }

    // Move: either into the range the caller named, which is taken the way
    // `MAP_FIXED` takes one, or into the first free run big enough.
    let dest = if to_fixed {
        if new_addr % PAGE_SIZE != 0
            || new_addr
                .checked_add(new)
                .is_none_or(|end| end >= USER_LIMIT)
            // A destination overlapping the source would have its pages freed
            // underneath the move. Linux allows it; this does not, and says so.
            || new_addr < old_addr + old && old_addr < new_addr + new
        {
            return err::EINVAL;
        }
        if let Err(e) = crate::sched::munmap_user(new_addr, new) {
            return e;
        }
        new_addr
    } else {
        match crate::sched::take_mmap_range(new) {
            Some(dest) => dest,
            None => return err::ENOMEM,
        }
    };

    // The mapping's *description* comes out of the old place before anything
    // moves: the VMAs are what remember which object a page comes from, and a
    // range that arrived lazily at the old address must arrive lazily at the
    // new one rather than as somebody else's memory.
    //
    // Every node this move will need is reserved **here**, before a single
    // description is lifted: the lift clips the source run (a split, so two
    // nodes), each lifted description is reinserted with one of its own, and
    // the grown tail is one more. Reserving after the lift - which a first
    // draft of this fix did - let a refusal arrive with the pages already
    // moved and the mapping described by nothing (`docs/BUGS.md` BUG-013).
    let lifted = crate::sched::lift_count(old_addr, old);
    let mut rooms = alloc::vec::Vec::new();
    match crate::sched::reserve_split() {
        Ok(room) => rooms.push(room),
        Err(e) => return e,
    }
    for _ in 0..lifted + 1 {
        match crate::sched::reserve_description() {
            Ok(room) => rooms.push(room),
            Err(e) => return e,
        }
    }
    let mut rooms = rooms.into_iter();
    let split_room = match rooms.next() {
        Some(room) => room,
        None => return err::ENOMEM,
    };
    let taken = match crate::sched::take_vmas(old_addr, old, split_room) {
        Ok(taken) => taken,
        Err(e) => return e,
    };
    let delta = dest as isize - old_addr as isize;
    // The eagerly-mapped ranges travel with the pages: `take_vmas` returns none
    // for them (they carry no VMA), and a description left behind would hold
    // the old address and leave the new one placeable - the bug the occupancy
    // question was just taught to see.
    crate::sched::move_eager_ranges(old_addr, old, delta);

    // The pages go down before the old ones come away, so a mapping that
    // cannot be placed leaves the original intact rather than half moved. A
    // page that was never touched has no frame to carry, and is placed by the
    // VMA reinserted below.
    for (index, (frame, reachable)) in frames.iter().enumerate() {
        let Some(frame) = frame else {
            continue;
        };
        let mut mf = MapFlags::READ | MapFlags::WRITE;
        if *reachable {
            mf |= MapFlags::USER;
        }
        if !crate::sched::move_user_page(dest + index * PAGE_SIZE, *frame, mf) {
            return err::ENOMEM;
        }
    }
    // The descriptions go back, each with the node reserved for it above -
    // and the tail takes the last one. Nothing is asked for here, because
    // everything this move needed was asked for before the first description
    // left the table.
    for vma in taken {
        let Some(room) = rooms.next() else {
            return err::ENOMEM;
        };
        crate::sched::insert_vma(
            vma.start.wrapping_add_signed(delta),
            vma.end.wrapping_add_signed(delta),
            vma.prot,
            vma.kind,
            room,
        );
    }
    let Some(room) = rooms.next() else {
        return err::ENOMEM;
    };
    crate::sched::map_anon(
        dest + old,
        new - old,
        MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
        room,
    );
    // The frames moved with the mapping, so this frees nothing.
    crate::sched::unmap_user(old_addr, old);

    dest as isize
}

/// `munmap(addr, length)` — drop mappings.
///
/// Linux rounds the range outwards to whole pages and ignores holes, which is
/// what [`crate::sched::munmap_user`] does. Both halves of the mapping go: the
/// VMAs, which is what makes the address the process's, and the frames the
/// pages held, which come back to the allocator because nothing can reach them
/// once the entries are gone. A page of a lazily-mapped range that was never
/// touched has no frame to release, and releasing the VMA is the whole of
/// giving it back.
pub(super) fn handle_munmap(args: [usize; ARG_COUNT]) -> isize {
    // Every door that rewrites the VMA table takes the address space's
    // placement lock, so none can land between another's reservation and
    // its description.
    crate::sched::with_placement(|| handle_munmap_locked(args))
}

fn handle_munmap_locked(args: [usize; ARG_COUNT]) -> isize {
    let (addr, length) = (args[0], args[1]);
    if !addr.is_multiple_of(crate::mm::pframe::PAGE_SIZE) || length == 0 {
        return err::EINVAL;
    }
    if let Err(e) = crate::sched::munmap_user(addr, length) {
        return e;
    }
    0
}

/// `mprotect(addr, len, prot)` — change what a range of pages permits.
pub(super) fn handle_mprotect(args: [usize; ARG_COUNT]) -> isize {
    // Every door that rewrites the VMA table takes the address space's
    // placement lock, so none can land between another's reservation and
    // its description.
    crate::sched::with_placement(|| handle_mprotect_locked(args))
}

fn handle_mprotect_locked(args: [usize; ARG_COUNT]) -> isize {
    use crate::mm::pframe::PAGE_SIZE;

    let (addr, len, prot) = (args[0], args[1], args[2]);
    // The address itself is validated here, before anything is protected: a
    // caller that asked about a range starting mid-page gets `EINVAL` rather
    // than a silently rounded one. (musl's own `mprotect` *does* round, so a
    // program that wants the refusal has to ask through the raw door - which
    // is what `t-mprotect` does.)
    if !addr.is_multiple_of(PAGE_SIZE) {
        return err::EINVAL;
    }
    let len = crate::mm::pframe::align_up(len, PAGE_SIZE);
    if len == 0 {
        return 0;
    }

    let mut mf = MapFlags::READ;
    if prot & PROT_WRITE != 0 {
        mf |= MapFlags::WRITE;
    }
    if prot & PROT_EXEC != 0 {
        mf |= MapFlags::EXEC;
    }
    if prot != 0 {
        mf |= MapFlags::USER;
    }
    if let Err(e) = crate::sched::protect_user_range(addr, len, mf) {
        return e;
    }
    0
}

/// The x86_64 `struct itimerval`: two `struct timeval`s - `it_value` first,
/// `it_interval` second - 32 bytes in all.
const ITIMERVAL_SIZE: usize = 32;

/// Write `snapshot` out as a `struct itimerval`, zeroed for a disarmed one.
/// Second granularity is what the kernel's clock supports, so the usec
/// fields stay zero.
/// # Safety
/// `at` must be a writable user address for 32 bytes, as the callers checked.
unsafe fn write_itimerval(at: usize, snapshot: Option<crate::sched::ItimerSnapshot>) {
    let (value, interval) = match snapshot {
        Some(s) => (s.remaining_ticks, s.interval_ticks),
        None => (0, 0),
    };
    let hz = crate::hal::TICK_HZ as u64;
    // `{ it_interval, it_value }`, the same order the reader above uses.
    let words: [u64; 4] = [interval * 1000 / hz, 0, value * 1000 / hz, 0];
    unsafe {
        for (n, word) in words.iter().enumerate() {
            (at as *mut u64).add(n).write_unaligned(*word);
        }
    }
}

/// `setitimer(which, new_value, old_value)`.
///
/// All three timers expire, each against the clock its `which` names:
/// `ITIMER_REAL` counts the board's wall ticks, `ITIMER_VIRTUAL` the task's own
/// user ticks and `ITIMER_PROF` its user plus system ticks - the counters
/// `Task::cpu_user`/`cpu_system` have charged since §6.95/§6.99/§6.123. The
/// deadline's counter is carried in the state (`ItimerClock`) rather than
/// assumed by the scan, which is what makes a 100 ms CPU timer fire under a
/// spin and stay quiet under a sleep, as it does on Linux 7.2.14.
///
/// The judgement order is Linux's, measured in the final.c probe
/// and `width.c`: an unreadable `new_value` is `EFAULT` *before* a bad `which`
/// (`setitimer(3, BAD, 0) = 14`), the `timeval` shape is validated and `which`
/// is resolved, then the timer is **armed**, and only then is `old_value`
/// copied out. `side.c` measured the side effect that makes the last step
/// load-bearing: `setitimer(0, {10s}, old = BAD)` answers `EFAULT(14)` yet a
/// following `getitimer` reads `armed=yes it_value=9.999998` - Linux armed the
/// timer before it failed to write the old one. Checking `old_value` up front
/// (as this door used to) returns the same errno while leaving the timer
/// disarmed, which is a different machine state behind an identical answer.
/// Which question a door asks first is as much a promise as the errno it
/// returns (§6.124's rule, again).
pub(super) fn handle_setitimer(args: [usize; ARG_COUNT]) -> isize {
    let (which, new_ptr, old_ptr) = (args[0], args[1], args[2]);
    // `new_value` first: a bad pointer is EFAULT even when `which` is bogus.
    let (value_ticks, interval_ticks) = if new_ptr == 0 {
        // A NULL new_value disarms (the host's `nullvalue.c` read `armed=no`
        // after `setitimer(0, NULL, &old)`), and still reports the old value.
        (0, 0)
    } else {
        if !buffer_ok(new_ptr, ITIMERVAL_SIZE, false, true) {
            return err::EFAULT;
        }
        // `struct itimerval` is `{ it_interval, it_value }` - the *interval*
        // first, the value second. Reading them the other way round turns a
        // one-shot `it_value` into the interval and the interval into the
        // value, and the common `{0, 1s}` spelling - `ping`'s, and every
        // alarm-style use - then reads as "disarm": the timer is never armed
        // and whatever waited on it waits forever.
        let (isec, iusec, vsec, vusec) = unsafe {
            let word = |n: usize| (new_ptr as *const i64).add(n).read_unaligned();
            (word(0), word(1), word(2), word(3))
        };
        // The `tv_usec < 1s` checks and the round-up fold into milliseconds
        // are the man page's contract, spelled in `abi`. Linux validates the
        // shape before it resolves `which`; both answer EINVAL, so the order
        // is only observable through the side effect it does *not* leave.
        let (value_ms, interval_ms) = match abi::itimerval_ms(vsec, vusec, isec, iusec) {
            Ok(pair) => pair,
            Err(e) => return e,
        };
        let hz = crate::hal::TICK_HZ as u64;
        (value_ms * hz / 1000, interval_ms * hz / 1000)
    };
    // `which` is a 32-bit int: `2^32` names REAL, `2^32 + 3` is EINVAL. The
    // verdict returns the bounded index `itimer_swap` will use.
    let which = match abi::itimer_which_verdict(which) {
        Ok(w) => w,
        Err(e) => return e,
    };
    // The deadline is `value_ticks` of the clock this `which` names, and the
    // two CPU clocks count the arming task's own ticks - measured on Linux
    // 7.2.14: a 100 ms `ITIMER_VIRTUAL` fired while the process spun and never
    // while it slept, so an absolute wall tick would be the wrong counter.
    let clock = match which {
        crate::sched::ITIMER_REAL => crate::sched::ItimerClock::Wall,
        crate::sched::ITIMER_VIRTUAL => crate::sched::ItimerClock::TaskCpu,
        _ => crate::sched::ItimerClock::ProcessCpu,
    };
    let base = crate::sched::itimer_now(which);
    let new = if value_ticks == 0 {
        // A zero it_value disarms, exactly as the man page words it.
        None
    } else {
        Some(crate::sched::ItimerState {
            interval_ticks,
            deadline: base + value_ticks.max(1),
            clock,
        })
    };
    // Arm first, copy `old_value` second: the EFAULT on a bad old pointer is
    // about the copy, not about the timer Linux has already installed.
    let old = crate::sched::itimer_swap(which, new);
    if old_ptr != 0 {
        if !buffer_ok(old_ptr, ITIMERVAL_SIZE, true, true) {
            return err::EFAULT;
        }
        unsafe { write_itimerval(old_ptr, old) };
    }
    0
}

/// `getitimer(which, curr_value)`. Linux resolves `which` before it writes
/// `curr_value`: `getitimer(3, BAD)` is `EINVAL(22)`, while `getitimer(0, BAD)`
/// is `EFAULT(14)` (`final.c`). `which` is the same 32-bit int as above.
pub(super) fn handle_getitimer(args: [usize; ARG_COUNT]) -> isize {
    let (which, ptr) = (args[0], args[1]);
    let which = match abi::itimer_which_verdict(which) {
        Ok(w) => w,
        Err(e) => return e,
    };
    if !buffer_ok(ptr, ITIMERVAL_SIZE, true, true) {
        return err::EFAULT;
    }
    unsafe { write_itimerval(ptr, crate::sched::itimer_snapshot(which)) };
    0
}

/// `alarm(seconds)`.
///
/// The one-shot spelling of `setitimer(ITIMER_REAL)`. The answer is the time
/// the previous alarm had left, rounded up to seconds as the man page words
/// it - zero when no alarm was set.
pub(super) fn handle_alarm(args: [usize; ARG_COUNT]) -> isize {
    let seconds = args[0] as u64;
    let hz = crate::hal::TICK_HZ as u64;
    let new = if seconds == 0 {
        None
    } else {
        Some(crate::sched::ItimerState {
            interval_ticks: 0,
            // `alarm` is `setitimer(ITIMER_REAL)`, so its clock is the wall
            // tick - named rather than assumed, because the field is what the
            // scan compares against.
            clock: crate::sched::ItimerClock::Wall,
            deadline: crate::hal::ticks() + (seconds * hz).max(1), // itimer-wall-clock-deadline: ITIMER_REAL's own counter, compared by check_itimers
        })
    };
    match crate::sched::itimer_swap(crate::sched::ITIMER_REAL, new) {
        Some(s) if s.remaining_ticks > 0 => s.remaining_ticks.div_ceil(hz) as isize,
        _ => 0,
    }
}

/// The bytes of `struct sigevent` on x86_64: `sigev_value` (a `union sigval`),
/// the signal number, the notification kind, and the union that `SIGEV_THREAD_ID`
/// reads its `sigev_notify_thread_id` out of at offset 16.
const SIGEVENT_SIZE: usize = 32;
/// The bytes of `struct itimerspec`: two `struct timespec`s, `it_interval`
/// then `it_value`.
const ITIMERSPEC_SIZE: usize = 32;

/// `timer_create(clockid, sigevent*, timer_t*)` — make a POSIX interval timer.
///
/// The shape a libc actually sends, measured rather than read off the man
/// page: musl's `SIGEV_THREAD` — what `timer_create` with a callback compiles
/// to — is a *helper thread* blocked in `sigwaitinfo`, plus a kernel timer
/// with `sigev_notify = SIGEV_THREAD_ID` aimed at that thread's tid carrying
/// `SIGRTMIN`. So the notification kinds this kernel must honour to make a
/// callback timer work are `SIGEV_THREAD_ID` (below) and `SIGEV_NONE`; the
/// bare `SIGEV_SIGNAL` is honoured too, aimed at the creating task.
///
/// A timer belongs to the **thread group**, not to the task that made it -
/// the shape `docs/notes/` §2.11 (item 128) measured and landed: the table is
/// resolved through the leader, a sibling's `timer_delete` finds the timer, a
/// worker's timer outlives its maker, and a process-directed expiry goes to a
/// live thread that does not block the signal, leader first. Measured on the
/// guest the way Linux answers it (the truth.c probe: a worker's
/// `timer_create`, then the leader's `timer_delete` -> 0 on both). This
/// comment said the opposite for a while after the group table landed - the
/// stale sentence is exactly what the pin exists to catch.
///
/// A `clockid` this kernel has no clock for is refused with the errno Linux
/// uses for that clock (§6.123, §6.124), as is an out-of-range
/// `sigev_notify`, a signal number the kernel cannot queue, or a
/// `SIGEV_THREAD_ID` naming a thread outside the caller's group: a timer
/// aimed at another process's thread is a way to signal a process the caller
/// may have no right to signal.
pub(super) fn handle_timer_create(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    use crate::sched::{SIGEV_NONE, SIGEV_SIGNAL, SIGEV_THREAD_ID, TimerClock, TimerNotify};

    const CLOCK_REALTIME: usize = 0;
    const CLOCK_MONOTONIC: usize = 1;
    const CLOCK_PROCESS_CPUTIME_ID: usize = 2;
    const CLOCK_THREAD_CPUTIME_ID: usize = 3;
    const CLOCK_MONOTONIC_RAW: usize = 4;
    const CLOCK_REALTIME_COARSE: usize = 5;
    const CLOCK_MONOTONIC_COARSE: usize = 6;
    const CLOCK_BOOTTIME: usize = 7;
    const CLOCK_TAI: usize = 11;

    let (clockid, event, out) = (args[0], args[1], args[2]);

    // Linux copies the caller's `struct sigevent` in **before** it judges the
    // clock: a `sevp` it cannot read is `EFAULT` even when the clock number is
    // one it would refuse (the final.c probe: `create(999,
    // sevp=1)` and `create(4, sevp=1)` both answer 14 on the host, 7.2.14).
    // Copy the validated bytes now, but judge their *meaning* only after the
    // clock, because `create(4, bad notify)` is `EOPNOTSUPP` there, not
    // `EINVAL` — the clock's refusal outranks a broken sigevent (`§6.124`).
    let event_words = if event == 0 {
        None
    } else {
        if !buffer_ok(event, SIGEVENT_SIZE, false, from_user) {
            return err::EFAULT;
        }
        Some(unsafe {
            (
                (event as *const u64).read_unaligned(),
                ((event + 8) as *const i32).read_unaligned(),
                ((event + 12) as *const i32).read_unaligned(),
                ((event + 16) as *const i32).read_unaligned(),
            )
        })
    };

    // The clocks whose timeout this kernel can honour. `REALTIME` and
    // `MONOTONIC` (and `BOOTTIME`/`TAI`, which name the same tick counter with
    // a different epoch) are measured against the one clock the machine keeps.
    //
    // The rest are refused with the errno Linux itself uses, measured on the
    // host rather than read off a man page (the t.c probe,
    // 7.2.14): the raw/coarse pair (4, 5, 6) answers `EOPNOTSUPP` there - "this
    // clock exists, and this timer cannot be built on it" - each of the two
    // alarm clocks (8, 9) answers `EPERM` without `CAP_WAKE_ALARM`, a
    // capability this kernel's initial credentials hold (so a root caller is
    // served as its base clock), and a number no clock has is `EINVAL`, which
    // is Linux's answer too.
    //
    // `CLOCK_PROCESS_CPUTIME_ID` is **accepted**: the clock the timer counts
    // down is the owning thread group's own CPU time, which this kernel charges
    // per task and per address space (`§6.95`, `§6.99`), and a timer built on a
    // clock nobody accounts would be the one shape worse than a refusal. What a
    // timer armed on it must not do is count machine uptime - measured on the
    // host, a 30 ms CPU-time timer fired zero times across 200 ms of `usleep`
    // and once after a CPU burn (`§6.123`).
    //
    // `CLOCK_THREAD_CPUTIME_ID` is served by the `Thread` clock since §6.168:
    // the clock belongs to the thread that called `timer_create`, so the arm
    // carries that slot **and its generation** (a recycled slot must not read a
    // stranger's CPU), and `exit` latches the final reading and disarms the
    // timer - Linux's own answer, measured: `timer_settime` after the thread
    // dies is `ESRCH`, not `EINVAL`.
    let clock = match clockid {
        CLOCK_REALTIME | CLOCK_TAI => TimerClock::Wall,
        CLOCK_MONOTONIC | CLOCK_BOOTTIME => TimerClock::Monotonic,
        CLOCK_PROCESS_CPUTIME_ID => TimerClock::Process,
        // `CLOCK_THREAD_CPUTIME_ID` counts the **creating thread's** CPU and
        // stops when that thread exits - measured on Linux 7.3.4, so the clock
        // is named by the caller's slot and its generation rather than by a
        // reading taken now (the t2.c/t3.c/t4.c probes, `§6.168`).
        CLOCK_THREAD_CPUTIME_ID => TimerClock::Thread {
            thread: crate::sched::current(),
            generation: match crate::sched::current_generation() {
                Some(generation) => generation,
                None => return err::EINVAL,
            },
            frozen: None,
        },
        CLOCK_MONOTONIC_RAW | CLOCK_REALTIME_COARSE | CLOCK_MONOTONIC_COARSE => {
            return err::EOPNOTSUPP;
        }
        // The two alarm clocks are `CAP_WAKE_ALARM`'s: measured on the host as
        // an unprivileged caller, both answer `EPERM`, and the initial
        // credentials hold the bit, so a root timer is served as its base clock
        // - there is no suspend for an alarm to reach through (`timerfd_create`
        // beside it takes the same guard).
        8 | 9 /* CLOCK_REALTIME_ALARM / CLOCK_BOOTTIME_ALARM */ => {
            if !crate::sched::current_credentials().capable(crate::cred::CAP_WAKE_ALARM) {
                return err::EPERM;
            }
            TimerClock::Wall
        }
        _ => return err::EINVAL,
    };

    // A NULL `sigevent` is the man page's own spelling of the default: a
    // `SIGALRM` to the process with a null payload. Its *content* is judged
    // after the clock (a refused clock wins over a broken sigevent) but before
    // the output pointer (a broken sigevent wins over a bad `timer_t*`) — the
    // host measures `create(0, bad notify, out=1)` as `EINVAL`, and
    // `create(0, NULL, out=1)` as `EFAULT` (`§6.124`).
    let (signo, value, notify) = if let Some((value, signo, kind, tid)) = event_words {
        let kind = kind as u32;
        if kind != SIGEV_NONE && kind != SIGEV_SIGNAL && kind != SIGEV_THREAD_ID {
            return err::EINVAL;
        }
        if kind == SIGEV_NONE {
            (0, value, TimerNotify::None)
        } else {
            // The range this kernel can name: 1..=64 (`_NSIG`). musl's helper
            // waits on `SIGRTMIN` (32), and now any real-time number in the
            // range may be the timer's signal, with a disposition installable
            // for it too (stage B).
            if signo <= 0 || signo > crate::sched::signal::MAX_SIGNAL as i32 {
                return err::EINVAL;
            }
            if kind == SIGEV_THREAD_ID {
                // The thread the timer notifies, named in the caller's
                // namespace; a number that names nothing there is a request
                // this kernel cannot arm rather than a timer aimed at whichever
                // task wears that slot.
                let Some(thread) = pid_task(tid as isize) else {
                    return err::EINVAL;
                };
                (signo as u8, value, TimerNotify::Thread(thread))
            } else {
                (signo as u8, value, TimerNotify::Signal)
            }
        }
    } else {
        (crate::sched::signal::SIGALRM, 0u64, TimerNotify::Signal)
    };

    // The output pointer is the last thing judged: Linux has already decided
    // the clock and the sigevent by the time it copies the new `timer_t` out.
    if out == 0 || !buffer_ok(out, 4, true, from_user) {
        return err::EFAULT;
    }

    // The tid is validated against the caller's thread group inside the
    // scheduler's table, where the group is known. The clock id goes with the
    // clock: `/proc/<pid>/timers` reports `timer->it_clock`, which for the wall
    // clocks *is* the caller's number and for a CPU clock is the kernel's own
    // encoded form, so the table has to remember which one was asked for.
    let id = match crate::sched::timer_alloc(
        signo,
        value,
        notify,
        clock,
        abi::timer_clock_word(clockid as i32),
    ) {
        Ok(id) => id,
        Err(e) => return e,
    };
    // The id the caller holds. Linux hands out an `int`; a libc widens it into
    // its `timer_t`, so four bytes out is the whole answer.
    unsafe { (out as *mut i32).write_unaligned(id as i32) };
    0
}

/// `timer_settime(timerid, flags, new_value, old_value)`.
///
/// The `flags` word is Linux's 32-bit `unsigned int`: every bit past
/// `TIMER_ABSTIME` is **ignored**, not refused, and bit 0 is read as
/// `abi::timer_settime_absolute`. An absolute arm is served on both clock
/// families the timer can name: `CLOCK_MONOTONIC`/`BOOTTIME`'s instant is the
/// tick counter itself, and `CLOCK_REALTIME`/`TAI`'s wall instant is converted
/// through the boot epoch and stored, so a `settimeofday` re-derives it
/// (`clock_was_set`). Only the CPU clocks refuse (`EINVAL` from the arm door,
/// before the timer is mutated) - their instant is on their own counter, which
/// stays the named gap (`§6.97`).
///
/// The judgement order is the host's, not a convenient one
/// (the final.c/oldarm.c probes, 7.2.14): the new-value
/// pointer and the flags word first, then the id and both `timespec`s, then
/// the `old_value` pointer. A bad id with a bad `old_value` is `EINVAL`, not `EFAULT`; a
/// malformed `tv_nsec` with a bad `old_value` is `EINVAL`, not `EFAULT`. And
/// Linux arms the timer **before** writing `old_value`: a call that answers
/// `EFAULT` there still leaves the timer running — measured as
/// `remaining=3599.999944756` seconds after a 3600 s arm. So the arm happens
/// under the scheduler's table borrow first, and only then does this layer
/// check and fill `old_value`.
///
/// Both fields of the new `itimerspec` are validated (a `tv_nsec` outside
/// `[0, 1e9)`, a negative second) before anything is armed, and a zero
/// `it_value` disarms without clearing the interval, exactly as Linux's does.
pub(super) fn handle_timer_settime(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (id, flags, new_ptr, old_ptr) = (args[0], args[1], args[2], args[3]);
    if new_ptr == 0 || !buffer_ok(new_ptr, ITIMERSPEC_SIZE, false, from_user) {
        return err::EFAULT;
    }
    // `flags` is read after the new pointer (Linux's `settime(good, ABSTIME,
    // new=1)` is `EFAULT`, not a judgement about the flag). Bit 0 asks for an
    // absolute deadline; every other bit is ignored (`§6.124`). Whether that
    // absolute arm can be exact is the timer's own clock's question, answered
    // by the arm door below before anything is mutated.
    let absolute = abi::timer_settime_absolute(flags);
    let (isec, insec, vsec, vnsec) = unsafe {
        let word = |n: usize| (new_ptr as *const i64).add(n).read_unaligned();
        (word(0), word(1), word(2), word(3))
    };
    let hz = crate::hal::TICK_HZ as u64;
    // `struct itimerspec` is `{ it_interval, it_value }` — the interval first.
    let interval_ticks = match abi::timespec_ticks(isec, insec, hz) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let value_ticks = match abi::timespec_ticks(vsec, vnsec, hz) {
        Ok(t) => t,
        Err(e) => return e,
    };
    // A wall absolute arm names a **wall** instant: the scheduler converts it
    // through the boot epoch and keeps the anchor it converted under, so a
    // settled clock can re-derive the deadline - the current tick, grid
    // included (`clock_was_set`). A monotonic absolute arm's `value_ticks`
    // already is the instant; the CPU clocks refuse an absolute arm below.
    let wall_instant = absolute.then(|| {
        (vsec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(vnsec as u64)
    });
    // The value, not a deadline: the deadline is against the **timer's own
    // clock**, which the scheduler holds and this layer does not (`§6.123`).
    // A CPU-time timer armed against `hal::ticks()` would count machine uptime
    // while claiming to count CPU time, and would expire during a sleep.
    //
    // The old state is read and replaced under one table borrow, so a caller
    // that arms and reads back in one call cannot see a state that never
    // existed. The id is judged here (a bad id answers `EINVAL`) and the timer
    // is armed here — before `old_value` is looked at, which is where Linux
    // puts the copy-out (`oldarm.c`).
    // Three answers now, because the clock can outlive nothing: a bad id is
    // `EINVAL`, and a thread-clock timer whose thread has exited is `ESRCH` -
    // the timer still exists (a following `timer_delete` answers 0) but has no
    // reading left to arm a deadline against, which is exactly Linux's word for
    // it (the disarm.c probe, `§6.168`).
    let (old_interval, old_remaining) =
        match crate::sched::timer_arm(id, interval_ticks, value_ticks, absolute, wall_instant) {
            crate::sched::TimerArm::Armed(interval, remaining) => (interval, remaining),
            crate::sched::TimerArm::NoSuchTimer => return err::EINVAL,
            crate::sched::TimerArm::ClockGone => return err::ESRCH,
            crate::sched::TimerArm::ClockNotAbsolute => return err::EINVAL,
        };
    if old_ptr != 0 {
        if !buffer_ok(old_ptr, ITIMERSPEC_SIZE, true, from_user) {
            return err::EFAULT;
        }
        unsafe { write_itimerspec(old_ptr, old_interval, old_remaining) };
    }
    0
}

/// `timer_gettime(timerid, curr_value)` — the interval and the time left, in
/// a `struct itimerspec`. A disarmed or expired-then-one-shot timer answers a
/// zero value with its interval intact, which is what Linux reports.
///
/// The id is judged **before** the output buffer: the host measures
/// `gettime(bad, curr=1)` as `EINVAL`, not `EFAULT`
/// (the final.c probe, 7.2.14). A bad pointer with a good id
/// is `EFAULT`; the two questions are not asked in the same order here as
/// `timer_settime` asks its `old_value`, and that asymmetry is Linux's (`§6.124`).
pub(super) fn handle_timer_gettime(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let (id, ptr) = (args[0], args[1]);
    let Some((interval, remaining)) = crate::sched::timer_state(id) else {
        return err::EINVAL;
    };
    if ptr == 0 || !buffer_ok(ptr, ITIMERSPEC_SIZE, true, from_user) {
        return err::EFAULT;
    }
    unsafe { write_itimerspec(ptr, interval, remaining) };
    0
}

/// `timer_getoverrun(timerid)` — how many expiries arrived while the previous
/// signal was still unread.
pub(super) fn handle_timer_getoverrun(args: [usize; ARG_COUNT]) -> isize {
    match crate::sched::timer_overrun(args[0]) {
        Some(count) => count as isize,
        None => err::EINVAL,
    }
}

/// `timer_delete(timerid)` — free the timer. The id dies with it.
pub(super) fn handle_timer_delete(args: [usize; ARG_COUNT]) -> isize {
    if crate::sched::timer_remove(args[0]) {
        0
    } else {
        err::EINVAL
    }
}

/// Write `(interval, remaining)` ticks out as a `struct itimerspec`, the
/// interval at offset 0 and the value at 16.
/// # Safety
/// `at` must be a writable user address for 32 bytes, as the callers checked.
unsafe fn write_itimerspec(at: usize, interval_ticks: u64, remaining_ticks: u64) {
    let hz = crate::hal::TICK_HZ as u64;
    let nsec_per_tick = 1_000_000_000 / hz;
    let split = |ticks: u64| (ticks / hz, (ticks % hz) * nsec_per_tick);
    let (isec, insec) = split(interval_ticks);
    let (vsec, vnsec) = split(remaining_ticks);
    unsafe {
        for (n, word) in [isec, insec, vsec, vnsec].iter().enumerate() {
            (at as *mut u64).add(n).write_unaligned(*word);
        }
    }
}

/// `sysinfo(info)` - fill the 112-byte Linux x86_64 `struct sysinfo`.
///
/// The numbers come from counters the kernel keeps anyway: uptime from the
/// tick count, memory from the frame allocator, the process count from the
/// task table. Loads, swap and the high-memory halves report zero - nobody
/// here measures them.
pub(super) fn handle_sysinfo(args: [usize; ARG_COUNT]) -> isize {
    let buf = args[0];
    const SYSINFO_SIZE: usize = 112;
    if !buffer_ok(buf, SYSINFO_SIZE, true, true) {
        return err::EFAULT;
    }
    let hz = crate::hal::TICK_HZ as u64;
    let ticks = crate::hal::ticks();
    let stats = crate::mm::frame_stats();
    let page = 4096u64;
    unsafe {
        core::ptr::write_bytes(buf as *mut u8, 0, SYSINFO_SIZE);
        let word = |offset: usize| (buf + offset) as *mut u64;
        word(0).write_unaligned(ticks / hz); // uptime
        // `loads[3]` at offsets 8/16/24: Linux's `get_avenrun(loads, 0,
        // SI_LOAD_SHIFT - FSHIFT)`, the same fixed-point averages
        // `/proc/loadavg` prints - one sample, two doors, and they must agree
        // (the p.c probe: `1.94` in the file beside
        // `loads[0] = 127456`, which is `3983 << 5`). Leaving these zero
        // answered "nothing has ever wanted the CPU", which is a fact only an
        // idle machine can state (`docs/notes/` §6.98).
        for (i, average) in crate::sched::loadavg::AVENRUN.get().into_iter().enumerate() {
            word(8 + i * 8).write_unaligned(crate::sched::loadavg::sysinfo_load(average));
        }
        word(32).write_unaligned(stats.total as u64 * page); // totalram
        word(40).write_unaligned(stats.free as u64 * page); // freeram
        (buf as *mut u16)
            .add(40)
            .write_unaligned(crate::sched::task_count() as u16); // procs
        (buf as *mut u32).add(26).write_unaligned(1); // mem_unit: bytes
    }
    0
}

/// `clock_gettime(clk_id, tp)` — get time.
///
/// `tp` points to a `struct timespec { tv_sec, tv_nsec }`.
///
/// Two clocks are distinguished the way Linux draws the line: the REALTIME
/// family answers with wall time - the RTC's boot anchor plus the tick count -
/// and everything monotonic answers with uptime alone. The distinction is the
/// contract TLS libraries live on: certificate validity is checked against
/// REALTIME and must see the calendar, while monotonic callers must never see
/// that anchor jump under them.
pub(super) fn handle_clock_gettime(args: [usize; ARG_COUNT]) -> isize {
    const CLOCK_REALTIME_COARSE: usize = 5;
    const CLOCK_MONOTONIC: usize = 1;
    const CLOCK_PROCESS_CPUTIME_ID: usize = 2;
    const CLOCK_THREAD_CPUTIME_ID: usize = 3;
    const CLOCK_MONOTONIC_RAW: usize = 4;
    const CLOCK_MONOTONIC_COARSE: usize = 6;
    const CLOCK_BOOTTIME: usize = 7;
    const CLOCK_BOOTTIME_ALARM: usize = 9;
    let (clk_id, tp) = (args[0], args[1]);
    // The clock id is checked before the destination, the way Linux is: a clock
    // the kernel does not keep is `EINVAL` whatever the `tp` is. Measured on the
    // host, `clock_gettime` accepts exactly `{0..=9, 11}` (`REALTIME`,
    // `MONOTONIC`, the two cputime clocks, `MONOTONIC_RAW`, the two coarse
    // clocks, `BOOTTIME`, the two alarm clocks and `TAI`) and answers `EINVAL`
    // for the `10` gap and every id from `12` up - including garbage like `42`
    // and `999`. The old handler fell through to wall-clock time for any id that
    // was not one of its monotonic list, so `clock_gettime(999, &ts)` returned `0`
    // with a number - the §4.2 success-for-a-thing-not-done: a caller probing
    // whether a clock exists was handed a plausible reading for a clock this
    // kernel never named.
    if !matches!(clk_id, 0..=9 | 11) {
        return err::EINVAL;
    }
    if tp == 0 {
        return err::EFAULT;
    }
    // The timespec goes into the caller's memory two words deep; a non-null but
    // unmapped pointer must answer EFAULT here, as `clock_getres` and every
    // other writer does - not be written through blindly.
    if !buffer_ok(tp, 16, true, true) {
        return err::EFAULT;
    }
    // Return the elapsed time, anchored to the RTC's wall time for the
    // REALTIME clocks. `since_boot_nanos` interpolates within the current tick
    // via the TSC, so a fast syscall reports a true sub-millisecond delta
    // instead of snapping to the 4 ms grid the tick counter alone gives.
    //
    // The two *coarse* clocks are the exception, and they are the reason their
    // `clock_getres` answer is the tick: Linux's coarse clocks are the tick's
    // own reading, not an interpolated one - measured on the host
    // (the k.c probe, 5000 back-to-back reads) `MONOTONIC_COARSE`
    // moved **0** times and `REALTIME_COARSE` once by a millisecond, while
    // `MONOTONIC` moved 5000 times in 20 ns steps. On this kernel they used to
    // be as fine as the fine clocks (4827 distinct steps in 5000 reads), which
    // is not coarse at all: a caller that picks `_COARSE` for its cheapness was
    // paying the full read and being handed a value that claimed otherwise.
    // Whole ticks is also what makes the value and its advertised resolution
    // agree - `§6.97`.
    let coarse = matches!(clk_id, CLOCK_REALTIME_COARSE | CLOCK_MONOTONIC_COARSE);
    let elapsed = if coarse {
        crate::hal::ticks().saturating_mul(crate::hal::ns_per_tick())
    } else if matches!(clk_id, CLOCK_PROCESS_CPUTIME_ID | CLOCK_THREAD_CPUTIME_ID) {
        // The two cputime clocks are not clocks at all in the sense the others
        // are: they report **CPU time**, which stands still while the task
        // sleeps and covers only what the machine charged to it. This kernel
        // answered them with `since_boot_nanos` - machine uptime - which every
        // caller reads as its own CPU time and is wildly wrong: measured on the
        // probe (the p.c probe, `§6.99`), a process 1.1 s into a
        // boot read `cpu=1113219 us` where Linux reads `46409 us`, and the
        // number advanced 301 ms across a 300 ms sleep where Linux advanced
        // 9 us. They also stayed in step with the machine rather than with the
        // task, so two threads of one process reported the same CPU.
        //
        // The counters to read are the ones `getrusage` and `/proc/<pid>/stat`
        // already answer from: the group's `utime + stime` for the process
        // clock (children's CPU is `cutime` and does **not** belong in it, the
        // way `RUSAGE_SELF` does not fold children either), and the current
        // thread's own pair for the thread clock. Their granularity is the
        // tick, which `clock_getres` now says for these two ids (`§6.97`'s rule
        // - a resolution is a promise about the readings).
        //
        // The time namespace touches neither: CPU time is not a clock anybody
        // re-bases, which is the comment below's own claim, and the offset table
        // already leaves these two ids out.
        let (utime, stime) = if clk_id == CLOCK_PROCESS_CPUTIME_ID {
            let (utime, stime, _cutime, _cstime) = crate::sched::current_cpu_ticks();
            (utime, stime)
        } else {
            crate::sched::current_thread_cpu_ticks()
        };
        utime
            .saturating_add(stime)
            .saturating_mul(crate::hal::ns_per_tick())
    } else {
        crate::hal::since_boot_nanos()
    };
    let monotonic = matches!(
        clk_id,
        CLOCK_MONOTONIC
            | CLOCK_PROCESS_CPUTIME_ID
            | CLOCK_THREAD_CPUTIME_ID
            | CLOCK_MONOTONIC_RAW
            | CLOCK_MONOTONIC_COARSE
            | CLOCK_BOOTTIME
            | CLOCK_BOOTTIME_ALARM
    );
    let wall_ns = if monotonic {
        0
    } else {
        crate::hal::boot_epoch_nanos()
    };
    // The caller's time namespace moves some of these clocks and none of the
    // others, which is the whole point of the kind and is measured rather than
    // guessed (§6.3, `docs/notes/probes/probe-timens5.c`/`7.c`): the three monotonic
    // clocks that are not the coarse *raw* hardware counter all read through the
    // monotonic offset, `BOOTTIME` through its own, and REALTIME, TAI and the
    // two cputime clocks are untouched - a certificate's validity must not move
    // because a namespace wanted an earlier uptime, and CPU time is not a clock
    // anybody re-bases.
    //
    // The offset is added to the *nanosecond* total rather than to each half, so
    // a negative offset cannot hand userland a negative `tv_nsec`: the
    // normalization below is `div_euclid`/`rem_euclid`, which is what keeps the
    // two fields in the shape a `timespec` promises. Zero for every task that
    // never entered a namespace, so an ordinary clock read is unchanged.
    let (monotonic_offset, boottime_offset) = crate::sched::time_offsets();
    let offset = match clk_id {
        CLOCK_MONOTONIC | CLOCK_MONOTONIC_RAW | CLOCK_MONOTONIC_COARSE => monotonic_offset,
        CLOCK_BOOTTIME | CLOCK_BOOTTIME_ALARM => boottime_offset,
        _ => 0,
    };
    let total = wall_ns as i64 + elapsed as i64 + offset;
    let secs = total.div_euclid(1_000_000_000);
    let nsecs = total.rem_euclid(1_000_000_000);
    unsafe {
        (tp as *mut i64).write_unaligned(secs);
        ((tp + 8) as *mut i64).write_unaligned(nsecs);
    }
    0
}

/// `gettimeofday(tv, tz)` — wall time as `struct timeval { tv_sec, tv_usec }`.
///
/// The same tick the `clock_gettime` family reports, in the microsecond unit
/// this call's struct spells: a `tv_usec` that stayed at nanosecond scale
/// would answer a million-fold too much to every caller that trusts it.
pub(super) fn handle_gettimeofday(args: [usize; ARG_COUNT]) -> isize {
    let tv = args[0];
    if tv == 0 {
        return err::EFAULT;
    }
    // Same as `clock_gettime`: the `timeval` is two words written into the
    // caller's pointer, so a non-null but unaddressable one is EFAULT.
    if !buffer_ok(tv, 16, true, true) {
        return err::EFAULT;
    }
    // gettimeofday has no monotonic variant - every caller wants the wall
    // clock, so the RTC anchor rides along here unconditionally. The TSC-
    // interpolated elapsed time gives a microsecond the 4 ms tick never could.
    let elapsed = crate::hal::since_boot_nanos();
    let total = crate::hal::boot_epoch_nanos() + elapsed;
    let secs = total / 1_000_000_000;
    let usecs = (total % 1_000_000_000) / 1000;
    unsafe {
        (tv as *mut i64).write_unaligned(secs as i64);
        ((tv + 8) as *mut i64).write_unaligned(usecs as i64);
    }
    0
}

/// `sethostname(name, len)` — give the caller's namespace the name `uname`
/// reports.
///
/// It used to answer 0 and remember nothing, which is why every boot began
/// with the same name and why `hostname` and `uname -n` could not be made to
/// agree. The name is kept where `/proc/sys/kernel/hostname` reads it, so the
/// two are one fact: a service that writes the file and a program that calls
/// `uname` see the same string.
///
/// It is the *namespace's* name and not the machine's, which is what Linux has
/// said since UTS namespaces existed: the name lives in `crate::uts` and this
/// writes the running task's copy of it, so a program that called
/// `unshare(CLONE_NEWUTS)` first renames only what is inside its own namespace
/// (`t-ns-uts` pins both halves).
pub(super) fn handle_sethostname(args: [usize; ARG_COUNT]) -> isize {
    let ptr = args[0];
    let len = args[1];
    // `CAP_SYS_ADMIN`, and it is checked **first**: measured on a real kernel as
    // a non-root caller, `sethostname(NULL, 100)` answers `EPERM` - not `EFAULT`
    // for the null pointer and not `EINVAL` for the length. The capability on a
    // UTS namespace is the one Linux gates every namespace's contents on, so it
    // outranks the argument checks rather than sitting beside them. The
    // effective-uid test is the one the entropy ioctls use for the same
    // capability.
    if crate::sched::current_identity().euid != 0 {
        return err::EPERM;
    }
    // Longer than a `utsname` field is refused rather than cut: the name is
    // kept in that field, and a caller that asked for seventy bytes would be
    // given back a name it never chose without being told it had been
    // shortened. EINVAL is what Linux answers for exactly this.
    if len > 64 {
        return err::EINVAL;
    }
    let mut bytes = [0u8; 64];
    if !crate::sched::read_user(ptr, &mut bytes[..len]) {
        return err::EFAULT;
    }
    let Ok(name) = core::str::from_utf8(&bytes[..len]) else {
        return err::EINVAL;
    };
    crate::sched::current_uts().set_nodename(name);
    0
}

/// `uname(buf)` — write system name/version info.
///
/// `buf` points to a `struct utsname`: six 65-byte NUL-terminated strings -
/// sysname, nodename, release, version, machine, domainname - 390 bytes in
/// all, which is the size every caller passes and the size this validates.
pub(super) fn handle_uname(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    let buf = args[0];
    let size = 390; // 6 fields × 65 bytes
    if !buffer_ok(buf, size, true, from_user) {
        return err::EFAULT;
    }
    unsafe {
        let base = buf as *mut u8;
        // All fields zeroed first.
        core::ptr::write_bytes(base, 0, size);
        let write_str = |offset: usize, s: &str| {
            let dst = base.add(offset);
            let bytes = s.as_bytes();
            let n = bytes.len().min(64);
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, n);
        };
        // sysname is "Linux": it is the answer to "what kernel is this", and
        // every configure script and package description that asks is asking
        // whether the answer is Linux. The kernel's own name goes in
        // `release`, which is where `uname -r` looks for it.
        write_str(0, "Linux");
        // nodename: the hostname, from the same place `/proc/sys/kernel/
        // hostname` reads it. Two answers to one question, kept in one place
        // so they cannot disagree - `hostname` and `uname -n` have to say
        // the same thing or a script that checks one against the other fails.
        write_str(65, &crate::sched::current_uts().nodename());
        // `uname -r` must answer the version the kernel was built with - it
        // is the same `CARGO_PKG_VERSION` `/proc/sys/kernel/osrelease`
        // reports, and the name of the `/lib/modules/<release>` directory
        // the image carries for modprobe, which xtask reads from the root
        // Cargo.toml (see `utils::kernel_release`). Three readers, one number.
        write_str(130, env!("CARGO_PKG_VERSION")); // release
        write_str(195, "#1 SMP PREEMPT mpos"); // version
        // `uname -m` must answer the machine the kernel is *built for*, not a
        // constant: a configure script or a `uname -m` test that gets
        // "x86_64" from an aarch64 kernel misdetects the host and picks the
        // wrong binaries. `cfg!` selects at compile time, so each machine says
        // its own true name and neither build pays a branch.
        write_str(
            260,
            if cfg!(target_arch = "aarch64") {
                "aarch64"
            } else {
                "x86_64"
            },
        ); // machine
        // domainname: read from the caller's namespace, the same one
        // `setdomainname(2)` writes and `/proc/sys/kernel/domainname` reports.
        // It used to be the constant `(none)` here, which made the third door
        // disagree with the other two: a program that set a domain and then
        // asked `uname` was told the domain it had just set was `(none)`.
        write_str(325, &crate::sched::current_uts().domainname());

        // §10.5's private disk-counter protocol *overrides two fields of the
        // answer above*; it does not replace it. On a machine booted for the
        // measurement (`xtask test`, whose command line carries `mpos.diskstat`
        // exactly when the sweep stages `t-diskbench`), `release` answers the
        // magic word (`abi::DISKSTAT_OSRELEASE_MAGIC`) and `version` carries one
        // row per registered disk, `<name>:<reads>:<writes>,` - rendered *here*,
        // at read time, because the counters move while the machine runs. A
        // *private* ABI word, disclosed in `crates/abi` and the UAPI table: no
        // real kernel's osrelease is a number, so nothing that parses these
        // fields can collide with it, and there is no other door for these
        // counts - `/proc/partitions` is column-parsed by tools and this kernel
        // has no sysfs attribute store.
        //
        // The two fields, and only the two: an armed boot still answers Linux's
        // sysname, this machine's name and the caller's nodename and
        // domainname, because every other program in the sweep reads them. The
        // first draft returned from here *before* writing them, and three
        // programs measured the zeroed fields as failures (`t-uname`'s three
        // claims, `t-ns-uts`'s four door claims and `t-clone`'s NEWUTS read-back
        // - the sweep arms the protocol whenever `t-diskbench` is staged, which
        // is the default).
        if crate::sched::current_diskstat() {
            let (release, version) = abi::diskstat_uts_fields();
            write_str(130, &release);
            write_str(195, &version);
        }
    }
    0
}

// `getrandom` fills from the same stream `/dev/urandom` reads; the handler
// lives in `abi`, where the host tests can exercise the boundary cases
// against a real slice.
// The rlimit family and the affinity/registration calls (`sched_getaffinity`,
// `sched_setaffinity`, `set_robust_list`, `get_robust_list`, `rseq`) are
// likewise in `abi`: their whole behaviour is argument shaping and table
// answers, and this module keeps only what has to touch the machine.

/// `futex(uaddr, op, val, utime, uaddr2, val3)` — the waiting primitive
/// threads are built on.
///
/// A real `FUTEX_WAIT` and `FUTEX_WAKE`, which is what a mutex needs, plus
/// the bitset forms a condvar and `thread::park_timeout` spell their timed
/// waits in: `FUTEX_WAIT_BITSET` sleeps until a wake, an absolute deadline -
/// `NULL` meaning never - or a changed word, whichever comes first, and
/// `FUTEX_WAKE_BITSET` wakes only the sleepers whose bits intersect the
/// waker's. Rust's std writes every timed park in the bitset form, so a
/// kernel without it parks a thread and never hears the alarm.
///
/// `val3` is the *sixth* argument. The fifth is `uaddr2`, which only the
/// requeue operations read and this kernel does not serve; reading `val3`
/// from its slot made every bitset wait see the zero `uaddr2` passes and
/// answer `EINVAL` - the answer a libc's lock retries on, forever, which is
/// how a program as lock-heavy as fish could spin before its first banner.
pub(super) fn handle_futex(args: [usize; ARG_COUNT]) -> isize {
    let (uaddr, op, val, timeout_ptr, uaddr2, val3) =
        (args[0], args[1], args[2], args[3], args[4], args[5]);
    if !buffer_ok(uaddr, 4, false, true) {
        return err::EFAULT;
    }
    // The operation is the low seven bits; above them sit FUTEX_PRIVATE_FLAG,
    // which says which table to look in - this kernel has exactly one - and
    // FUTEX_CLOCK_REALTIME, which only renames the clock an absolute timeout
    // reads, since every clock here answers off the one tick counter.
    let command = op & 0x7f;
    let realtime = op & nr::FUTEX_CLOCK_REALTIME != 0;

    match command {
        nr::FUTEX_WAIT | nr::FUTEX_WAIT_BITSET => {
            let bitset = if command == nr::FUTEX_WAIT_BITSET {
                if val3 == 0 {
                    return err::EINVAL;
                }
                val3 as u32
            } else {
                crate::sched::futex::BITSET_ANY
            };
            // FUTEX_WAIT's timeout counts from now; the bitset form names a
            // point on a clock, monotonic unless the realtime flag says the
            // wall clock instead.
            let deadline = if timeout_ptr != 0 {
                match futex_deadline(timeout_ptr, command == nr::FUTEX_WAIT, realtime) {
                    Ok(deadline) => deadline,
                    Err(e) => return e,
                }
            } else {
                None
            };
            crate::sched::futex::wait_bitset(uaddr, val as u32, bitset, deadline)
        }
        nr::FUTEX_WAKE => crate::sched::futex::wake(uaddr, val) as isize,
        nr::FUTEX_WAKE_BITSET => {
            if val3 == 0 {
                return err::EINVAL;
            }
            crate::sched::futex::wake_bitset(uaddr, val, val3 as u32) as isize
        }
        // The priority-inheritance trio. The word carries the owner's task id
        // and the two bits above it, and the operations are Linux's measured
        // answers (the probe.c probe): a free word is taken and
        // reads back the taker's id, the taker's own repeat is `EDEADLK`, a
        // stranger's `UNLOCK_PI` is `EPERM`, and a `FUTEX_CLOCK_REALTIME`
        // request is `ENOSYS` because these operations take no clock flag -
        // measured, and worth answering the way Linux does rather than
        // pretending the flag applied.
        nr::FUTEX_LOCK_PI | nr::FUTEX_TRYLOCK_PI | nr::FUTEX_UNLOCK_PI => {
            if op & nr::FUTEX_CLOCK_REALTIME != 0 {
                return err::ENOSYS;
            }
            // A PI word is read and written as one thirty-two-bit word, so
            // an address that does not sit on one is refused rather than
            // silently split: measured `EINVAL` on Linux for a `+1` address.
            if uaddr % 4 != 0 {
                return err::EINVAL;
            }
            match command {
                nr::FUTEX_LOCK_PI => {
                    let deadline = if timeout_ptr != 0 {
                        match futex_deadline(timeout_ptr, true, false) {
                            Ok(deadline) => deadline,
                            Err(e) => return e,
                        }
                    } else {
                        None
                    };
                    crate::sched::futex::lock_pi(uaddr, deadline)
                }
                nr::FUTEX_TRYLOCK_PI => crate::sched::futex::trylock_pi(uaddr),
                _ => crate::sched::futex::unlock_pi(uaddr),
            }
        }
        // `FUTEX_REQUEUE` and `FUTEX_CMP_REQUEUE`: a libc's
        // `pthread_cond_broadcast` hands its sleepers to a mutex in one step.
        // Linux's own argument spelling puts the wake count in `val`, the
        // requeue count in the timeout slot and the second word in `uaddr2`.
        // The destination is **never resolved**: measured on Linux 7.2.14, the
        // private spelling (which is what a libc sends) answers `0` for a NULL
        // destination - the moved sleepers are simply unreachable, exactly the
        // shape `requeue`'s docs describe - while an off-boundary one is still
        // `EINVAL`, because that is `get_futex_key`'s alignment test and it
        // runs before any table is looked at. So no `buffer_ok` on `uaddr2`:
        // a check there would refuse a call Linux serves. A `shared` spelling
        // is refused elsewhere (§6.36: the table is keyed by user address).
        // The comparison spelling compares after that - a word that moved is
        // `EAGAIN` with no place touched.
        nr::FUTEX_REQUEUE_OP | nr::FUTEX_CMP_REQUEUE_OP => {
            if uaddr % 4 != 0 || uaddr2 % 4 != 0 {
                return err::EINVAL;
            }
            if command == nr::FUTEX_CMP_REQUEUE_OP {
                crate::sched::futex::requeue(uaddr, val3 as u32, uaddr2, val, timeout_ptr)
            } else {
                crate::sched::futex::requeue_any(uaddr, uaddr2, val, timeout_ptr)
            }
        }
        // Linux has a dozen operations this kernel does not serve, and they are
        // not all the same kind of absence. `FUTEX_REQUEUE` and its compare
        // spelling are how a libc's `pthread_cond_broadcast` hands its waiters
        // to a mutex in one step; `FUTEX_LOCK_PI` and `FUTEX_UNLOCK_PI` are what
        // musl's `LOCK`/`UNLOCK` become once a process that *had* threads is
        // single-threaded again - and musl does not read the result, so a
        // refusal there is a lock that silently does not lock. Saying so once,
        // with the operation's name, is what makes the gap visible; the answers
        // themselves have not been decided here.
        other => {
            super::note_missing_futex_op(other);
            err::ENOSYS
        }
    }
}

/// `futex_requeue(2)`: `futex_requeue(struct futex_waitv waiters[2], flags,
/// nr_wake, nr_requeue)`.
///
/// Measured on Linux 7.2.11 with a `musl-gcc -static` probe
/// (the probe.c probe): the call's own `flags` word must be
/// zero, the two descriptors must be identical in their flag word, a negative
/// count is `EINVAL`, and the source's `val` is the comparison value - a word
/// that moved answers `EAGAIN` before any place is touched. The answer counts
/// the sleepers woken plus the ones moved; the destination word is never read,
/// so an unmapped destination is accepted and the moved sleepers are then
/// unreachable until someone wakes that address (Linux's own answer).
pub(super) fn handle_futex_requeue(args: [usize; ARG_COUNT]) -> isize {
    /// `struct futex_waitv` is fixed by the ABI: two u64s and two u32s.
    const WAITV_BYTES: usize = 24;
    const PAIR_BYTES: usize = WAITV_BYTES * 2;
    /// `FUTEX_32`, the per-waiter "the word is thirty-two bits" bit.
    const FUTEX_32: u32 = 0x02;
    /// The two bits that name a word size.
    const SIZE_MASK: u32 = 0x03;
    /// `FUTEX2_NUMA` / `FUTEX2_MPOL`: structurally valid (Linux serves both).
    const NUMA_MPOL: u32 = 0x04 | 0x08;

    let (waiters, flags, nr_wake, nr_requeue) = (args[0], args[1], args[2] as i32, args[3] as i32);
    if flags != 0 || waiters == 0 {
        return err::EINVAL;
    }
    if nr_wake < 0 || nr_requeue < 0 {
        return err::EINVAL;
    }
    if !buffer_ok(waiters, PAIR_BYTES, false, true) {
        return err::EFAULT;
    }

    let private = nr::FUTEX_PRIVATE_FLAG as u32;
    let structural = FUTEX_32 | private | NUMA_MPOL;
    // `(uaddr, val, flags)` for the source (index 0) and the destination (1).
    // `index` is the caller's array position, and every offset below is
    // computed from it - it is the address arithmetic, not a loop counter.
    let mut pair = [(0usize, 0u32, 0u32); 2];
    #[allow(clippy::needless_range_loop)]
    for index in 0..2 {
        let at = waiters + index * WAITV_BYTES;
        // The array is the caller's memory: the page check proved 24 readable
        // bytes, and the fields are read unaligned for the same reason the
        // `futex_waitv` array is.
        let val = unsafe { (at as *const u64).read_unaligned() };
        let uaddr = unsafe { ((at + 8) as *const u64).read_unaligned() } as usize;
        let word_flags = unsafe { ((at + 16) as *const u32).read_unaligned() };
        let reserved = unsafe { ((at + 20) as *const u32).read_unaligned() };
        if reserved != 0 || word_flags & !structural != 0 {
            return err::EINVAL;
        }
        if word_flags & SIZE_MASK != FUTEX_32 {
            return err::EINVAL;
        }
        if val > u32::MAX as u64 {
            return err::EINVAL;
        }
        if uaddr & 3 != 0 {
            return err::EINVAL;
        }
        pair[index] = (uaddr, val as u32, word_flags);
    }

    // "For now mandate both flags are identical" - measured: a private/shared
    // or size mismatch is EINVAL before any word is looked at.
    if pair[0].2 != pair[1].2 {
        return err::EINVAL;
    }
    if pair[0].2 & private == 0 {
        return err::EOPNOTSUPP;
    }
    if pair[0].2 & NUMA_MPOL != 0 {
        return err::EOPNOTSUPP;
    }
    // The source word: Linux reads it for the comparison value and answers
    // EFAULT when it cannot. The destination is never read.
    if !buffer_ok(pair[0].0, 4, false, true) {
        return err::EFAULT;
    }
    crate::sched::futex::requeue(
        pair[0].0,
        pair[0].1,
        pair[1].0,
        nr_wake as usize,
        nr_requeue as usize,
    )
}

/// `futex_waitv(2)` (449): sleep on several futex words at once, and be
/// woken by whichever one a waker names.
///
/// Linux's shape, measured on a 7.2.11 host before this arm was written: the
/// call's own `flags` word must be **zero** (`EINVAL` otherwise - the private
/// and size flags live on each waiter, not on the call); `nr` is `1..=128`
/// with a non-NULL array; each waiter is 24 bytes, `{ val, uaddr, flags,
/// __reserved }`; a waiter's `flags` carries exactly `FUTEX_32` (`0x02`) and
/// `FUTEX_PRIVATE_FLAG` (`0x80`), a size bit is required, and `__reserved`
/// must be zero; a word that has already moved answers `EAGAIN` *before* a
/// passed deadline is considered; an unaligned word is `EINVAL`; an
/// unreadable array or word is `EFAULT`; and the timeout is an absolute
/// timespec whose `clockid` is only examined when one is given
/// (`CLOCK_MONOTONIC` or `CLOCK_REALTIME`, anything else `EINVAL` - with a
/// NULL timeout the word is ignored, measured).
///
/// The **shared** spelling (a waiter without `FUTEX_PRIVATE_FLAG`) is refused
/// with `EOPNOTSUPP`. This kernel's wait table is one per user address, so two
/// processes' mappings of the same shared word cannot be matched - serving it
/// would be a sleeper no waker can reach, and a hang is the one answer the
/// caller cannot branch on. The refusal is named in `docs/uapi/` and pinned;
/// `FUTEX_WAIT`'s older arm has the same divergence recorded rather than
/// fixed.
pub(super) fn handle_futex_waitv(args: [usize; ARG_COUNT]) -> isize {
    /// Linux's `FUTEX_WAITV_MAX`: at most this many words in one wait.
    const WAITV_MAX: usize = 128;
    /// `struct futex_waitv` is fixed by the ABI: two u64s and two u32s.
    const WAITV_BYTES: usize = 24;
    /// `FUTEX_32`, the per-waiter "the word is thirty-two bits" bit. Linux
    /// spells it `FUTEX2_SIZE_U32`, and measured it is the *only* size
    /// `futex_waitv` accepts.
    const FUTEX_32: u32 = 0x02;
    const CLOCK_REALTIME_ID: usize = 0;
    const CLOCK_MONOTONIC_ID: usize = 1;

    let (waiters, nr, flags, timeout_ptr, clockid) = (args[0], args[1], args[2], args[3], args[4]);
    // "This syscall supports no flags for now" - Linux's own words, and the
    // reason a call carrying FUTEX_PRIVATE_FLAG here is EINVAL rather than a
    // private multi-wait.
    if flags != 0 {
        return err::EINVAL;
    }
    if nr == 0 || nr > WAITV_MAX || waiters == 0 {
        return err::EINVAL;
    }
    if !buffer_ok(waiters, nr * WAITV_BYTES, false, true) {
        return err::EFAULT;
    }
    let deadline = if timeout_ptr != 0 {
        let realtime = match clockid {
            CLOCK_REALTIME_ID => true,
            CLOCK_MONOTONIC_ID => false,
            _ => return err::EINVAL,
        };
        match futex_deadline(timeout_ptr, false, realtime) {
            Ok(deadline) => deadline,
            Err(e) => return e,
        }
    } else {
        None
    };

    let private = nr::FUTEX_PRIVATE_FLAG as u32;
    let valid = FUTEX_32 | private;
    // Bounded by WAITV_MAX, so this is the worst-case rule's cap (AGENTS §5).
    let mut waits = alloc::vec::Vec::with_capacity(nr);
    for index in 0..nr {
        let at = waiters + index * WAITV_BYTES;
        // The array is the caller's memory at the caller's alignment; the
        // page check above proved 24 readable bytes, and the fields are read
        // unaligned for the same reason `futex_deadline` reads its timespec
        // that way.
        let val = unsafe { (at as *const u64).read_unaligned() };
        let uaddr = unsafe { ((at + 8) as *const u64).read_unaligned() } as usize;
        let waiter_flags = unsafe { ((at + 16) as *const u32).read_unaligned() };
        let reserved = unsafe { ((at + 20) as *const u32).read_unaligned() };
        if reserved != 0 {
            return err::EINVAL;
        }
        if waiter_flags & !valid != 0 || waiter_flags & FUTEX_32 == 0 {
            return err::EINVAL;
        }
        if waiter_flags & private == 0 {
            // Named at the top: a shared word this kernel cannot key.
            return err::EOPNOTSUPP;
        }
        if !buffer_ok(uaddr, 4, false, true) {
            return err::EFAULT;
        }
        if uaddr & 3 != 0 {
            return err::EINVAL;
        }
        // `futex_validate_input`'s window: a thirty-two-bit word cannot be
        // asked for a value outside thirty-two bits.
        if val > u32::MAX as u64 {
            return err::EINVAL;
        }
        waits.push(crate::sched::futex::Wait {
            address: uaddr,
            expected: val as u32,
        });
    }
    crate::sched::futex::wait_multiple(&waits, deadline)
}

/// `futex_wake(2)` (454) - the futex2 spelling: wake up to `nr` waiters whose
/// bitset intersects `mask`, on one thirty-two-bit word, answering how many it
/// woke.
///
/// The call's own flag word names the word's shape (only `SIZE_U32`, measured)
/// and the private-table bit; a NUMA or policy word is `EOPNOTSUPP` because
/// this kernel has no node to name (`super::abi::futex2_word_flags`). The
/// private bit is *not* part of this kernel's key, exactly as `futex(2)`'s
/// `FUTEX_PRIVATE_FLAG` is not - one table keyed by user address - so a shared
/// wake reaches a private waiter here where Linux keeps two key spaces. That
/// divergence predates this call and is named in `docs/notes/` §6.34.
pub(super) fn handle_futex2_wake(args: [usize; ARG_COUNT]) -> isize {
    let (uaddr, mask, nr, flags) = (args[0], args[1], args[2], args[3]);
    if let Err(e) = super::abi::futex2_word_flags(flags) {
        return e;
    }
    let Ok(bitset) = super::abi::futex2_bitset(mask) else {
        return err::EINVAL;
    };
    if uaddr & 3 != 0 {
        return err::EINVAL;
    }
    if !buffer_ok(uaddr, 4, false, true) {
        return err::EFAULT;
    }
    // `nr` is an `int` in the ABI and measured answers `0` for zero *and* for a
    // negative count - Linux's walk simply runs no iterations.
    let nr = nr as i32;
    if nr <= 0 {
        return 0;
    }
    crate::sched::futex::wake_bitset(uaddr, nr as usize, bitset) as isize
}

/// `futex_wait(2)` (455) - park until a wake whose mask intersects this
/// waiter's bitset, the word stops matching `val`, or the deadline passes.
///
/// `val` and `mask` are thirty-two bits each for a `SIZE_U32` word: a `val`
/// above `u32::MAX` is `EINVAL` (measured) rather than truncated, and `mask` is
/// the bitset the wake has to intersect. The deadline is absolute and its
/// `clockid` is only read when a deadline is given, both measured - the same
/// rule `futex_waitv(2)` follows here, which is why the parse is the same
/// `futex_deadline` call (`false` = absolute).
/// `kcmp(pid1, pid2, type, idx1, idx2)` — compare two processes' kernel
/// resources by **identity**.
///
/// The answer is not a verdict: a successful call returns the comparison of two
/// kernel pointers, one of `0` (equal), `1` (`p1 < p2`), `2` (`p1 > p2`) or `3`
/// (`p1 == p2` but the resources are distinct). A caller reads it as an ordering,
/// which is why `0` here does **not** mean "success" the way it does everywhere
/// else in this interface.
///
/// **Measured on Linux 7.3.4** (the kcmp.c/kcmp2.c probes):
///
/// | type | compares | measured |
/// |---|---|---|
/// | `KCMP_FILE` (0) | two descriptors' **open file descriptions** | `dup`'d fds are `0`; two `open`s of one path are `2` |
/// | `KCMP_VM` (1) | address spaces | self/self `0`; across `fork` `2` (a copy, not shared) |
/// | `KCMP_FILES` (2) | descriptor tables | self/self `0` |
/// | `KCMP_FS` (3) | cwd/root/umask | self/self `0`; across `fork` `2` |
/// | `KCMP_SIGHAND` (4) | handlers | self/self `0`; across `fork` `2` |
/// | `KCMP_IO` (5) | I/O context | self/self `0` |
/// | `KCMP_SYSVSEM` (6), `KCMP_EPOLL_TFD` (7) | see below | `EPOLL_TFD` needs an `epoll_slot` |
///
/// The refusals, all measured: an unallocated descriptor is `EBADF`, a type at or
/// past `KCMP_TYPES` is `EINVAL`, and a pid naming nothing is `ESRCH`.
///
/// **What this serves, and the shape of the promise.** `KCMP_FILE` is served
/// completely, because this kernel's `File` has exactly the identity the call
/// asks about: `dup` gives two descriptors one `File`, and two `open`s of one
/// path give two. The other types are answered from the objects this kernel
/// actually holds - an address space is the group's, a handler table is the
/// group's, a cwd is the group's - so `self`/`self` is `0` and a forked child is
/// `2`, which is what Linux answers for the same pairs.
///
/// `KCMP_SYSVSEM` and `KCMP_EPOLL_TFD` are **refused** with `EINVAL`, which is a
/// named gap rather than a wrong answer: `KCMP_EPOLL_TFD`'s `idx` is a
/// `struct epoll_slot` pointer this door does not import, and swallowing it as a
/// number would compare two pointers the caller never meant.
pub(super) fn handle_kcmp(args: [usize; ARG_COUNT]) -> isize {
    const KCMP_FILE: usize = 0;
    const KCMP_VM: usize = 1;
    const KCMP_FILES: usize = 2;
    const KCMP_FS: usize = 3;
    const KCMP_SIGHAND: usize = 4;
    const KCMP_IO: usize = 5;
    const KCMP_SYSVSEM: usize = 6;
    const KCMP_EPOLL_TFD: usize = 7;
    const KCMP_TYPES: usize = 8;

    let (pid1, pid2, kind) = (args[0] as isize, args[1] as isize, args[2]);
    let (idx1, idx2) = (args[3], args[4]);
    if kind >= KCMP_TYPES {
        return err::EINVAL;
    }
    // `KCMP_EPOLL_TFD`'s `idx` is a **pointer to a `struct epoll_slot`**, not a
    // number, and Linux answers `EFAULT` for a `NULL` one (measured,
    // the kcmp3.c probe). This door does not import that struct,
    // so a non-`NULL` pointer is refused with `EINVAL` and a `NULL` one keeps
    // Linux's own `EFAULT` - the shape is named rather than approximated.
    if kind == KCMP_EPOLL_TFD && (idx1 == 0 || idx2 == 0) {
        return err::EFAULT;
    }
    // Both pids resolve, in order: Linux refuses the first that names nothing, and
    // `0` is not "the caller" here - it names no process, which is `ESRCH`
    // (measured).
    let Some(a) = crate::sched::named_process(pid1 as u32) else {
        return err::ESRCH;
    };
    let Some(b) = crate::sched::named_process(pid2 as u32) else {
        return err::ESRCH;
    };
    // The permission question is the ptrace one Linux asks, and this kernel already
    // has it under the name `may_signal`'s family uses. Measured: a caller may
    // compare its own processes, and a stranger's is `EPERM` without
    // `CAP_SYS_PTRACE`.
    // `may_inspect` is this kernel's `ptrace_may_access`: `Some(false)` is the
    // refusal, and `None` is a slot with no live task (which the resolve above
    // already ruled out, so it cannot answer `EPERM` on a stale slot).
    if crate::sched::may_inspect(a.slot()) == Some(false)
        || crate::sched::may_inspect(b.slot()) == Some(false)
    {
        return err::EPERM;
    }
    match kind {
        KCMP_FILE => {
            // The two descriptors, each taken out of its own process's table.
            let ta = match crate::sched::fds_of(a.slot()) {
                Some(t) => t,
                None => return err::ESRCH,
            };
            let tb = match crate::sched::fds_of(b.slot()) {
                Some(t) => t,
                None => return err::ESRCH,
            };
            // `EBADF` for a descriptor the process does not hold, and **both** are
            // checked before either is compared - Linux reports the first bad one.
            let fa = match ta.clone_at(idx1 as i32) {
                Ok(f) => f,
                Err(e) => return err_of(e),
            };
            let fb = match tb.clone_at(idx2 as i32) {
                Ok(f) => f,
                Err(e) => return err_of(e),
            };
            // `Arc::as_ptr` is the identity: one `File` behind two descriptors
            // shares it, two `open`s do not - which is exactly what the call asks.
            compare_ids(
                alloc::sync::Arc::as_ptr(&fa) as usize,
                alloc::sync::Arc::as_ptr(&fb) as usize,
            )
        }
        // These four are properties of the **thread group** in this kernel: an
        // address space, a cwd/root/umask triple, a handler table and an I/O
        // context are all shared by the group rather than per task. So the
        // comparison is between two groups, and the measured answers follow:
        // `self`/`self` is `0`, and a forked child is `2` because `fork` builds a
        // new group.
        KCMP_VM | KCMP_FS | KCMP_SIGHAND | KCMP_IO => compare_ids(
            crate::sched::group_identity(a.slot()),
            crate::sched::group_identity(b.slot()),
        ),
        // `KCMP_FILES`: the descriptor **tables**. A `clone(CLONE_FILES)` thread
        // shares one; a forked child gets its own copy.
        KCMP_FILES => compare_ids(
            crate::sched::fds_of(a.slot()).map_or(0, |t| alloc::sync::Arc::as_ptr(&t) as usize),
            crate::sched::fds_of(b.slot()).map_or(0, |t| alloc::sync::Arc::as_ptr(&t) as usize),
        ),
        // `KCMP_SYSVSEM` (6): the undo list of a SysV semaphore set. Measured,
        // **served** - `self/self` is `0` for any index (`kcmp3.c`) - because a
        // task's undo state belongs to its own group, so two lookups in one group
        // give one object. The `idx` is an index into that list, and this kernel
        // keeps no per-index records, so the group's identity *is* the answer for
        // every index - which is what the measurement shows for self/self.
        KCMP_SYSVSEM => compare_ids(
            crate::sched::group_identity(a.slot()),
            crate::sched::group_identity(b.slot()),
        ),
        // Reached only with a **non-NULL** `idx` (the guard above took the NULL
        // case as `EFAULT`): the shape is a `struct epoll_slot` this door does
        // not import, so it is refused by name.
        KCMP_EPOLL_TFD => err::EINVAL,
        // Unreachable: the guard at the top refused `kind >= KCMP_TYPES`. The
        // compiler cannot see into that guard, so the arm exists to make the
        // match exhaustive - and `EINVAL` is the answer it would give anyway.
        _ => err::EINVAL,
    }
}

/// The comparison Linux answers: `0` equal, `1` the first is lower, `2` the
/// second is lower. (`3` is "equal but distinct", which a pointer comparison
/// cannot produce; it exists for resources compared by content.)
fn compare_ids(a: usize, b: usize) -> isize {
    match a.cmp(&b) {
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Less => 1,
        core::cmp::Ordering::Greater => 2,
    }
}

pub(super) fn handle_futex2_wait(args: [usize; ARG_COUNT]) -> isize {
    const CLOCK_REALTIME_ID: usize = 0;
    const CLOCK_MONOTONIC_ID: usize = 1;

    let (uaddr, val, mask, flags, timeout_ptr, clockid) =
        (args[0], args[1], args[2], args[3], args[4], args[5]);
    if let Err(e) = super::abi::futex2_word_flags(flags) {
        return e;
    }
    if val > u32::MAX as usize {
        return err::EINVAL;
    }
    let Ok(bitset) = super::abi::futex2_bitset(mask) else {
        return err::EINVAL;
    };
    if uaddr & 3 != 0 {
        return err::EINVAL;
    }
    if !buffer_ok(uaddr, 4, false, true) {
        return err::EFAULT;
    }
    let deadline = if timeout_ptr != 0 {
        let realtime = match clockid {
            CLOCK_REALTIME_ID => true,
            CLOCK_MONOTONIC_ID => false,
            _ => return err::EINVAL,
        };
        match futex_deadline(timeout_ptr, false, realtime) {
            Ok(deadline) => deadline,
            Err(e) => return e,
        }
    } else {
        None
    };
    crate::sched::futex::wait_bitset(uaddr, val as u32, bitset, deadline)
}

/// Turn a futex `struct timespec *` into the nanosecond deadline
/// [`handle_futex`]'s wait keeps. `relative` (FUTEX_WAIT's spelling) counts
/// from now - on whichever clock the flags name, since a duration is a
/// duration; only the bitset waits name a point on a clock, monotonic by
/// default or the wall clock when `realtime` is set - the same clocks
/// `clock_gettime` answers, because a caller computing
/// `CLOCK_MONOTONIC + 5s` and handing it to `FUTEX_WAIT_BITSET` must agree
/// with itself. The "now" is `since_boot_nanos`, the clock the wait below
/// parks against: deriving it from the tick counter instead would be a second
/// clock one masked window apart from the first, which is the freeze of
/// 2026-10-24 (`docs/notes/` §6.23). A deadline already in the past comes
/// back as `Some(0)` and the wait answers `ETIMEDOUT` without sleeping.
fn futex_deadline(ts: usize, relative: bool, realtime: bool) -> Result<Option<u64>, isize> {
    if !buffer_ok(ts, 16, false, true) {
        return Err(err::EFAULT);
    }
    // The caller's timespec sits in *its* memory at whatever alignment its
    // own layout gave it - the kernel only asked that 16 readable bytes be
    // there - so the reads must not assume the 8-byte alignment the type
    // would have in kernel space.
    let sec = unsafe { (ts as *const i64).read_unaligned() };
    let nsec = unsafe { ((ts + 8) as *const i64).read_unaligned() };
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return Err(err::EINVAL);
    }
    let now_ns = crate::hal::since_boot_nanos() as u128;
    let target_ns = sec as u128 * 1_000_000_000 + nsec as u128;
    let deadline = if relative {
        now_ns.saturating_add(target_ns)
    } else if realtime {
        // The wall clock is the boot epoch plus the monotonic clock, which is
        // exactly what clock_gettime(CLOCK_REALTIME) reports; the caller's
        // wall-clock point comes back as the monotonic instant it names.
        let epoch_ns = crate::hal::boot_epoch_nanos() as u128;
        target_ns.saturating_sub(epoch_ns)
    } else {
        // The monotonic clock *is* `since_boot_nanos`.
        target_ns
    };
    if deadline <= now_ns {
        return Ok(Some(0));
    }
    Ok(Some(deadline as u64))
}

// `sched_getaffinity` / `sched_setaffinity` / the robust-list and rseq
// registrations live in `abi` - see the note above `futex`.

// ---------------------------------------------------------------------------
// The calls an ordinary libc reaches for
// ---------------------------------------------------------------------------

/// `time(tloc)` — seconds since the epoch.
///
/// The original spelling of the clock, and the one a program that only
/// wants `now` still reaches for: `date(1)`, a TLS library's first sanity
/// check, a log line. Same wall clock `clock_gettime(CLOCK_REALTIME)`
/// answers - the RTC anchor plus uptime. `tloc`, when given, is written
/// through as well as returned, which is the shape the man page specifies.
pub(super) fn handle_time(args: [usize; ARG_COUNT]) -> isize {
    let tloc = args[0];
    let secs = crate::vfs::now_seconds();
    if tloc != 0 {
        if !buffer_ok(tloc, 8, true, true) {
            return err::EFAULT;
        }
        unsafe {
            (tloc as *mut i64).write_unaligned(secs as i64);
        }
    }
    secs as isize
}

/// Convert an internal tick count (the PIT runs at `TICK_HZ`) into the `USER_HZ`
/// clock ticks Linux's `times()` reports. Linux truncates; so does this. `100`
/// is the `CLK_TCK` musl hardcodes and hands to `sysconf(_SC_CLK_TCK)`, so a
/// caller converting ticks to seconds divides by 100 and must get the same unit
/// back from the kernel - otherwise its CPU arithmetic is off by `TICK_HZ/100`.
///
/// The rule now lives in `crates/abi` (`clock_ticks_to_user_hz`), because the
/// scheduler's exit path asks the same question for a `SIGCHLD` record's
/// `si_utime`/`si_stime` and cannot name this module. This is the machine's
/// `TICK_HZ` supplied to that leaf, so the two report one unit - a second
/// multiply here is how a `times(2)` total and a child's record come to differ.
fn clock_ticks_to_user_hz(ticks: u64) -> u64 {
    crate::abi::clock_ticks_to_user_hz(ticks, crate::hal::TICK_HZ as u64)
}

/// `times(buf)` — this process's CPU time, in clock ticks.
///
/// `struct tms { clock_t tms_utime, tms_stime, tms_cutime, tms_cstime; }`, four
/// `long`s. The timer interrupt charges the running task's group `Mm` user or
/// system by the ring it interrupted, so `tms_utime`/`tms_stime` are the calling
/// process's real split CPU, reported in `USER_HZ` ticks; a reaped child's CPU
/// folds into `tms_cutime`/`tms_cstime` at the reap (Linux accumulates on
/// `wait`). The returned value is the elapsed clock, in the same `USER_HZ`
/// unit, so `(utime+stime)/elapsed` is unit-correct.
pub(super) fn handle_times(args: [usize; ARG_COUNT]) -> isize {
    let buf = args[0];
    let elapsed = clock_ticks_to_user_hz(crate::hal::ticks());
    if buf == 0 {
        return elapsed as isize;
    }
    if !buffer_ok(buf, 32, true, true) {
        return err::EFAULT;
    }
    let (utime, stime, cutime, cstime) = crate::sched::current_cpu_ticks();
    unsafe {
        core::ptr::write_bytes(buf as *mut u8, 0, 32);
        let put = |off: usize, ticks: u64| {
            ((buf + off) as *mut i64).write_unaligned(clock_ticks_to_user_hz(ticks) as i64)
        };
        put(0, utime);
        put(8, stime);
        put(16, cutime);
        put(24, cstime);
    }
    elapsed as isize
}

/// `getrusage(who, usage)` — resource use for self or for reaped children.
///
/// `struct rusage` opens with two `struct timeval`s (`ru_utime` then `ru_stime`)
/// and follows with fourteen `long` counters. `RUSAGE_SELF` reports the calling
/// process's real split CPU as the timer accumulated it; a `timeval` is absolute
/// wall-clock, so the tick count is divided by `TICK_HZ` for seconds and the
/// remainder scaled to microseconds. The fourteen byte/page counters are not
/// measured, so they stay zero - an honest "nothing measured" rather than a
/// plausible number. `RUSAGE_CHILDREN` reports the CPU of children already waited
/// for, which the reap folded into this process's child totals.
pub(super) fn handle_getrusage(args: [usize; ARG_COUNT]) -> isize {
    // `RUSAGE_*` are `int`s in the uapi, and Linux's generated syscall wrapper
    // reads the argument as one: the register's low 32 bits, sign-extended. So
    // `RUSAGE_CHILDREN` reaches a kernel as either `0x0000_0000_ffff_ffff` - what
    // a caller that wrote a 32-bit `-1` puts there, which is every compiled call
    // and every `syscall(2)` vararg - or `0xffff_ffff_ffff_ffff` for a caller
    // that sign-extended it itself. Comparing the whole 64-bit word accepts only
    // the second, so a libc's ordinary `getrusage(RUSAGE_CHILDREN, ..)` was
    // refused `EINVAL` here; the no-std suite spelled the sign-extended form and
    // so never saw it. Truncating to the `int` the ABI names accepts both, which
    // is what the migrated `t-times` pins.
    const RUSAGE_SELF: i32 = 0;
    const RUSAGE_THREAD: i32 = 1;
    const RUSAGE_CHILDREN: i32 = -1;
    let (who, usage) = (args[0] as u32 as i32, args[1]);
    if who != RUSAGE_SELF && who != RUSAGE_THREAD && who != RUSAGE_CHILDREN {
        return err::EINVAL;
    }
    // A null `usage` here is not "not interested" as it is on the wait doors -
    // `getrusage` has no other answer to give - so it goes to the writer like
    // any other pointer and comes back `EFAULT` from the check, which is what
    // Linux's own `copy_to_user` answers.
    //
    // `RUSAGE_SELF` is the process's own split CPU; `RUSAGE_CHILDREN` is the
    // CPU of children already waited for, which the reap folded into the
    // parent's child totals; `RUSAGE_THREAD` is **this thread's** own, which
    // Linux reports from the task rather than from the group.
    //
    // The two differ the moment a process has a second thread, and a kernel
    // that answered one with the other would be a shape that looks finished:
    // measured on Linux 7.2.14 (the b.c probe), a spinner thread
    // moved `RUSAGE_SELF`'s `ru_utime` 0.033 s -> 0.046 s while
    // `RUSAGE_THREAD` inside the idle main thread stayed at 0.031 s. This
    // kernel answers `EINVAL` for `who == 1` before the change - a valid
    // constant refused as if it were a bad argument, which is the shape a
    // caller cannot recover from (docs/notes/ §3's rule 2).
    let (utime, stime) = match who {
        RUSAGE_SELF => {
            let (u, s, _, _) = crate::sched::current_cpu_ticks();
            (u, s)
        }
        RUSAGE_THREAD => crate::sched::current_thread_cpu_ticks(),
        _ => {
            let (_, _, cu, cs) = crate::sched::current_cpu_ticks();
            (cu, cs)
        }
    };
    // The switch pair, by the same three-way split and off the same counters:
    // the group's own columns for `SELF`, this thread's for `THREAD`, the
    // group's child columns for `CHILDREN` - Linux's `cnvcsw`/`cnivcsw`, which
    // the reap folds in beside `cutime`/`cstime`.
    let switches = match who {
        RUSAGE_SELF => {
            let (v, iv, _, _) = crate::sched::current_switches();
            (v, iv)
        }
        RUSAGE_THREAD => crate::sched::current_thread_switches(),
        _ => {
            let (_, _, cv, civ) = crate::sched::current_switches();
            (cv, civ)
        }
    };
    // The resident peak's three-way split is simpler than the CPU's: Linux
    // keeps the high water on the process's shared signal struct, so SELF and
    // THREAD read the same own peak (the q.c probe reads them
    // equal), while CHILDREN reads the MAX of the children this process has
    // waited for (the u.c probe).
    let (own, children) = crate::sched::current_maxrss();
    let maxrss_kb = abi::rusage_maxrss(own, children, who == RUSAGE_CHILDREN);
    // The fault pair, by the same three-way split as the CPU and the switches:
    // `SELF` is the group's own count, `THREAD` this thread's own, and
    // `CHILDREN` the group's child total the reap folded in. Measured on Linux
    // 7.2.14 (the o.c probe): `RUSAGE_SELF 5227`,
    // `RUSAGE_THREAD 4557`, `RUSAGE_CHILDREN 4281` - three different numbers
    // for one field, which is what a constant cannot be.
    let (group_own, group_children, thread_own) = crate::sched::current_faults();
    // `ru_majflt` is a real counter now (`docs/BUGS.md` BUG-005): the mapped
    // object reports whether the fill read a device, so the two books are
    // separate facts. The reap folds both, measured - one cold read in a
    // child moved its parent's `cmajflt` 0 -> 1 (`probe-cmajflt.c`) - so
    // `RUSAGE_CHILDREN` reports the folded major total, not a zero.
    let current = crate::sched::current();
    let own_major = crate::sched::major_faults_of(current).unwrap_or(0);
    let both_major = crate::sched::major_faults_both_of(current).unwrap_or(0);
    let child_major = both_major.saturating_sub(own_major);
    let faults = match who {
        RUSAGE_THREAD => (thread_own, own_major),
        RUSAGE_CHILDREN => (group_children, child_major),
        _ => (group_own, own_major),
    };
    write_rusage(usage, utime, stime, maxrss_kb, switches, faults, true).unwrap_or_default()
}

/// `clock_getres(clk_id, res)` — the resolution a clock can deliver.
///
/// `struct timespec { tv_sec, tv_nsec }`. Two answers, and the pair is what
/// Linux's own table says: the clocks that read the free-running counter step
/// at the counter's quantum (1 ns on this machine's arithmetic, the machine's own
/// `ceil(10^9/CNTFRQ)` on the other - `hal::clock_resolution_nanos`), and the two
/// *coarse* clocks step at the tick, because that is what a coarse clock is.
///
/// The earlier version answered one tick for every clock, under a comment saying
/// the tick counter was the only source of time there was. That sentence had
/// been overtaken: `clock_gettime` had long interpolated the counter inside the
/// tick, and measured on the machine (the k.c probe) its
/// `CLOCK_MONOTONIC` step 616 ns while `CLOCK_MONOTONIC_COARSE` stepped 352 ns -
/// so the resolution was four million times coarser than the readings and the
/// coarse clock was not coarse at all. Measured on the host for the answer:
/// `MONOTONIC`/`BOOTTIME`/`TAI` resolve to `1 ns`, the two coarse clocks to
/// their tick (`1 ms` there, because their internal tick is 1 ms).
///
/// The id set is the *same* set `clock_gettime` accepts (`{0..=9, 11}`). It used
/// to be three ids shorter, so `clock_getres(CLOCK_TAI, ...)` - a clock this
/// kernel serves - came back `EINVAL` as if the number were malformed; that
/// disagreement between two doors over one argument is the defect
/// `docs/notes/` §6.97 records. Both alarm clocks are accepted too, and they
/// read like the clock they alarm from: `CLOCK_REALTIME_ALARM` is wall time,
/// `CLOCK_BOOTTIME_ALARM` is boot-relative, measured on the host as equal to
/// their bases to within the read (the m.c probe).
pub(super) fn handle_clock_getres(args: [usize; ARG_COUNT]) -> isize {
    const CLOCK_PROCESS_CPUTIME_ID: usize = 2;
    const CLOCK_THREAD_CPUTIME_ID: usize = 3;
    const CLOCK_REALTIME_COARSE: usize = 5;
    const CLOCK_MONOTONIC_COARSE: usize = 6;
    let (clk_id, res) = (args[0], args[1]);
    // The clock id is checked before the destination, the way Linux is and the
    // way `clock_gettime` in this file already is: a clock the kernel does not
    // keep is `EINVAL` whatever the `res` is, and the `10` gap plus every id
    // from `12` up are refused.
    if !matches!(clk_id, 0..=9 | 11) {
        return err::EINVAL;
    }
    if res != 0 {
        if !buffer_ok(res, 16, true, true) {
            return err::EFAULT;
        }
        // Three ids answer the tick, not the counter's quantum: the two coarse
        // clocks because that is the reading they *are*, and the two cputime
        // clocks because the counters they read are charged once per tick - a
        // resolution finer than the step the value moves in would be the §6.97
        // defect written the other way round. The rest divide the free-running
        // counter and answer its quantum.
        let nanos = match clk_id {
            CLOCK_REALTIME_COARSE
            | CLOCK_MONOTONIC_COARSE
            | CLOCK_PROCESS_CPUTIME_ID
            | CLOCK_THREAD_CPUTIME_ID => crate::hal::ns_per_tick(),
            _ => crate::hal::clock_resolution_nanos(),
        };
        unsafe {
            (res as *mut i64).write_unaligned(0);
            ((res + 8) as *mut i64).write_unaligned(nanos as i64);
        }
    }
    0
}

/// `waitid(idtype, id, infop, options, rusage)` — wait for one child and
/// describe it as a `siginfo_t`.
///
/// The modern wait: instead of a pid and a packed status word, `WEXITED` and
/// friends say which transitions count and the child arrives as an info record
/// `si_pid`, `si_status`, and a `si_code` saying whether it exited, was
/// killed, stopped or resumed. `WNOHANG` answers zero with `si_pid` cleared
/// when no child is ready, which is how a caller polls without blocking.
///
/// # Which child, in Linux's four idtypes
///
/// `idtype` and `id` name the subject, and the three selectors Linux serves are
/// one vocabulary here (`sched::WaitFor`), shared with `wait4`'s named child:
/// `P_ALL` is any child, `P_PID` is that child's pid *in the caller's
/// namespace* (`resolve_pid` - the same resolution `kill` uses), and `P_PGID`
/// is the group `id` names, with `0` meaning the caller's own (`current_pgid`).
/// The fourth, `P_PIDFD`, is answered `EINVAL` and named as a gap rather than
/// guessed at: this kernel has no pidfd family to resolve a descriptor through
/// (`docs/uapi/` §5.3), so a descriptor here names no task at all.
///
/// # The options word, and the two refusals it carries
///
/// Linux validates the whole word and the requested *event classes* before it
/// looks at any child: an unknown bit and a call that names none of
/// `WEXITED`/`WSTOPPED`/`WCONTINUED` are both `EINVAL` (measured on a current
/// host, both with the record cleared), where this handler used to answer 0 to
/// the second - a success for a wait nothing could satisfy, and the one shape a
/// caller cannot tell from "no event yet". The record is cleared *before* the
/// refusal, in Linux's order, so a caller that seeded one cannot read its own
/// bytes back as an answer.
///
/// Two of the three Linux-only bits are read: `__WCLONE` *narrows* to children
/// cloned with no exit signal or one other than `SIGCHLD`, `__WALL` widens to
/// both kinds, and neither means the non-clone children only
/// (`sched::ChildKind`) - the same reading `wait4` gives the same word, measured
/// in `docs/notes/probes/probe_wclone.c`. `__WNOTHREAD` is still accepted and ignored,
/// and it is the only one that is: this kernel has no second `wait` scan to
/// exclude a sibling group's children from.
///
/// # The fifth argument
///
/// `rusage` is filled like `wait4`'s for the same events and the same way (see
/// [`write_wait_rusage`]) - with one ordering difference, and it is Linux's own:
/// the `struct rusage` is copied **before** the info record, so an unwritable
/// `rusage` pointer is `EFAULT` with the record left as the caller wrote it,
/// where `wait4` has by then already written `*status` (measured,
/// `docs/notes/probes/probe_wait4_rusage.c` scenarios N and O, Linux 7.2.9).
pub(super) fn handle_waitid(args: [usize; ARG_COUNT], from_user: bool) -> isize {
    // `which`, `upid` and `options` are `int`s in Linux's signature
    // (`SYSCALL_DEFINE5(waitid, int, which, pid_t, upid, ...)`), so the upper
    // half of each register is not part of the argument - `wait4`'s note beside
    // its own unpacking says why that is a bug and not a formality.
    let (idtype, id, infop, options) = (
        args[0] as u32 as usize,
        args[1] as i32 as isize,
        args[2],
        args[3] as u32 as usize,
    );
    let rusage = args[4];

    // The wait first, the caller's memory second. Linux's `do_waitid` collects
    // (or refuses) inside `kernel_waitid` and copies out afterwards, so the
    // child is already gone when an `EFAULT` comes back, and a refusal that
    // never reached a child still writes the record. Measured whole,
    // `docs/notes/probes/probe_waitid_record.c`, Linux 7.2.9: P (a bad `rusage` still
    // collects), Q (a bad record still fills the rusage and still collects),
    // T/U/V/AD (a refusal still gets the record written).
    let answer = waitid_collect(idtype, id, options);

    // The rusage second, and only when something was *reported*: Linux guards
    // its copy with "the wait returned an event", so `EINVAL`, `ECHILD` and the
    // `WNOHANG` "nothing yet" leave the caller's struct alone (AB, AC, AE) while
    // a reported death fills it *before* the record is touched - which is what
    // leaves the record exactly as the caller wrote it when the rusage pointer
    // is the one that cannot be written (P).
    if let Some(reported) = &answer.reported
        && let Some(e) = write_wait_rusage(
            rusage,
            reported.cpu,
            reported.maxrss,
            reported.switches,
            (reported.minflt, 0),
            from_user,
        )
    {
        return e;
    }

    // The record last, on every path: a report writes the event, and a
    // refusal, an interrupted wait and the `WNOHANG` zero write the same six
    // words as zeros. Its own failure outranks the answer - Linux returns the
    // copy's `EFAULT` whatever the wait said - so `EINVAL`, `ECHILD` and the
    // "nothing yet" zero all become `EFAULT` when the record cannot be written
    // (T, U, V, AD, AF), where this handler used to refuse up front and never
    // write. A null record is "not interested" and legal: the caller that owns
    // nothing but the reap (W).
    if infop != 0 {
        let written = match &answer.reported {
            Some(reported) => abi::write_waitid_info(
                infop,
                reported.number as u32,
                reported.uid,
                reported.si_code,
                reported.status,
                from_user,
            ),
            None => abi::write_waitid_empty(infop, from_user),
        };
        if !written {
            return err::EFAULT;
        }
    }
    answer.code
}

/// What one `waitid` found, before any of the caller's memory is touched.
///
/// The two halves are independent, and keeping them apart is the whole of this
/// item: a call that is *refused* still writes the record (as zeros), and a
/// call that *reports* an event can still end in `EFAULT` from a pointer it
/// cannot write. Returning the errno from the middle of the handler - which is
/// what this door used to do - cannot express either.
struct WaitIdAnswer {
    /// What the door returns once the caller's pointers are served: zero for a
    /// report and for `WNOHANG`'s "nothing yet", an errno for a refusal.
    code: isize,
    /// The event to describe, when something was collected.
    reported: Option<Reported>,
}

impl WaitIdAnswer {
    fn refused(errno: isize) -> Self {
        Self {
            code: errno,
            reported: None,
        }
    }
}

/// One collected event, already in the vocabulary `siginfo_t` speaks.
struct Reported {
    /// The child's number in the **caller's** namespace - what `si_pid` says,
    /// off the record for a death (`wait_answer`) and off the live task for a
    /// stop or a resume.
    number: isize,
    si_code: i32,
    status: i32,
    uid: u32,
    cpu: (u64, u64),
    maxrss: u64,
    switches: (u64, u64),
    /// The child's own-plus-children minor faults, `ru_minflt` - off the record
    /// for a death, off the live task for a stop or a resume.
    minflt: u64,
}

// `waitid`'s option word, and the two sets this kernel reads out of it.
//
// The four `P_*` idtypes are Linux's, `P_PIDFD` included: the descriptor is
// resolved through the caller's own table and the pidfd inode (see
// `crate::vfs::pidfd`), which is Linux's `pidfd_get_pid`.
const P_ALL: usize = 0;
const P_PID: usize = 1;
const P_PGID: usize = 2;
const P_PIDFD: usize = 3;
const WNOHANG: usize = 0x1;
const WSTOPPED: usize = 0x2;
const WEXITED: usize = 0x4;
const WCONTINUED: usize = 0x8;
const WNOWAIT: usize = 0x0100_0000;
const __WNOTHREAD: usize = 0x2000_0000;
const __WALL: usize = 0x4000_0000;
const __WCLONE: usize = 0x8000_0000;
/// Every bit Linux's own `waitid` accepts; anything else is an unknown request
/// rather than a request to ignore.
const KNOWN: usize =
    WNOHANG | WSTOPPED | WEXITED | WCONTINUED | WNOWAIT | __WNOTHREAD | __WALL | __WCLONE;
/// The three classes of event a caller can ask to hear about. A call that asks
/// for none of them is refused rather than answered.
const CLASSES: usize = WEXITED | WSTOPPED | WCONTINUED;

/// The wait half of `waitid`: validate the word, resolve the selector, collect,
/// and classify what came back - touching no caller pointer at all.
///
/// Split out of [`handle_waitid`] for exactly that reason: the two writers that
/// do touch the caller run *after* this, in Linux's order, and a middle return
/// here is an answer that still has to be recorded.
fn waitid_collect(idtype: usize, id: isize, options: usize) -> WaitIdAnswer {
    use super::abi::{CLD_CONTINUED, CLD_STOPPED, CLD_TRAPPED};
    use crate::sched::{WaitFor, WaitPark, signal};

    if options & !KNOWN != 0 || options & CLASSES == 0 {
        return WaitIdAnswer::refused(err::EINVAL);
    }
    let me = crate::sched::current();
    // `O_NONBLOCK` is a property of the *descriptor*, so only a pidfd can carry
    // it into this door. Linux reads it here, not from the option word: a
    // blocking pidfd wait on a live process is `EAGAIN`, and the same call with
    // `WNOHANG` explicitly asked for is the zero record instead (measured,
    // `docs/notes/probes/probe_pidfd5.c`: the `F_SETFL(O_NONBLOCK)` form answers the
    // same `EAGAIN` as the `pidfd_open(..., O_NONBLOCK)` one).
    let mut nonblock = false;
    let sel = match idtype {
        P_ALL => WaitFor::Any,
        P_PID => match wait_pid_task(id) {
            Some(id) => WaitFor::Pid(id),
            None => return WaitIdAnswer::refused(err::ECHILD),
        },
        // A group is named by its leader's number, resolved the way
        // `setpgid`/`getpgid` resolve one; `0` is the caller's own group, and
        // a negative id is not a group at all (measured: `P_PGID, -1` is
        // `EINVAL`). A group whose leader is gone has no number to resolve
        // here, so it reads as none of this caller's children.
        P_PGID => {
            if id < 0 {
                return WaitIdAnswer::refused(err::EINVAL);
            }
            let group = if id == 0 {
                crate::sched::current_pgid()
            } else {
                match pid_task(id) {
                    Some(leader) => leader,
                    None => return WaitIdAnswer::refused(err::ECHILD),
                }
            };
            WaitFor::Pgid(group)
        }
        // A pidfd names the process through the caller's descriptor table.
        // Linux's order is measured and visible here: the options and the
        // idtype are read first (`EINVAL`), a negative id is `EINVAL` before
        // any table lookup, and only then is the descriptor resolved - a
        // number that names nothing, or a file that is not a pidfd, is
        // `EBADF` (`docs/notes/probes/probe_pidfd6.c`; a bad *record pointer* still
        // outranks that, because the record is written after this function
        // returns and `handle_waitid` turns the failed write into `EFAULT`).
        P_PIDFD => {
            if id < 0 {
                return WaitIdAnswer::refused(err::EINVAL);
            }
            let file = match crate::sched::current_fds().clone_at(id as i32) {
                Ok(file) => file,
                Err(_) => return WaitIdAnswer::refused(err::EBADF),
            };
            let inode = file.inode();
            let Some(pidfd) = inode.as_pidfd() else {
                return WaitIdAnswer::refused(err::EBADF);
            };
            // A descriptor whose task has been reaped (or whose slot now holds
            // another tenant) names nobody, and asking its selector would find
            // whatever took the slot. Linux answers `ECHILD` for it.
            if !crate::sched::pidfd_still_names(pidfd.id(), pidfd.generation()) {
                return WaitIdAnswer::refused(err::ECHILD);
            }
            nonblock = file.status() & crate::vfs::file::O_NONBLOCK != 0;
            WaitFor::Pid(pidfd.id())
        }
        // An idtype outside the four Linux defines is a request this kernel
        // cannot read.
        _ => return WaitIdAnswer::refused(err::EINVAL),
    };

    let stops = options & WSTOPPED != 0;
    let continues = options & WCONTINUED != 0;
    // A wait is answered about a death only when `WEXITED` asked for one. A
    // dead child under `WSTOPPED`/`WCONTINUED` alone is `ECHILD`, not "nothing
    // yet" - both for a pid and for a pidfd (measured,
    // `docs/notes/probes/probe_waitid_classes.c`).
    let exited = options & WEXITED != 0;
    // The same narrowing `wait4` reads out of its word - one function, so the
    // two doors cannot disagree about which children a `__W*` bit admits.
    let kind = wait_child_kind(options);
    let no_hang = options & WNOHANG != 0;
    // `WNOWAIT` reports without collecting: the event stays where the next
    // wait will find it, which is what a caller that wants to look before it
    // reaps asked for.
    let nowait = options & WNOWAIT != 0;
    // A non-blocking descriptor polls for the event and answers `EAGAIN` when
    // there is none - a different "nothing" from `WNOHANG`'s zero, which is why
    // the two cannot share a flag. `WNOHANG` wins when both are present, which
    // is Linux's measured answer (`probe_pidfd5.c` and the host run behind
    // `t-pidfd`'s non-blocking claims).
    let would_block = nonblock && !no_hang;

    let collected = if no_hang || would_block {
        crate::sched::poll_child_event(me, sel, kind, stops, continues, nowait, exited)
    } else if crate::sched::has_matching_children(me, sel, kind, exited) {
        match crate::sched::wait_child_event(me, sel, kind, stops, continues, nowait, exited) {
            WaitPark::Event(event) => Some(event),
            WaitPark::Interrupted => return WaitIdAnswer::refused(err::EINTR),
            WaitPark::NoChild => None,
        }
    } else {
        None
    };

    let Some(event) = collected else {
        // Nothing to report, and the two "nothing"s are different answers:
        // `WNOHANG` on a child that has not done anything yet is the zero the
        // caller polls for, while a selector that matches no child at all is
        // `ECHILD` - the wait could never be answered. `wait4` draws the line
        // in the same place. A non-blocking descriptor that *does* have such a
        // child is the third answer, `EAGAIN`.
        if would_block && crate::sched::has_matching_children(me, sel, kind, exited) {
            return WaitIdAnswer::refused(err::EAGAIN);
        }
        if no_hang && crate::sched::has_matching_children(me, sel, kind, exited) {
            return WaitIdAnswer {
                code: 0,
                reported: None,
            };
        }
        return WaitIdAnswer::refused(err::ECHILD);
    };

    // The siginfo layout, and the `CLD_*` code each event class writes, are
    // the ABI the libc's `W` macros and `waitid` wrappers read; it is spelled
    // in `abi`, tested on the host.
    //
    // `si_uid` comes with the event, and the two paths have it differently: a
    // death outlives its task slot, so the record it was collected from carries
    // the uid, while a stop or a resume names a child that is still in the
    // table and is asked through its identity. Linux fills it for all three
    // (measured: `CLD_EXITED`, `CLD_STOPPED`, `CLD_TRAPPED` and `CLD_CONTINUED`
    // all report the child's real uid) and reports `cred->uid` - the real id,
    // not the effective one.
    let (child, si_code, status, uid, cpu, maxrss, switches, minflt) = match event {
        crate::sched::WaitEvent::Exited {
            id,
            code,
            numbers,
            uid,
            dumped,
            utime,
            stime,
            nvcsw,
            nivcsw,
            maxrss,
            minflt,
            ..
        } => {
            let (si_code, status) = abi::exit_chld(code, dumped);
            (
                pid_answer(id, &numbers),
                si_code,
                status,
                uid,
                (utime, stime),
                maxrss,
                (nvcsw, nivcsw),
                minflt,
            )
        }
        // A stop under a tracer and a stop for the parent are two codes
        // (measured: `CLD_TRAPPED` and `CLD_STOPPED`), and the event's own word
        // cannot tell them apart - a ptrace signal-delivery stop carries
        // `PTRACE_EVENT_NONE`, exactly as a group stop does.
        crate::sched::WaitEvent::Stopped {
            id,
            signal,
            traced,
            utime,
            stime,
            ..
        } => (
            pid_answer(id, &[]),
            if traced { CLD_TRAPPED } else { CLD_STOPPED },
            signal as i32,
            live_uid(id),
            (utime, stime),
            crate::sched::maxrss_of(id).unwrap_or(0),
            crate::sched::switches_of(id).unwrap_or((0, 0)),
            crate::sched::minflt_of(id).unwrap_or(0),
        ),
        crate::sched::WaitEvent::Continued { id, utime, stime } => (
            pid_answer(id, &[]),
            CLD_CONTINUED,
            signal::SIGCONT as i32,
            live_uid(id),
            (utime, stime),
            crate::sched::maxrss_of(id).unwrap_or(0),
            crate::sched::switches_of(id).unwrap_or((0, 0)),
            crate::sched::minflt_of(id).unwrap_or(0),
        ),
    };

    WaitIdAnswer {
        code: 0,
        reported: Some(Reported {
            number: child,
            si_code,
            status,
            uid,
            cpu,
            maxrss,
            switches,
            minflt,
        }),
    }
}

/// The real uid of a child that is still in the task table, for the two event
/// classes that are reported while it is alive. Zero when there is nothing left
/// to ask - a task that exited and was reaped between the event and this read
/// - which is the same zero a cleared record carries.
fn live_uid(id: crate::sched::TaskId) -> u32 {
    crate::sched::identity_of(id)
        .map(|identity| identity.ruid)
        .unwrap_or(0)
}

// The legacy `getrlimit`/`setrlimit` pair, `prlimit64` and `membarrier`
// live in `abi` with the rest of the table-answer calls.
