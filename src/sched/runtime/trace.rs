use super::WaitEvent;
use super::child_signal::queue_signal;
use super::task::schedule;
use super::task::{ChildKind, Stop, SyscallStop, Table, Task, WaitFor, current};
use super::task::{read_retired, with_table};
use crate::abi::{
    PTRACE_EVENT_CLONE, PTRACE_EVENT_EXEC, PTRACE_EVENT_FORK, PTRACE_EVENT_NONE,
    PTRACE_EVENT_SECCOMP, PTRACE_EVENT_STOP, PTRACE_EVENT_VFORK, PTRACE_O_TRACECLONE,
    PTRACE_O_TRACEEXEC, PTRACE_O_TRACEFORK, PTRACE_O_TRACESECCOMP, PTRACE_O_TRACESYSGOOD,
    PTRACE_O_TRACEVFORK, SYSCALL_TRAP,
};
use crate::hal;
use crate::hal::{ABI_REG_COUNT, AbiRegs, ContextOps, UserFrame, UserFrameOps};
use crate::sched::policy::TaskId;
use crate::sched::signal;

pub fn has_tracer(id: TaskId) -> bool {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .is_some_and(|task| task.trace.tracer.is_some())
    })
}

/// Whether `id` is stopped: present, alive, and sitting in a stop.
pub fn is_stopped(id: TaskId) -> bool {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .is_some_and(|task| task.trace.stop.is_some())
    })
}

/// Bind `id` to `tracer`. Returns false when the task is gone or has exited,
/// which the syscall layer reports as `ESRCH`.
///
/// `seized` carries **which door** made the link, because Linux keeps that
/// distinction for the tracee's whole life: `PTRACE_INTERRUPT` refuses (with
/// `EIO`) a tracee that was merely attached, and the stop an interrupt raises
/// reports `PTRACE_EVENT_STOP` only for the seized pair. The three callers are
/// `TRACEME` and `ATTACH` (`false`) and `SEIZE` (`true`).
pub fn set_tracer(id: TaskId, tracer: TaskId, seized: bool) -> bool {
    with_table(|t| match t.tasks.get_mut(id.0).and_then(Option::as_mut) {
        Some(task) if !task.exited => {
            task.trace.tracer = Some(tracer);
            task.trace.seized = seized;
            true
        }
        _ => false,
    })
}

/// Whether `id`'s link was made by `PTRACE_SEIZE`. `false` for an untraced task,
/// which is the answer that keeps the two refusals apart: no tracer is `ESRCH`,
/// a tracer that attached is `EIO`.
pub fn is_seized(id: TaskId) -> bool {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .is_some_and(|task| task.trace.seized)
    })
}

/// The task tracing `id`, if any.
pub fn tracer_of(id: TaskId) -> Option<TaskId> {
    with_table(|t| t.tasks.get(id.0)?.as_ref()?.trace.tracer)
}

/// Ask a seized tracee to stop: the tracer's half of `PTRACE_INTERRUPT`.
///
/// It records the request rather than stopping anything, because the two halves
/// run in different tasks: this one is the **tracer**, and a stop is only
/// meaningful to the task that is stopped. `take_interrupt_request` is the other
/// half, run by the tracee where it can park itself.
///
/// The `SIGTRAP` that the resulting stop reports is Linux's own choice for an
/// interrupt (measured, the s.c probe: `WSTOPSIG` 5), and it is how a
/// tracer tells "I asked you to pause" from the `SIGSTOP` of an `ATTACH`.
pub fn request_interrupt(id: TaskId) -> bool {
    with_table(|t| match t.tasks.get_mut(id.0).and_then(Option::as_mut) {
        Some(task) if !task.exited && task.trace.tracer.is_some() => {
            // A task that is **already stopped** is at a stopping point now, and
            // Linux reports the interrupt there rather than waiting for a
            // boundary the tracee has not reached. Deferring it is not a
            // detail: a `SIGCONT` sent while the request is pending ends a
            // group stop and runs the tracee - past the boundary where the
            // interrupt would have been taken and past the point where the
            // tracer armed it. `strace`'s own startup is exactly this shape
            // (`SEIZE` + `INTERRUPT` + `SIGCONT`), and the lost stop made it
            // decode an `execve` it never saw enter (`docs/notes/` §6.121).
            if task.trace.stop.is_some() {
                task.trace.stop = Some(Stop {
                    signal: signal::SIGTRAP,
                    event: PTRACE_EVENT_STOP,
                    traced: true,
                    reported: false,
                    message: 0,
                    delivering: None,
                    syscall: None,
                    group: false,
                    listening: false,
                });
                task.trace.interrupt_requested = false;
            } else {
                task.trace.interrupt_requested = true;
            }
            true
        }
        _ => false,
    })
}

/// Whether `id` owes its tracer an interrupt stop, taken once.
pub fn take_interrupt_request(id: TaskId) -> bool {
    with_table(|t| match t.tasks.get_mut(id.0).and_then(Option::as_mut) {
        Some(task) => core::mem::take(&mut task.trace.interrupt_requested),
        None => false,
    })
}

/// The `PTRACE_O_*` word `id`'s tracer set.
pub fn trace_options(id: TaskId) -> usize {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .map_or(0, |task| task.trace.options)
    })
}

/// Record the options a tracer asked for. False when the task is gone.
pub fn set_trace_options(id: TaskId, options: usize) -> bool {
    with_table(|t| match t.tasks.get_mut(id.0).and_then(Option::as_mut) {
        Some(task) if !task.exited => {
            task.trace.options = options;
            true
        }
        _ => false,
    })
}

/// The register file `id` will resume with, if it is stopped.
///
/// A task that has never been out of the kernel has no snapshot to hand back:
/// a snapshot is what [`park`] takes, and nothing has parked it yet. What it has
/// instead is `user_resume` - the state the one-way door into ring 3 will read -
/// and that *is* its register file, not a description of one. The two cases are
/// told apart by `regs` being empty, which for a stopped task happens exactly
/// when nothing has parked it; [`attach_new_child`] is what creates such a task.
pub fn trace_regs(id: TaskId) -> Option<AbiRegs> {
    with_table(|t| {
        let task = t.tasks.get(id.0)?.as_ref()?;
        task.trace.regs.or_else(|| {
            // Only a *stopped* task that never ran: a running task's registers
            // are nobody's to report, which is why the stop is part of the
            // question rather than implied by it.
            let stopped = task.trace.stop.and(task.user_resume.as_ref())?;
            Some(context_regs(stopped, task.tls))
        })
    })
}

/// The register file a task that has never been out of the kernel would resume
/// with, in the order `PTRACE_GETREGS` reports it.
///
/// This is where the machine's frame meets the ABI's `user_regs_struct`, and
/// the machine side does the translation ([`UserFrameOps::to_user_regs`]): which
/// ABI field a register goes in is exactly what differs between one machine's
/// frame and another's, and the three slots this kernel has nothing for - no
/// syscall is in flight, so `orig_rax` is nothing; and `rcx`/`r11` are the two
/// the `syscall` instruction itself clobbers - are left zero there, the value
/// the ABI reads for a register nobody can be relying on.
fn context_regs(state: &UserFrame, tls: usize) -> AbiRegs {
    let mut regs = [0u64; ABI_REG_COUNT];
    state.to_user_regs(tls, &mut regs);
    regs
}

/// The other direction: turn a register file a tracer may have rewritten back
/// into the state the one-way door into ring 3 reads.
fn context_from_regs(regs: &AbiRegs) -> UserFrame {
    UserFrame::from_user_regs(regs)
}

/// Replace the register file `id` will resume with. False when the task is
/// gone, or is not stopped - a running task's registers are not the kernel's
/// to rewrite from another task, and `PTRACE_SETREGS` on a running tracee is
/// `ESRCH` on Linux too.
pub fn set_trace_regs(id: TaskId, regs: &AbiRegs) -> bool {
    with_table(|t| match t.tasks.get_mut(id.0).and_then(Option::as_mut) {
        Some(task) if !task.exited && task.trace.stop.is_some() => {
            match (task.trace.regs, task.user_resume.as_mut()) {
                // A task stopped before its first instruction has no snapshot
                // to replace: what a tracer edits here *is* the state the door
                // will read, so the edit has to land there or nowhere. The rule
                // is the same one `trace_regs` reads by, seen from the writing
                // side.
                (None, Some(state)) => *state = context_from_regs(regs),
                _ => task.trace.regs = Some(*regs),
            }
            true
        }
        _ => false,
    })
}

/// The debug registers `id` is stopped with, for `PTRACE_PEEKUSER`.
///
/// Gated on the same fact the register file is: a tracee that is running has no
/// stop to report these from, and Linux answers `ESRCH` for a request that
/// names one. Unlike the register file there is no "never ran" fallback - the
/// CPU's debug registers start empty, and `DebugRegs::default` is exactly that.
pub fn trace_debug_regs(id: TaskId) -> Option<crate::hal::DebugRegs> {
    with_table(|t| {
        let task = t.tasks.get(id.0)?.as_ref()?;
        task.trace.stop.map(|_| task.trace.debug)
    })
}

/// The other direction: store what a tracer wrote, and make sure the CPU is
/// reloaded before the task runs with it.
///
/// `false` when the task is not stopped (Linux's `ESRCH`), which is the same
/// rule [`set_trace_regs`] applies - a running task's debug registers are not
/// its tracer's to change.
pub fn set_trace_debug_regs(id: TaskId, regs: &crate::hal::DebugRegs) -> bool {
    let stored = with_table(|t| match t.tasks.get_mut(id.0).and_then(Option::as_mut) {
        Some(task) if !task.exited && task.trace.stop.is_some() => {
            task.trace.debug = *regs;
            true
        }
        _ => false,
    });
    if stored {
        // The CPU may still hold the old word, and the "already loaded for this
        // task" guard would then skip the reload - the one write a tracer makes
        // that the tracee would not see.
        DEBUG_LOADED.store(usize::MAX, core::sync::atomic::Ordering::Relaxed);
    }
    stored
}

/// Which task's debug registers the CPU currently holds, or `usize::MAX` for
/// "nobody's".
///
/// A guard, not bookkeeping: `DR7` is written on every return to ring 3 only
/// when the answer changes, because the overwhelmingly common case is one task
/// looping through its own syscalls, where five `mov dr` writes per call would
/// be paid for nothing.
static DEBUG_LOADED: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(usize::MAX);

/// Load the current task's debug registers into the CPU if it is not the task
/// they already belong to.
///
/// Called on the way back to ring 3 from every door - the trap returns, the
/// syscall return - because that is the last moment the kernel runs and the
/// first moment the CPU's registers matter to the program.
/// Forget which tenant the debug registers were last loaded for.
///
/// A slot is reusable and `TaskId` is the slot, so a new tenant in an old slot
/// would otherwise be skipped by [`sync_debug_regs`]'s cache and would run with
/// the dead tenant's watchpoints armed - the same "an id that can be recycled
/// must not be the whole answer" rule that bit the exit records
/// (`docs/notes/` §6.90). Called where a slot is handed to a new tenant.
pub(crate) fn forget_debug_regs() {
    DEBUG_LOADED.store(usize::MAX, core::sync::atomic::Ordering::Relaxed);
}

pub fn sync_debug_regs() {
    let id = current();
    if DEBUG_LOADED.load(core::sync::atomic::Ordering::Relaxed) == id.0 {
        return;
    }
    // Every return to code a task will run passes through here, including the
    // kernel-ring return of a preempted task - which still has its own watchpoints
    // and must get them back. The one identity that is not a task is the boot's
    // own (`SCHED_ID`, slot 255): a tick delivered before the first task exists
    // must not be a panic, and it has no debug state to load.
    let Some(regs) = with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(|slot| slot.as_ref())
            .map(|task| task.trace.debug)
    }) else {
        return;
    };
    // SAFETY: the machine's own write of its debug registers; nothing else
    // touches them, and this runs with the task's state already installed.
    unsafe { crate::hal::load_debug_regs(&regs) };
    DEBUG_LOADED.store(id.0, core::sync::atomic::Ordering::Relaxed);
}

/// The floating-point registers `id` is stopped with, as the 512-byte image
/// `PTRACE_GETFPREGS` and `PTRACE_SETFPREGS` move.
///
/// A stopped task's saved block is current: every switch out of a task writes
/// its live registers there, and a task that is stopped has been switched out at
/// least once since it last ran.
pub fn trace_fpu(id: TaskId) -> Option<[u8; hal::FPU_BYTES]> {
    with_table(|t| {
        // Only the lazy scheme has a saved block that can be stale; on a machine
        // that swaps the FPU eagerly the switch has already written it, so there
        // is nothing to make current and no `sync_fpu` to call.
        #[cfg(mpos_fpu_trap)]
        t.sync_fpu(id);
        t.tasks
            .get(id.0)?
            .as_ref()
            .map(|task| task.context.fpu().to_bytes())
    })
}

/// Replace the floating-point registers `id` will resume with. The same rule as
/// [`set_trace_regs`]: only a stopped task's state is the kernel's to rewrite.
pub fn set_trace_fpu(id: TaskId, bytes: &[u8; hal::FPU_BYTES]) -> bool {
    with_table(|t| match t.tasks.get_mut(id.0).and_then(Option::as_mut) {
        Some(task) if !task.exited && task.trace.stop.is_some() => {
            *task.context.fpu_mut() = hal::Fpu::from_bytes(bytes);
            true
        }
        _ => false,
    })
}

/// What a `PTRACE_GET_SYSCALL_INFO` reports about the syscall `id` is stopped
/// at, as `(entry, nr, args, ip, sp)`.
pub fn trace_syscall(id: TaskId) -> Option<(bool, u64, [u64; 6], u64, u64)> {
    with_table(|t| {
        let task = t.tasks.get(id.0)?.as_ref()?;
        let stop = task.trace.stop?;
        // **Only a syscall boundary describes a syscall.** Any other stop - a
        // signal arriving, the `SIGSTOP` an attach injects, an exec event -
        // answers `PTRACE_SYSCALL_INFO_NONE`, which is Linux's answer and the one
        // a tracer's startup probe demands: `strace` sends the tracee a signal,
        // asks for this structure at that stop, and *rejects* an answer whose
        // operation is not `NONE` - after which it stops asking and assumes the
        // stops alternate, which is one dropped stop away from reporting every
        // return value as the next call's number.
        //
        // This kernel used to describe those stops too, from the last call the
        // task had entered (`unwrap_or(true)` - an *entry* answer with a stale
        // number). Measured with `t-ptrace-stops`: the boundary sequence itself is
        // correct and well paired (entry/exit for `getpid`, `getppid`, ...), so
        // the desynchronisation had to be a stop that is not a boundary answering
        // as if it were one. That is what this function now refuses to do.
        let syscall = stop.syscall?;
        Some((
            syscall.entry,
            syscall.nr,
            syscall.args,
            syscall.ip,
            syscall.sp,
        ))
    })
}

/// The stop `id` is sitting in, without collecting it: what a `wait` looks at
/// while it decides whether there is anything to report.
pub fn stop_of(id: TaskId) -> Option<Stop> {
    with_table(|t| t.tasks.get(id.0)?.as_ref()?.trace.stop)
}

/// Collect `id`'s stop: mark it reported and hand it back. This is the moment
/// the news stops being news, and it is deliberately separate from looking.
pub fn take_stop_report(id: TaskId) -> Option<Stop> {
    with_table(|t| {
        let task = t.tasks.get_mut(id.0).and_then(Option::as_mut)?;
        let stop = task.trace.stop.as_mut()?;
        if stop.reported {
            return None;
        }
        stop.reported = true;
        Some(*stop)
    })
}

/// Take `id`'s `WIFCONTINUED` flag, if a `SIGCONT` set one and no `wait` has
/// reported it.
pub fn take_continued_report(id: TaskId) -> bool {
    with_table(|t| {
        let Some(task) = t.tasks.get_mut(id.0).and_then(Option::as_mut) else {
            return false;
        };
        let flag = task.trace.continued;
        task.trace.continued = false;
        flag
    })
}

/// Whether a `SIGCONT` has ended a stop of `id` and nobody has been told.
pub fn continued_report_pending(id: TaskId) -> bool {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .is_some_and(|task| task.trace.continued)
    })
}

/// The oldest unreported stop among `parent`'s children **that `sel` names**,
/// if one is reportable.
///
/// `requested` is `WUNTRACED`, and it is not the whole condition: a traced
/// child's stop is reported to its *tracer* whether or not the tracer asked for
/// stops, because the tracer is the only thing that can end it and a tracer
/// that could not hear about one would deadlock on its first `wait`. That is
/// what `stop.traced` says, and it is why `strace`'s very first `waitpid` - with
/// no option bits at all - still returns.
pub(crate) fn unreported_stop(
    t: &Table,
    parent: TaskId,
    sel: WaitFor,
    kind: ChildKind,
    requested: bool,
) -> Option<WaitEvent> {
    for (slot, task) in t.tasks.iter().enumerate() {
        let Some(task) = task.as_ref() else { continue };
        let id = TaskId(slot);
        if !waitable(t, id, parent, kind) || id == parent || !sel.names_task(id, task) {
            continue;
        }
        let Some(stop) = task.trace.stop else {
            continue;
        };
        if stop.reported {
            continue;
        }
        // Who may hear this stop. A ptrace stop belongs to the *tracer* - the
        // real parent waiting without `WUNTRACED` must never see one, and not
        // with `WUNTRACED` either: Linux keeps ptrace-stops out of the real
        // parent's `wait` entirely, because the parent learning "child
        // stopped" while the tracer owns the corpse leaves the parent acting
        // on a state it can do nothing about. `strace -f timeout ...` hung a
        // whole class of runners exactly here, when a born-stopped fork child
        // was reported to a parent that was only collecting exits. A plain
        // group stop (a `SIGSTOP` of job control) is the opposite: it is the
        // parent's news, and only with `WUNTRACED`.
        if stop.traced {
            if task.trace.tracer != Some(parent) {
                continue;
            }
        } else if !requested {
            continue;
        }
        // The scan is ascending, so the first match is the lowest id: two
        // children stopping in the same tick are reported in a fixed order
        // rather than whichever order the table happened to hand out.
        let (utime, stime) = task.mm.cpu_both();
        return Some(WaitEvent::Stopped {
            id,
            signal: stop.signal,
            event: stop.event,
            traced: stop.traced,
            utime,
            stime,
        });
    }
    None
}

/// Whether `id` is one `me` may `wait` for.
///
/// Two things make a task waitable, and Linux treats them the same way: being
/// `me`'s child, and being traced by `me`. The second is not a convenience -
/// `PTRACE_ATTACH` makes a tracer responsible for a task it did not spawn, and
/// the only way that task's stops and death can be collected is by waiting for
/// them. Having one rule means the six places that scan for "my children" do
/// not each grow a second predicate, and cannot disagree with each other.
///
/// The third thing is the **kind** (`ChildKind`): `wait`'s `__WCLONE`/`__WALL`
/// bits narrow a caller to one kind of child, and a child of the other kind does
/// not count as "no event yet" but as "no child at all" (`ECHILD`, measured in
/// `docs/notes/probes/probe_wclone.c` G1/G2). It rides here rather than in each scan
/// for the same reason the tracer rule does.
///
/// "Being `me`'s child" is a question about `me`'s **group**, not its slot, and
/// the fourth thing is that only a group leader is a child at all. Both halves
/// are Linux's and both are measured: `do_wait` walks every thread of the
/// caller's group (`while (tsk != current->group_leader)`), so a child forked
/// on a worker thread is the leader's to collect - `docs/notes/probes/probe_children_owner.c`
/// read the leader's `waitpid(child, WNOHANG)` as `0` and then collected the
/// child outright - while a `CLONE_THREAD` task is on no `children` list and its
/// death notifies nobody (`probe_children_owner.c`: a thread's death queues no
/// `SIGCHLD`). A tracer is the exception to the leader half, for the reason
/// [`kind_visible`] gives.
pub(crate) fn waitable(t: &Table, id: TaskId, me: TaskId, kind: ChildKind) -> bool {
    let task = t.task(id);
    let in_my_group = group_of(t, me).is_some_and(|group| forked_in_group(t, task, group));
    let leader = task.tgid == id;
    ((in_my_group && leader) || task.trace.tracer == Some(me)) && kind_visible(task, me, kind)
}

/// The group `id` is in, or `None` when the slot holds nothing.
fn group_of(t: &Table, id: TaskId) -> Option<TaskId> {
    t.tasks.get(id.0)?.as_ref().map(|task| task.tgid)
}

/// Whether `tgid`'s group still has a task that has not exited.
///
/// This is the difference between a **process's** death and a thread's, and it
/// is what makes a leader's own exit not the process's: Linux's `group_dead` is
/// the group's last thread leaving, and everything a parent can see waits for
/// that moment. Measured on a current host
/// (`docs/notes/probes/probe_exit_group_thread.c`):
///
/// * a leader that leaves on `pthread_exit` while a worker runs is a zombie in
///   `/proc` (`Z`) but **not reapable** - `waitpid(leader, WNOHANG)` answers
///   `0`, not `ECHILD` - and the parent collects it only when the group dies,
///   with the *last thread's* code (scenarios C and C2);
/// * a worker that exits while the group lives leaves nothing behind at all.
///
/// So "exited, but its group is still alive" is a state a wait must treat as a
/// child that has not reported yet, not as a task that is gone.
pub(crate) fn group_has_live_task(t: &Table, tgid: TaskId) -> bool {
    t.tasks
        .iter()
        .flatten()
        .any(|task| task.tgid == tgid && !task.exited)
}

/// Whether `task` was forked by a task of `group` - the parent test
/// [`waitable`] asks, and the one `child_alive_for` asks of a live child.
///
/// The link is the *task* that forked it (what `children` lists by), so a child
/// of a worker thread is still reachable from the group: its parent's `tgid` is
/// the group the caller belongs to. A thread's own parent is the group's parent
/// rather than the thread that created it (`CLONE_THREAD` implies
/// `CLONE_PARENT`), which is why this lookup is by group and not by slot.
pub(crate) fn forked_in_group(t: &Table, task: &Task, group: TaskId) -> bool {
    task.parent
        .and_then(|parent| group_of(t, parent))
        .is_some_and(|parent_group| parent_group == group)
}

/// The kind half of [`waitable`], on its own: may a wait with these options be
/// answered about `task` whatever the parentage says?
///
/// A task some tracer holds is visible whatever signal it was born to report:
/// Linux draws the `__WCLONE` line for children, not for tracees, and a tracer
/// that could not hear the task it attached to would deadlock on its first
/// `wait` - `PTRACE_ATTACH` can be aimed at a task this caller never cloned, and
/// the byte that task was born with is not the caller's business.
pub(crate) fn kind_visible(task: &Task, me: TaskId, kind: ChildKind) -> bool {
    task.trace.tracer == Some(me) || kind.sees(task.exit_signal)
}

/// Whether a wait with these options may be answered about `id` at all - what
/// `wait4`'s named form asks before it looks at a record, since a record is read
/// before any scan runs and a "clone" child's death must be `ECHILD` to a caller
/// that did not name `__WCLONE` (measured: `docs/notes/probes/probe_wclone.c` B2/B3).
pub fn child_visible_to(id: TaskId, kind: ChildKind) -> bool {
    with_table(|t| {
        if let Some(task) = t.tasks[id.0].as_ref() {
            return kind_visible(task, t.cur(), kind);
        }
        // The slot is free: a child that has ended keeps only its death
        // record, and the record carries the byte it was born to report - the
        // whole of the kind question - plus the tracer that may hear it. The
        // table has nobody left to ask, so the record is the answer
        // (`docs/notes/` §8.0.58).
        read_retired(|retired| {
            retired
                .iter()
                .rev()
                .find(|record| record.id == id)
                .is_some_and(|record| {
                    record.tracer == Some(t.cur()) || kind.sees(record.exit_signal)
                })
        })
    })
}

/// Whether `id` is a child of `parent` - the check that keeps a `wait` from
/// blocking on someone else's child.
pub fn is_child(id: TaskId, parent: TaskId, kind: ChildKind) -> bool {
    // The same question `block_until_child_event` asks before it parks, and
    // deliberately the *whole* of it: this door used to add "and it has not
    // exited, unless it is a leader whose group still runs", which made an
    // exited process - a zombie, the one thing a `wait` exists to collect -
    // answer "not a child". With one core the record check that precedes this
    // call always saw the death first, so the two doors never disagreed
    // visibly; with two the child can die *between* them and the caller was
    // told `ECHILD` for a child it had just forked (`t-forkcost`, measured:
    // `exited true, recorded true` yet `is_child` false). `waitable` already
    // excludes a non-leader thread, which is the case the removed clause was
    // written for - a thread's death notifies nobody - so nothing is lost by
    // asking it alone.
    with_table(|t| {
        t.tasks[id.0]
            .as_ref()
            .is_some_and(|_| waitable(t, id, parent, kind))
    })
}

/// The lowest unblocked, non-ignored pending signal of `task` - the set
/// [`take_deliverable_signal`] draws from, without taking anything.
///
/// This is what lets the delivery path decide whether there is a signal to
/// report to a tracer before it commits to consuming one.
fn deliverable(task: &Task) -> Option<u8> {
    let mut ready = task.signals & !task.blocked;
    while let Some(sig) = signal::take(&mut ready) {
        if task.dispositions.get(sig).is_ignore() {
            continue;
        }
        return Some(sig);
    }
    None
}

/// Park the running task in `stop` and return only when something resumes it.
///
/// The register file goes in and comes back out: it is stored where
/// `PTRACE_GETREGS` can read it and `PTRACE_SETREGS` can change it, and the
/// caller gets whatever the tracer left there. That is the whole mechanism
/// behind "stop the program, change its registers, let it go".
///
/// Both the tracer and the parent are woken rather than one being chosen
/// between. For a tracer's stop only the tracer can do anything about it, and
/// for a group stop only the parent - but the two are one test apart, and a
/// wake delivered to a task that is not waiting is a no-op.
pub(crate) fn park(regs: &mut AbiRegs, stop: Stop) {
    let id = current();
    let snapshot = *regs;
    schedule(|t| {
        let (tracer, parent) = {
            let task = t.task_mut(id);
            task.trace.stop = Some(stop);
            task.trace.regs = Some(snapshot);
            // A thread's stop is its group's, and Linux reports a stop to the
            // real parent from the leader alone (`do_notify_parent`'s
            // `thread_group_leader` clause). A thread's `parent` link is the
            // group's parent now, so an ungated wake would hand it a stop it
            // cannot collect.
            let leader = task.tgid == id;
            (task.trace.tracer, if leader { task.parent } else { None })
        };
        if let Some(tracer) = tracer {
            t.sched.wake(tracer);
        }
        if let Some(parent) = parent {
            t.sched.wake(parent);
        }
        let priority = t.task(id).priority;
        // A park blocks on a record, not a condition: whatever else was true of
        // this task, it is not runnable while the stop stands (`leave_ready`'s
        // doc has the measured shape).
        t.sched.leave_ready(id);
        // `u64::MAX` is "until someone wakes me". A stop has no clock on it:
        // a tracee that gave up waiting would break the protocol, and a group
        // stop is ended by `SIGCONT` and nothing else.
        t.sched.sleep(id, priority, u64::MAX);
    });
    // A wake is not the same thing as "the stop is over", and this loop is the
    // difference: two things wake a stopped task without ending its stop, a
    // timer it armed before it stopped (`nanosleep`'s own expiry, which the tick
    // hands back as a plain wake) and any signal that is not one of the four
    // that end a stop. Linux leaves both pending and the task stopped; treating
    // the first wake of either kind as `SIGCONT` resumes a process the user
    // suspended (`docs/notes/` §6.88).
    //
    // The check has to share the lock with the sleep: a resumer clears
    // `trace.stop` *before* it wakes, so a check that found "still stopped" just
    // before sleeping cannot miss a resume that landed in between - and a lost
    // wake would be a task nothing ever resumes.
    loop {
        // `SIGKILL` is the one signal that ends a stop instead of waiting for
        // it, and Linux says so plainly: measured on a host, `SIGTERM` to a
        // stopped process leaves it `state=T` with the signal still pending
        // (`waitpid -> 0`), while `SIGKILL` takes it at once (`waitpid` reports
        // `signaled=1 sig=9`) - the probe_stopterm.c probe. Everything else
        // a stopped task is sent stays pending until the `SIGCONT` that ends
        // the stop; that is the rule the park loop below holds to by ignoring
        // every other wake. A hold that ignored this one too would be a task
        // nothing can ever end: the death would be queued, the park would put
        // it back to sleep, and a parent's blocking `wait` would never hear of
        // it - measured as `t-waitid` hanging after "a stopped child's si_uid
        // is its real id too", which kills a stopped child and then waits for
        // it to exit (`docs/notes/` §6.88).
        if with_table(|t| t.task(id).signals & signal::bit(signal::SIGKILL) != 0) {
            crate::sched::die_of_fatal_signal(signal::SIGKILL);
        }
        if with_table(|t| t.task(id).trace.stop.is_none()) {
            break;
        }
        #[cfg(all(target_os = "none", feature = "selftest"))]
        if PARK_PIN_GATE.load(core::sync::atomic::Ordering::Acquire) == 1 {
            // The pin below opens the exact window: this task has checked its
            // stop record and has not yet taken the table for the sleep.
            PARK_PIN_GATE.store(2, core::sync::atomic::Ordering::Release);
            let deadline = crate::hal::since_boot_nanos() + 2_000_000_000;
            while PARK_PIN_GATE.load(core::sync::atomic::Ordering::Acquire) == 2
                && crate::hal::since_boot_nanos() < deadline
            {
                core::hint::spin_loop();
            }
        }
        schedule(|t| {
            if t.task(id).trace.stop.is_none() {
                // A `SIGCONT` landed between the check above and this lock: it
                // cleared the stop and its wake found no sleeper, so returning
                // here would leave the task in no queue at all - the `?` slot
                // `docs/notes/` §17 records. Put it back on the ready queue; the
                // loop's next pass sees the cleared stop and leaves.
                t.requeue_current();
                return;
            }
            // The same question inside the lock, so a `SIGKILL` that lands
            // between the check above and the sleep below cannot be lost to
            // it: the loop answers it on the next pass instead of sleeping
            // through it. That next pass only exists because the task is
            // requeued here.
            if t.task(id).signals & signal::bit(signal::SIGKILL) != 0 {
                t.requeue_current();
                return;
            }
            let priority = t.task(id).priority;
            // Every sleep a park makes has to take the task out of the ready
            // queue as well, or the loop spins on its own ready entry and a
            // `SIGCONT` that clears the stop then finds no sleeper to wake -
            // the task and its waiting parent park for ever (measured as
            // `t-waitid` hanging at `a stopped child is reported by WSTOPPED`,
            // 2026-11-04).
            t.sched.leave_ready(id);
            t.sched.sleep(id, priority, u64::MAX);
        });
    }
    *regs = with_table(|t| t.task(id).trace.regs).unwrap_or(snapshot);
}

/// The selftest gate [`pin_park_requeues_when_stop_cleared`] opens in [`park`]:
/// 0 idle, 1 armed, 2 the task stands between its stop check and its sleep.
#[cfg(all(target_os = "none", feature = "selftest"))]
static PARK_PIN_GATE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[cfg(all(target_os = "none", feature = "selftest"))]
static PARK_PIN_DONE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// A stop cleared between `park`'s check and its sleep must not lose the task.
///
/// This is the `?` slot `docs/notes/` §17 records: `SIGCONT` clears
/// `trace.stop` and wakes under the table lock, while the stopping task has
/// already checked its stop record and has not yet taken the lock for the
/// sleep. The wake finds no sleeper; a `park` that returned there left the task
/// in no queue at all, so its parent's `wait4` never heard of it.
///
/// The pin makes the window deterministic instead of racing it. A kernel task
/// is spawned on the second core and calls [`park`] with a group stop; the
/// case wakes it (the "spurious wake" a signal makes) and waits for the gate
/// the park loop opens after its stop check. It then clears the stop - the
/// `SIGCONT` half - and releases the gate. The task must come back, see the
/// stop gone and finish; a `park` that returned from the prepare closure
/// without requeueing leaves `PARK_PIN_DONE` false.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) fn pin_park_requeues_when_stop_cleared() -> Result<(), alloc::string::String> {
    use core::sync::atomic::Ordering;

    if crate::percpu::attached() < 2 {
        // One core cannot interleave the clear with the check; the shape this
        // pins is cross-core by construction.
        return Ok(());
    }
    PARK_PIN_GATE.store(1, Ordering::Release);
    PARK_PIN_DONE.store(false, Ordering::Release);
    let id = crate::sched::spawn_on_core(1, || {
        let mut regs: AbiRegs = [0u64; ABI_REG_COUNT];
        park(
            &mut regs,
            Stop {
                signal: signal::SIGSTOP,
                event: PTRACE_EVENT_NONE,
                traced: false,
                reported: false,
                message: 0,
                delivering: None,
                syscall: None,
                group: true,
                listening: false,
            },
        );
        PARK_PIN_DONE.store(true, Ordering::Release);
    });

    // Wait for the task to record its stop and sleep in the first park turn.
    let deadline = hal::since_boot_nanos() + 2_000_000_000;
    while !with_table(|t| t.task(id).trace.stop.is_some()) && hal::since_boot_nanos() < deadline {
        crate::sched::sleep_ticks(1);
    }
    if !with_table(|t| t.task(id).trace.stop.is_some()) {
        PARK_PIN_GATE.store(0, Ordering::Release);
        return Err("the parking task never recorded its stop".into());
    }
    // Wake it without clearing the stop: the loop checks the record and opens
    // the gate. The real `SIGCONT` clears the record in the same lock as the
    // wake; clearing after the check is the window.
    let _ = with_table(|t| t.sched.wake(id));
    let deadline = hal::since_boot_nanos() + 2_000_000_000;
    while PARK_PIN_GATE.load(Ordering::Acquire) != 2 && hal::since_boot_nanos() < deadline {
        crate::sched::sleep_ticks(1);
    }
    if PARK_PIN_GATE.load(Ordering::Acquire) != 2 {
        PARK_PIN_GATE.store(0, Ordering::Release);
        return Err("the parking task never reached the check before its sleep".into());
    }
    with_table(|t| {
        if let Some(task) = t.tasks.get_mut(id.0).and_then(Option::as_mut) {
            task.trace.stop = None;
        }
    });
    PARK_PIN_GATE.store(0, Ordering::Release);
    let deadline = hal::since_boot_nanos() + 2_000_000_000;
    while !PARK_PIN_DONE.load(Ordering::Acquire) && hal::since_boot_nanos() < deadline {
        crate::sched::sleep_ticks(1);
    }
    if !PARK_PIN_DONE.load(Ordering::Acquire) {
        return Err(
            "a stop cleared between the check and the sleep left the task in no queue".into(),
        );
    }
    Ok(())
}

/// The stop a successful `execve` leaves a traced task in.
///
/// There are two shapes, and which one applies is the tracer's own choice via
/// `PTRACE_O_TRACEEXEC`:
///
/// * With the option set, the call is interrupted mid-flight by an event stop
///   carrying `PTRACE_EVENT_EXEC`, and *the call's exit stop still follows it*.
///   That ordering is Linux's, and it is worth spelling out because it is
///   counter-intuitive - the ptrace(2) man page walks through it:
///   `we get PTRACE_EVENT_EXEC ... we issue PTRACE_SYSCALL ... we get
///   syscall-exit-stop ... PID0 <... execve resumed> ) = 0`. A tracer that
///   treats the event as the call's completion finds its enter/exit bookkeeping
///   one stop ahead from then on, and every later return value read off the
///   following call - the shape `strace`'s output had before this was right.
/// * Without it, the order is the same pair and then a plain `SIGTRAP`:
///   **entry, exit, trap**, measured (`probe_legacy.c`). The trap is the classic
///   exec notice every legacy tracer is written against, but Linux takes it
///   *after* the call's exit stop, so the exec path records the debt
///   ([`Tracing::exec_trap_after_exit`]) and [`legacy_exec_trap`] delivers it
///   once the exit handling is done.
///
/// At the trap itself `PTRACE_GET_SYSCALL_INFO` answers
/// `PTRACE_SYSCALL_INFO_NONE`, not the in-flight entry: measured on Linux
/// (the probe.c probe, `probe_legacy.c`) the event stop's op
/// is `NONE` in both shapes, and the event's `PTRACE_GETEVENTMSG` is the former
/// tid.
pub fn exec_trap(regs: &mut AbiRegs) {
    let id = current();
    let options = with_table(|t| t.task(id).trace.options);
    // The event's message is the **former tid**, and the stop answers no
    // syscall: Linux reports `PTRACE_SYSCALL_INFO_NONE` at an exec event (the
    // call is in flight but the stop is not a syscall boundary), measured
    // beside the entry/exit pair (the probe.c probe). A
    // tracer that finds an entry record here decodes the *old* image's argv
    // out of the *new* address space and prints raw pointers.
    let former = crate::sched::pid_number_of(id).unwrap_or(0) as u64;
    if options & PTRACE_O_TRACEEXEC != 0 {
        park(
            regs,
            Stop {
                signal: signal::SIGTRAP,
                event: PTRACE_EVENT_EXEC,
                traced: true,
                reported: false,
                message: former,
                delivering: None,
                syscall: None,
                group: false,
                listening: false,
            },
        );
        return;
    }
    // The option is clear: the exit stop still belongs to this call (its entry
    // stop was the pair's other half), and the plain trap comes **after** it.
    // Recording the debt here rather than parking keeps Linux's measured order
    // (entry, exit, trap) instead of replacing the exit with the trap.
    with_table(|t| t.task_mut(id).trace.exec_trap_after_exit = true);
}

/// The plain `SIGTRAP` a legacy tracer gets **after** its `execve`'s exit stop.
///
/// Taken by the syscall-exit path once the call's own stop (if it had one) is
/// done with, because that is the order Linux delivers (`probe_legacy.c`:
/// entry, exit, trap). A `PTRACE_CONT` resume of the entry stop suppresses the
/// exit stop but not this trap, which is why the debt is not a syscall stop of
/// its own.
pub fn legacy_exec_trap(regs: &mut AbiRegs) {
    let id = current();
    let owed = with_table(|t| core::mem::take(&mut t.task_mut(id).trace.exec_trap_after_exit));
    if !owed || !with_table(|t| t.task(id).trace.tracer.is_some()) {
        return;
    }
    park(
        regs,
        Stop {
            signal: signal::SIGTRAP,
            event: PTRACE_EVENT_NONE,
            traced: true,
            reported: false,
            message: 0,
            delivering: None,
            syscall: None,
            group: false,
            listening: false,
        },
    );
}

/// Whether this task owes a legacy exec trap at its current syscall-exit
/// handling - the cheap check the syscall layer makes before it pays for a
/// second frame capture.
pub fn legacy_exec_trap_owed() -> bool {
    let id = current();
    with_table(|t| t.task(id).trace.exec_trap_after_exit)
}

/// Which `PTRACE_EVENT_*` a child's creation is, read off the `clone` flags
/// that asked for it.
///
/// The three-way split is Linux's, and it is not a detail a tracer can recover
/// on its own: `fork`, `vfork` and a thread-creating `clone` all arrive at the
/// kernel as one syscall with different flags, and a tracer that asked about
/// threads but not about processes needs to be told which one it just got.
pub(crate) fn fork_event(flags: usize) -> u32 {
    if flags & crate::abi::CLONE_THREAD != 0 {
        PTRACE_EVENT_CLONE
    } else if flags & crate::abi::CLONE_VFORK != 0 {
        PTRACE_EVENT_VFORK
    } else {
        PTRACE_EVENT_FORK
    }
}

/// Hand a brand-new child to its creator's tracer, if the tracer asked about
/// this kind of child. True when it did.
///
/// Two things have to happen together, and Linux does both inside its own fork
/// path. The child is **attached to the same tracer and born stopped**, so that
/// nothing it does can happen before the tracer has looked at it; and the
/// creator is left **owing its tracer an event stop**, which the syscall layer
/// raises a few lines later, where the frame is.
///
/// Born stopped is what makes `strace -f` work at all. A thread that runs even
/// once before its tracer's first look has already made a syscall the trace
/// will not contain, and a tracer left to guess where the thread was is worse
/// off than one that is simply told.
pub(crate) fn attach_new_child(t: &mut Table, parent: TaskId, child: TaskId, event: u32) -> bool {
    let bit = match event {
        PTRACE_EVENT_FORK => PTRACE_O_TRACEFORK,
        PTRACE_EVENT_VFORK => PTRACE_O_TRACEVFORK,
        PTRACE_EVENT_CLONE => PTRACE_O_TRACECLONE,
        _ => return false,
    };
    let (tracer, seized, options) = {
        let parent = t.task(parent);
        (
            parent.trace.tracer,
            parent.trace.seized,
            parent.trace.options,
        )
    };
    // No tracer, or one that did not ask about this kind of child: the child is
    // nobody's business but its parent's, and it starts running.
    if tracer.is_none() || options & bit == 0 {
        return false;
    }

    let child_task = t.task_mut(child);
    child_task.trace.tracer = tracer;
    // The options come with the child. Linux copies them, and it matters: a
    // tracer sets its options once, on the process it started, and every thread
    // that process creates afterwards is traced with those same options without
    // the tracer saying so again.
    child_task.trace.options = options;
    // Which door attached the *parent* decides what the new child's first stop
    // looks like, and both shapes were measured (Linux 7.3.4): a child of a
    // seized tracee is born stopped with `status >> 8 == 0x8005` - `SIGTRAP`
    // carrying `PTRACE_EVENT_STOP` (the t.c probe) - while a child
    // of an `ATTACH`ed one reports plain `SIGSTOP`, `0x13` (`seize2/v.c`).
    // Copying the flag is not enough on its own; the stop's signal and event
    // follow from it.
    child_task.trace.seized = seized;
    child_task.trace.stop = Some(Stop {
        signal: if seized {
            signal::SIGTRAP
        } else {
            signal::SIGSTOP
        },
        event: if seized {
            PTRACE_EVENT_STOP
        } else {
            PTRACE_EVENT_NONE
        },
        traced: true,
        reported: false,
        message: 0,
        // Nothing is pending delivery: the child was not sent a signal, it was
        // born here. A tracer that resumes it *with* `SIGSTOP` gets one
        // delivered, which is what Linux does with that too.
        delivering: None,
        syscall: None,
        // A stop signal's stop, so a `SIGCONT` can end it.
        group: true,
        listening: false,
    });
    // It has no saved register file, because it has never been out of the
    // kernel: the registers it will resume with are the ones it was built with,
    // and `trace_regs` reads those out of `user_resume`.
    child_task.trace.regs = None;

    t.task_mut(parent).trace.pending_event = Some((event, child.0 as u64));
    true
}

/// The event stop a task owes its tracer for a child it has just made, taken
/// once. See `Tracing::pending_event`.
pub fn take_pending_event(id: TaskId) -> Option<(u32, u64)> {
    with_table(|t| {
        let task = t.tasks.get_mut(id.0).and_then(Option::as_mut)?;
        task.trace.pending_event.take()
    })
}

/// Hold the running task where it is so its tracer can be told that it made a
/// child, and which child.
///
/// Called from inside the `fork`/`clone`/`vfork` call rather than after it, for
/// the same reason [`exec_trap`] is called inside `execve`: the stop describes
/// a moment in the middle of a syscall, and the call's own exit stop still
/// follows it. `message` is the child's pid, which is what
/// `PTRACE_GETEVENTMSG` answers at this stop.
pub fn fork_trap(regs: &mut AbiRegs, event: u32, message: u64) {
    // The syscall record is deliberately left alone: it still describes the
    // call in flight, and a tracer that asks what this stop is a boundary of
    // should hear "the clone that has not returned yet".
    let entry = with_table(|t| t.task(current()).trace.syscall);
    park(
        regs,
        Stop {
            signal: signal::SIGTRAP,
            event,
            traced: true,
            reported: false,
            message,
            delivering: None,
            syscall: entry,
            group: false,
            listening: false,
        },
    );
}

/// Whether the running task's tracer asked for the seccomp event.
///
/// A `SECCOMP_RET_TRACE` decision needs somewhere for the call to go: with no
/// tracer, or a tracer that did not name `PTRACE_O_TRACESECCOMP`, there is
/// nobody to hand it to, and Linux answers `ENOSYS` (measured on 7.2). This is
/// the question the syscall gate asks before deciding between the stop and the
/// refusal.
pub fn seccomp_trace_armed() -> bool {
    let id = current();
    with_table(|t| {
        let trace = &t.task(id).trace;
        trace.tracer.is_some() && trace.options & PTRACE_O_TRACESECCOMP != 0
    })
}

/// Hold the running task so its tracer can be told that a `SECCOMP_RET_TRACE`
/// filter selected this call, before the call is made.
///
/// `message` is the filter answer's data half, which is what
/// `PTRACE_GETEVENTMSG` answers at this stop (measured: a `RET_TRACE|0x1234` on
/// `gettid` reported `0x1234`). The syscall record is left alone for the same
/// reason [`fork_trap`] leaves it: the call has not run yet, and the tracer's
/// `PTRACE_GET_SYSCALL_INFO` should describe it.
pub fn seccomp_trap(regs: &mut AbiRegs, message: u64) {
    let entry = with_table(|t| t.task(current()).trace.syscall);
    park(
        regs,
        Stop {
            signal: signal::SIGTRAP,
            event: PTRACE_EVENT_SECCOMP,
            traced: true,
            reported: false,
            message,
            delivering: None,
            syscall: entry,
            group: false,
            listening: false,
        },
    );
}

/// Stop the running task at a syscall boundary, if its tracer asked for one.
///
/// Called twice per syscall - once before the handler runs and once after -
/// because that is the pair of moments a tracer wants to see. The `armed` flag
/// is cleared here rather than at the resume: it is the stop that consumes the
/// tracer's request, and the tracer re-arms it, which is what makes an entry
/// stop and an exit stop two events rather than one repeated.
pub fn stop_at_syscall(
    entry: bool,
    regs: &mut AbiRegs,
    nr: u64,
    args: &[u64; 6],
    ip: u64,
    sp: u64,
) {
    let id = current();
    // **The tracee's half of `PTRACE_INTERRUPT`.** A `SEIZE`d task is traced but
    // not necessarily `armed` for syscall stops, so this check is *before* the
    // `armed` test: an interrupt is a request to stop now, and it does not need
    // the tracer to have asked for syscall boundaries. Taken once
    // (`take_interrupt_request`), and the stop reports `SIGTRAP` - the signal
    // Linux gives an interrupt (the s.c probe: `WSTOPSIG` 5), which
    // is how a tracer tells it from the `SIGSTOP` of an `ATTACH`.
    if take_interrupt_request(id) {
        park(
            regs,
            Stop {
                signal: signal::SIGTRAP,
                // Not `NONE`: Linux reports this pair as an *event* stop, and
                // the event is what tells a tracer "you asked for this pause"
                // rather than "the tracee happened to raise SIGTRAP". Measured
                // (the p.c probe): `status >> 8 == 0x8005` on
                // Linux, i.e. `SIGTRAP | (PTRACE_EVENT_STOP << 8)`.
                event: PTRACE_EVENT_STOP,
                traced: true,
                reported: false,
                message: 0,
                delivering: None,
                syscall: None,
                group: false,
                listening: false,
            },
        );
        return;
    }
    let (armed, options) = with_table(|t| {
        let trace = &t.task(id).trace;
        (trace.armed && trace.tracer.is_some(), trace.options)
    });
    if !armed {
        return;
    }
    // An exit stop is the other half of an entry stop the tracer has already
    // been handed. A syscall that entered while this task was not armed (a
    // tracer that `PTRACE_SYSCALL`s a tracee already inside one, which is how
    // `strace` starts from `PTRACE_SEIZE`) has no entry to pair with, and Linux
    // reports nothing for it: its exit report is generated once, at the
    // syscall-exit work, and that ran with no trace armed. Reporting the exit
    // anyway is a desynchronisation - `strace` decodes the next entry as this
    // exit and every call after it one stop behind (`docs/notes/` §6.121).
    if !entry
        && !with_table(|t| {
            let task = &t.task(id);
            task.trace.entry_reported
        })
    {
        with_table(|t| t.task_mut(id).trace.syscall = None);
        return;
    }
    let stop_syscall = with_table(|t| {
        let task = t.task_mut(id);
        // The entry's arguments are remembered across the pair of stops, so the
        // exit half can describe the call as well as the entry half can.
        if entry {
            task.trace.entry_reported = true;
            task.trace.syscall = Some(SyscallStop {
                nr,
                args: *args,
                ip,
                sp,
                entry: true,
            });
            task.trace.syscall
        } else {
            task.trace.entry_reported = false;
            let previous = task.trace.syscall.filter(|syscall| syscall.entry);
            task.trace.syscall = Some(SyscallStop {
                nr: previous.map_or(nr, |syscall| syscall.nr),
                args: previous.map_or(*args, |syscall| syscall.args),
                ip,
                sp,
                entry: false,
            });
            task.trace.syscall
        }
    });
    // `TRACESYSGOOD` is the difference between a stop a tracer can recognise
    // and one it has to guess at, so it is applied where the signal is chosen
    // rather than stored anywhere.
    let signal = signal::SIGTRAP
        | if options & PTRACE_O_TRACESYSGOOD != 0 {
            SYSCALL_TRAP
        } else {
            0
        };
    park(
        regs,
        Stop {
            signal,
            event: PTRACE_EVENT_NONE,
            traced: true,
            reported: false,
            message: 0,
            delivering: None,
            syscall: stop_syscall,
            group: false,
            listening: false,
        },
    );
}

/// Report the running task's pending signal to its tracer before it is
/// delivered, and hold the task there until the tracer answers.
///
/// The signal stays pending across the stop. The tracer's resume replaces it -
/// with the signal it names, or with nothing at all - and what is left behind is
/// what the delivery path a few lines further on finds. A tracer that names
/// nothing therefore drops the signal, which is the point: that is how a
/// debugger "swallows" a signal, and how `strace` reports one without letting it
/// through twice.
pub fn trace_signal_stop(regs: &mut AbiRegs) {
    let id = current();
    let traced = with_table(|t| t.task(id).trace.tracer.is_some());
    if !traced {
        return;
    }
    let Some(sig) = with_table(|t| deliverable(t.task(id))) else {
        return;
    };
    // **A signal this tracer has already answered must not be offered again.**
    // `resume_traced_with` re-queues the signal a `PTRACE_CONT` names - that is
    // what makes "pass it on" mean anything - and records the release in
    // `trace.passed_on`. Without this guard the very next syscall boundary
    // found the same signal still pending and parked a *second* delivery stop
    // for it, so the group stop the tracer had just asked for was reported as a
    // plain `0x13` instead of the seized `0x8013` (`t-ptrace-seize`'s "and the
    // group stop follows").
    //
    // `fault_stop` has the mirror-image guard for the same reason, and the two
    // must agree: this is one record with one reader per door, and a signal the
    // tracer released is the delivery path's to act on, not a stop's to report
    // twice. The licence is spent here so it cannot answer for the *next*
    // signal either (`fault_stop`'s doc has the measured shape of that bug).
    // One borrow, not a check and then a clear: `passed_on` is written by the
    // *tracer's* core (`resume_traced_with`) and read by the tracee's, so two
    // borrows would be a window the tracer could refill between them.
    let already_released = with_table(|t| {
        let task = t.task_mut(id);
        if task.trace.passed_on == Some(sig) {
            task.trace.passed_on = None;
            true
        } else {
            false
        }
    });
    if already_released {
        return;
    }
    // Not a syscall stop, and it must not be reported as one: a tracer that
    // asked about the syscall will find nothing and say so, rather than
    // reading the previous call's arguments back and calling them this stop's.
    with_table(|t| t.task_mut(id).trace.syscall = None);
    // The stop that *reports* a stop signal is a plain signal-delivery stop, on
    // a seized tracee as much as on an attached one: measured on Linux 7.3.4
    // (the l6.c probe), the first `SIGSTOP` reads `0x13` for both,
    // and only the **group stop that follows** - after the tracer passes the
    // signal on - reads `0x8013` for the seized pair. Marking this one as an
    // event stop would tell a tracer "you asked for this pause" about a pause
    // the program raised itself.
    park(
        regs,
        Stop {
            signal: sig,
            event: PTRACE_EVENT_NONE,
            traced: true,
            reported: false,
            message: 0,
            delivering: Some(sig),
            syscall: None,
            // A stop reported *for a stop signal* is the tracee's own stop, and
            // a `SIGCONT` ends it. Linux gets there in two steps - the tracer
            // passes the signal on and the task then enters a group stop - and
            // this kernel reports the signal-delivery stop and the group stop as
            // one event. The observable consequence is the one that matters:
            // `kill -CONT` must be able to get a task out of a `SIGSTOP`, and
            // anything that stopped it that way has only that way back.
            group: signal::stops_by_default(sig),
            listening: false,
        },
    );
}

/// A fault's signal, offered to the tracer **before** it is acted on - Linux's
/// fatal-signal **signal-delivery-stop**.
///
/// A traced process that faults is not simply killed: the tracer is woken with
/// `WIFSTOPPED` and `WSTOPSIG` = the fault's signal, reads the register file and
/// `PTRACE_GETSIGINFO`, and decides whether to pass the signal on. That stop is
/// the *only* moment the fault is inspectable, and without it a tracer learns
/// nothing: this kernel used to go straight from `send_fault_signal` to
/// `die_of_fatal_signal`, so a traced crash reported `ended sig=11` with no stop
/// and every register read afterwards came from a corpse
/// (`docs/notes/07-chromium-analysis.md` §4u - and it is the reason most of that
/// file's early readings had to be retracted).
///
/// Answers `true` when the signal was handed to a tracer, in which case the
/// machine must **not** act on it: the tracer's next `PTRACE_CONT` either passes
/// the signal back (and `deliver_at_trap` runs the program's own handler, or the
/// default action ends it) or drops it.
///
/// The fault's record is queued as a kernel raise so a `PTRACE_GETSIGINFO` at
/// the stop answers the fault's own `si_code`/`si_addr` rather than `SI_USER`
/// with a pid - the same distinction `send_fault_signal` makes for a handler.
pub fn fault_stop(regs: &mut AbiRegs, sig: u8) -> bool {
    let id = current();
    let traced = with_table(|t| {
        let task = t.task(id);
        task.trace.tracer.is_some() && !task.dispositions.get(sig).is_ignore()
    });
    if !traced {
        return false;
    }
    // A `SIGKILL` cannot be stopped for a tracer: Linux takes it at once, and a
    // stop would let a tracer keep a task alive past a signal nothing may catch.
    if sig == signal::SIGKILL {
        return false;
    }
    // **A decision from an earlier stop must not answer for this one.** The
    // record is written by whatever resume ends *this* park, so one left behind
    // is cleared here: a tracer that passed a signal on at an ordinary delivery
    // stop, and then drops the fault it is shown next, must get its drop. Left
    // standing, that stale value would read as "the tracer let this fault
    // through" and end a task the tracer had just decided to keep.
    //
    // **Unless it is this fault's own signal, which has already been released.**
    // A resume that names a fault's signal hands the task back to the
    // instruction that faulted, so the *same* fault arrives here a second time
    // with the tracer's answer already recorded - and asking the tracer again
    // is how a tracee came to stop for ever at one address. This is not a stale
    // decision but the live one: answer "not mine" without parking, and let the
    // fault path's delivery door run the program's own handler, which is what
    // Linux does at exactly this moment (measured, the fsp2 probe shape
    // B). The record is left standing for that door to spend.
    let already_released = with_table(|t| t.task(id).trace.passed_on == Some(sig));
    if already_released {
        return false;
    }
    with_table(|t| t.task_mut(id).trace.passed_on = None);
    park(
        regs,
        Stop {
            signal: sig,
            event: PTRACE_EVENT_NONE,
            traced: true,
            reported: false,
            message: 0,
            // `delivering` is what makes "did the tracer pass it on" answerable:
            // a resume that names nothing drops it, and one that names `sig`
            // passes it on, which is the same contract an ordinary signal stop
            // has (`trace_signal_stop`).
            delivering: Some(sig),
            syscall: None,
            group: false,
            listening: false,
        },
    );
    // **The tracer decided, and the decision is now ours to carry out.** A resume
    // that named this signal passed it on, so the fault must take its ordinary
    // course: answer `false`, and the fault path's own default-disposition and
    // handler logic run exactly as they would for an untraced fault. That is what
    // makes the stop a *decision* rather than a notification - and what a resume
    // that merely queued the signal could not do, because the tracee was still
    // standing on the faulting instruction and would fault again for ever
    // (`t-ptrace-fault-stop`'s last claim read `signaled false`).
    //
    // The record is **read, not taken**: the ordinary course runs a few
    // instructions later in the fault path, and the delivery door there has to
    // be able to tell this signal apart from any other the task has pending
    // (`released_fault`, consumed by `deliver_at_trap`). A decision left
    // standing past that door answers for the *next* fault the task takes - so
    // every reader clears it, and `fault_stop` clears it again before parking.
    let passed = with_table(|t| t.task(id).trace.passed_on == Some(sig));
    !passed
}

/// The signal of the fault whose stop the tracer has just passed on, if the
/// running task is standing in one.
///
/// One case, and it is the one Linux serves without asking anybody: a traced
/// task faults, the tracer is shown the fault's signal as a signal-delivery
/// stop, and a `PTRACE_CONT` naming that signal releases it - so the *program's
/// own handler* runs, immediately, exactly as it would with no tracer involved
/// (measured on Linux 7.3.4, the fsp2 probe shape B: the handler prints and
/// the child reaches its own `_exit` on the first resume; the earlier note that
/// said Linux never runs a handler under a tracer was a probe that only tested a
/// handler that could not repair the page).
///
/// [`crate::syscall::linux::deliver_at_trap`] refuses traced tasks as a class,
/// because a stop taken off a trap frame is a stop a tracer cannot read the
/// syscall context of. This is not that stop - it is the delivery *after* the
/// stop, which the tracer has already answered - so the door asks this question
/// and nothing wider.
pub fn released_fault() -> Option<u8> {
    with_table(|t| t.task(t.cur()).trace.passed_on)
}

/// Spend [`released_fault`]: the delivery it licensed has happened, and the
/// decision must not license a second one.
pub fn clear_released_fault() {
    with_table(|t| t.task_mut(t.cur()).trace.passed_on = None);
}

/// The machine took a **single-step trap** (`#DB` on x86_64) for the running
/// task: if a tracer armed it with `PTRACE_SINGLESTEP`, this is that call's
/// stop, and the task parks here until the tracer resumes it.
///
/// Answers `false` when nobody is tracing, which is the only case the machine
/// has left to handle - a `#DB` with no tracer is the program's own business
/// and is reported as `SIGTRAP` the ordinary way.
///
/// The stop reports `SIGTRAP` with no event: Linux's single-step stop is a
/// plain signal-delivery stop whose signal is 5, which is the same word a
/// tracer distinguishes from a breakpoint by asking `PTRACE_GETREGS` for `rip`
/// (a breakpoint's `rip` is one past the `int3`).
/// A debug exception from the tracee's own debug registers.
///
/// Linux reports it as a `SIGTRAP` stop whose record names the reason and the
/// instruction: `si_code` is `TRAP_HWBKPT` (4) and `si_addr` is the instruction
/// that touched the watched data, with `rip` on the instruction *after* the
/// store (the dr2.c probe; an execution breakpoint fires before its
/// instruction instead, which is the one half still unmeasured and so not
/// claimed here).
///
/// The record is queued rather than invented at the door, because
/// `PTRACE_GETSIGINFO` answers the record the tracee is handed and a stop with
/// no record would answer zeros (item 336). `delivering` is set for the same
/// reason [`step_trap`] sets it: a stop whose delivery the resume cannot name
/// leaves `SIGTRAP` pending and the tracee dies where the tracer meant to
/// resume it.
pub fn hw_breakpoint_trap(regs: &mut AbiRegs, ip: u64) -> bool {
    let id = current();
    let traced = with_table(|t| t.task(id).trace.tracer.is_some());
    if !traced {
        return false;
    }
    // `fault` is the origin bit that keeps this record in the `_sigfault`
    // layout: `si_addr` sits at wire offset 16, where a sender's
    // `si_pid`/`si_uid` sit, and `code = 4` (`TRAP_HWBKPT`) is also a `CLD_*`
    // number - so without it the renderer takes the `_sigchld` shape and a
    // tracer reads `si_addr = 0` while the kernel queued the instruction.
    let info = signal::SigInfo {
        signo: i32::from(signal::SIGTRAP),
        // TRAP_HWBKPT, measured on Linux 7.3.4.
        code: 4,
        addr: ip,
        fault: true,
        ..signal::SigInfo::default()
    };
    super::child_signal::send_signal_info(id, signal::SIGTRAP, info);
    park(
        regs,
        Stop {
            signal: signal::SIGTRAP,
            event: PTRACE_EVENT_NONE,
            traced: true,
            reported: false,
            message: 0,
            delivering: Some(signal::SIGTRAP),
            syscall: None,
            group: false,
            listening: false,
        },
    );
    true
}

pub fn step_trap(regs: &mut AbiRegs) -> bool {
    let id = current();
    let traced = with_table(|t| t.task(id).trace.tracer.is_some());
    if !traced {
        return false;
    }
    park(
        regs,
        Stop {
            signal: signal::SIGTRAP,
            event: PTRACE_EVENT_NONE,
            traced: true,
            reported: false,
            message: 0,
            // **`delivering` is what makes the trap stop a stop.** Resume
            // clears the *delivered* signal from the pending set, and it only
            // knows which one from this field: a single-step stop whose
            // `delivering` was `None` left the machine's `SIGTRAP` pending, so
            // the very next resume delivered it and the tracee died where the
            // tracer meant to continue it (measured: every `bp1x` probe ended
            // `ended sig=5` on its first `CONT`).
            delivering: Some(signal::SIGTRAP),
            syscall: None,
            group: false,
            listening: false,
        },
    );
    true
}

/// `PTRACE_LISTEN`'s half: mark a stopped tracee as **listening**, so that a
/// stop signal arriving later is reported to the tracer as a fresh stop instead
/// of being swallowed by the group stop the tracee is already in.
///
/// Linux's three refusals are measured (the l1.c/l2.c/l3.c probes):
/// a tracee that is not in a group stop (a running one, or one held at an
/// `INTERRUPT` stop) is `EIO`, and so is one that was `ATTACH`ed rather than
/// seized. The caller answers them, because the questions are about the two
/// distinct records - the stop's `group` bit and the link's `seized` bit - and
/// the syscall layer already has both.
pub fn listen_traced(id: TaskId) -> Result<(), isize> {
    with_table(|t| {
        let Some(task) = t.tasks.get_mut(id.0).and_then(Option::as_mut) else {
            return Err(crate::err::ESRCH);
        };
        if !task.trace.seized {
            // Attached, not seized: `EIO`, measured
            // (the l7.c probe: an `ATTACH` stop is `EIO`).
            return Err(crate::err::EIO);
        }
        let Some(stop) = task.trace.stop.as_mut() else {
            // Running, so there is no stop to listen from - and Linux's answer
            // is `ESRCH`, not `EIO` (the l8.c probe:
            // `LISTEN` of a running seized tracee reads `ESRCH` 3).
            return Err(crate::err::ESRCH);
        };
        // Both of a seized tracee's stops are listenable - the interrupt stop
        // (`0x8005`) and the group stop (`0x8013`) alike
        // (the l7.c probe: both answer `0`). The earlier note here
        // said only the group stop was, which was wrong.
        stop.listening = true;
        Ok(())
    })
}

/// Whether a stop signal may still stop `id`: false while it is **listening**,
/// and the first such signal is what the tracer is told about instead
/// (`PTRACE_EVENT_STOP`, `status >> 8 == 0x8013` for `SIGSTOP` - measured,
/// the l2.c probe).
pub fn listening(id: TaskId) -> bool {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .and_then(|task| task.trace.stop)
            .is_some_and(|stop| stop.listening)
    })
}

/// Stop the running task on a stop signal with nobody tracing it, and hold it
/// there until a `SIGCONT` ends the stop.
///
/// This is the non-ptrace half of "stopped": `kill -STOP`, and Ctrl-Z once
/// there is a keyboard. The parent is told with `WUNTRACED`, which is the only
/// reason `wait` has the flag at all.
pub fn group_stop(regs: &mut AbiRegs, sig: u8) {
    let id = current();
    // A traced task's group stop is its tracer's business as well as its
    // parent's. Linux reports it to the tracer, and it has to: a group stop
    // nobody is told about is a task nothing will ever resume, because the only
    // other way out is a `SIGCONT` and the tracee is inside a tracer that has no
    // shell to send one.
    let (traced, seized) = with_table(|t| {
        let trace = &t.task(id).trace;
        (trace.tracer.is_some(), trace.seized)
    });
    park(
        regs,
        Stop {
            signal: sig,
            // A seized tracee's group stop is an **event** stop, like every
            // other stop that pair produces: measured on Linux 7.3.4
            // (the l6.c probe), the group stop that follows a
            // passed-on `SIGSTOP` reads `status >> 8 == 0x8013` while an
            // `ATTACH`ed tracee's reads a plain `0x13`. The distinction is the
            // same one `PTRACE_EVENT_STOP` draws everywhere: the tracer asked
            // for this state.
            event: if seized && signal::stops_by_default(sig) {
                PTRACE_EVENT_STOP
            } else {
                PTRACE_EVENT_NONE
            },
            traced,
            reported: false,
            message: 0,
            delivering: None,
            syscall: None,
            group: true,
            listening: false,
        },
    );
}

/// Let a stopped task go on: `PTRACE_CONT`, `PTRACE_SYSCALL`, `PTRACE_DETACH`
/// and the scheduler all end up here.
///
/// `signal` is what the tracer wants delivered, zero for nothing - and that
/// zero is not a no-op. A stop entered to report a signal replaces that signal
/// with whatever the tracer names, so naming nothing is how a tracer drops it.
/// `arm` re-arms the syscall trace.
///
/// Deliberately permissive about a task that is not stopped: a tracer may arm
/// the trace or set options before its tracee has reached its first syscall
/// boundary, and answering `ESRCH` for that would be technically right and
/// useless. A task that is running simply gets the arm, and stops at the next
/// boundary as asked.
pub fn resume_traced(id: TaskId, signal: u8, arm: bool) -> bool {
    resume_traced_with(id, signal, arm, false)
}

/// [`resume_traced`] with the one extra word `PTRACE_SINGLESTEP` needs.
///
/// Linux's `PTRACE_SINGLESTEP` resumes the tracee for exactly one instruction
/// and stops it again, which on x86_64 is `RFLAGS.TF` and nothing else: the CPU
/// raises `#DB` after the instruction retires, and that vector is signed
/// `SIGTRAP` ([`crate::sched::signal::fault_kind_of_vector`]'s row 1).
///
/// This kernel used to answer `SINGLESTEP` as `SYSCALL` - a stop at the next
/// syscall boundary - which is **not** the same thing and is what made a
/// single-step-based probe of mine trace a static glibc binary in circles: the
/// tracee never advanced past a `syscall` instruction, so 300 000 "steps" all
/// reported `rip` at one address (`docs/notes/07-chromium-analysis.md` §4e).
pub fn resume_traced_with(id: TaskId, signal: u8, arm: bool, single_step: bool) -> bool {
    with_table(|t| match t.tasks.get_mut(id.0).and_then(Option::as_mut) {
        Some(task) if !task.exited => {
            // The signal this stop was reporting, if it was a delivery stop. It
            // outlives the stop below, because a resume has to know whether the
            // tracer *passed the signal on* or dropped it.
            let reported = task.trace.stop.and_then(|stop| stop.delivering);
            if let Some(reported) = reported {
                task.signals &= !signal::bit(reported);
            }
            task.trace.stop = None;
            task.trace.armed = arm;
            // A resume that does not arm syscall tracing has given up the exit
            // half of an entry stop it took: the next boundary is a new call,
            // and its exit must not be paired with this entry.
            if !arm {
                task.trace.entry_reported = false;
            }
            // The flag is set or cleared on whichever register file the stop
            // saved: a tracee stopped before its first instruction has only the
            // `user_resume` state, and one stopped by a fault has a snapshot.
            // The flag lives on the *saved register file*, which every stop
            // that a `SINGLESTEP` can be asked at has: a stop is entered from a
            // trap or a syscall boundary, and both snapshot the registers. A
            // tracee stopped before its first instruction has no snapshot and
            // nothing to step from, so it is left alone rather than trapping
            // against a state the loader owns.
            let (slot, bit) = crate::hal::STEP_BIT;
            let word = task.trace.regs.as_mut().map(|regs| &mut regs[slot]);
            if let Some(word) = word {
                if single_step {
                    *word |= bit;
                } else {
                    // Cleared on every other resume, or a tracee that was once
                    // single-stepped would keep trapping for ever.
                    *word &= !bit;
                }
            }
            if signal != 0 {
                // **Keeping the record, not replacing it.** A resume that names
                // a signal is re-delivering the one the stop was about, whose
                // record is already there - the sender's, or a fault's own
                // `si_code`/`si_addr`. Queuing an `SI_USER` record over it told
                // a handler the tracer's pid was the faulting address, which is
                // the one thing a `SIGSEGV` handler reads.
                super::child_signal::requeue_keeping_record(task, signal);
                // **A signal the tracer names at a delivery stop is passed on**,
                // and what that means is the tracee's to act on - the tracer's
                // `PTRACE_CONT` is not the context the signal takes effect in.
                // Recorded so `fault_stop` can let the fault's default action
                // happen instead of parking the tracee at the same instruction
                // again (`t-ptrace-fault-stop`'s last claim).
                task.trace.passed_on = Some(signal);
            }
            t.sched.wake(id);
            true
        }
        _ => false,
    })
}

/// Break the tracer link: `PTRACE_DETACH`, and the tracer's own death.
///
/// Whether the tracee comes back with this is not one answer but three, and they
/// are told apart by whose stop it is - see the body. What is always true is
/// that the *trace* is over: the link, the arming and the signal the attach
/// injected all go, because a tracee that kept them would be waiting on a tracer
/// that has gone.
pub fn detach_traced(id: TaskId, signal: u8) -> bool {
    with_table(|t| match t.tasks.get_mut(id.0).and_then(Option::as_mut) {
        Some(task) if !task.exited => {
            task.trace.tracer = None;
            task.trace.seized = false;
            task.trace.armed = false;
            task.trace.entry_reported = false;
            task.trace.exec_trap_after_exit = false;
            // Measured against Linux, a detach has three cases:
            //
            // * `attach` then `detach(0)` without ever `wait`ing, and the target
            //   runs on. The `SIGSTOP` the attach injected is still merely
            //   pending here, and dropping it is the whole difference: kept, the
            //   target stops itself on the way out of whatever syscall it is in,
            //   with no tracer left and nothing on the machine but a `SIGCONT`
            //   that could end that stop.
            // * The same, after the stop has been reported. That stop is the one
            //   parked with `delivering` set, so ending it is the first case one
            //   step later.
            // * A process the user stopped *before* the attach stays stopped
            //   after the detach, and stays stopped even when the detach names
            //   `SIGCONT` - the signal a detach injects goes to the tracee, not
            //   to its stop. That stop is the task's own, and only a `SIGCONT`
            //   somebody actually sends ends it.
            if task
                .trace
                .stop
                .is_some_and(|stop| stop.delivering.is_some())
            {
                task.trace.stop = None;
            }
            for stop_sig in [
                signal::SIGSTOP,
                signal::SIGTSTP,
                signal::SIGTTIN,
                signal::SIGTTOU,
            ] {
                task.signals &= !signal::bit(stop_sig);
            }
            if signal != 0 {
                queue_signal(task, signal, signal::SigInfo::user(signal, 0, 0));
            }
            // The register file stays where the tracer left it: Linux writes a
            // `PTRACE_SETREGS` straight into the task's own frame, so edits made
            // before the detach belong to the task from then on. `trace.regs` is
            // only read back by the park this task is leaving, and the next stop
            // overwrites it with a fresh snapshot.
            //
            // Waking follows the same three-way split, and for the third case it
            // is the thing to *not* do: a stopped task is held asleep by `park`,
            // so a wake here would release the very stop the detach was told to
            // leave alone.
            if task.trace.stop.is_none() {
                t.sched.wake(id);
            }
            true
        }
        _ => false,
    })
}
