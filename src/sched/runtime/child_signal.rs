use super::STARTED;
use super::child_exit::any_child_code;
use super::child_mm::child_alive_for;
use super::procfs::comm_of;
use super::task::MAX_TASKS;
use super::task::with_table;
use super::task::{ChildKind, Identity, Table, Task, WaitFor};
use crate::sched::policy::TaskId;
use alloc::sync::Arc;
use core::sync::atomic::Ordering;

pub(crate) fn table_has_deliverable(t: &Table) -> bool {
    let task = t.task(t.cur());
    let mut ready = task.signals & !task.blocked;
    while let Some(sig) = crate::sched::signal::take(&mut ready) {
        let action = task.dispositions.get(sig);
        if action.is_ignore()
            || (action.is_default()
                && matches!(
                    crate::sched::signal::default_action(sig),
                    crate::sched::signal::DefaultAction::Ignore
                ))
        {
            continue;
        }
        return true;
    }
    false
}

/// Whether a signal that would interrupt a blocking wait is pending, without
/// taking it off the pending set.
///
/// This is the question a blocking syscall asks before it sleeps: Linux
/// answers an interruptible wait with `EINTR` when a catchable, unblocked
/// signal is pending, and leaves the signal itself for the syscall gate to
/// deliver on the way out - the handler runs there, where a register file
/// exists to build its frame on. Discarded signals - `SIG_IGN`, and `SIG_DFL`
/// for a signal whose default action is to be ignored - are not pending
/// interruptions and do not count, same as in [`take_deliverable_signal`].
pub fn has_deliverable_signal() -> bool {
    with_table(|t| table_has_deliverable(t))
}

/// Whether `parent` has a child at all - one still running, or one that has
/// exited and is waiting to be collected.
///
/// `wait` needs the distinction to tell `WNOHANG`'s two "nothing to report"
/// answers apart: a child that has simply not exited yet is a 0, while having no
/// child at all is `ECHILD`. The kind is the option word's: a "clone" child is
/// not a child as far as a wait without `__WCLONE` is concerned, so it must not
/// keep this answer true (measured, `docs/notes/probes/probe_wclone.c` G1: Linux
/// answers `ECHILD` rather than parking).
pub fn has_children(parent: TaskId, kind: ChildKind) -> bool {
    with_table(|t| {
        child_alive_for(t, parent, WaitFor::Any, kind) || any_child_code(t, parent, kind).is_some()
    })
}
fn discarded_when_generated(task: &Task, sig: u8) -> bool {
    sig != crate::sched::signal::SIGCONT && task.dispositions.get(sig).is_ignore()
}

/// Whether a signal being generated for `task` is discarded because `task` is
/// the **init of its pid namespace** and this is a signal it would take by
/// default.
///
/// Linux's rule, and every clause of it is measured on the host rather than read
/// off a page (the probe_pid1*.c probe; `docs/notes/` §6.3). Four things
/// reach an init that has no handler for the signal, and everything else with a
/// default disposition is dropped:
///
/// * a signal it has a **handler** for is delivered like any other (measured:
///   the handler ran, and the `kill` answered 0 exactly as it does for one that
///   is discarded) - which is why this tests the disposition and not the signal
///   number;
/// * **SIGKILL and SIGSTOP from an ancestor namespace**: `forced` below, and
///   nothing else is let through by it - a SIGTERM from that same ancestor
///   namespace was still ignored, and from inside its own namespace a SIGKILL is
///   ignored too (measured: `kill(1, SIGKILL)`, `kill(1, SIGTERM)` and
///   `kill(1, SIGBUS)` from a sibling all return 0 and all leave the init
///   alive);
/// * a **blocked** signal, which is not judged here at all - Linux checks the
///   blocked masks before it asks this question ("blocked signals are never
///   ignored"), measured with an init that blocks SIGTERM and asks for it with
///   `sigtimedwait`. Without the clause an init could not use
///   `sigwait`/`sigtimedwait`/`signalfd` for what its members send, which is
///   exactly how a program that wants them *as data* reads them;
/// * a **synchronous fault**, also not judged here: the arch's fault handler
///   ends the task itself when the disposition is default (measured: a
///   null-pointer fault killed a namespace's init), because a discarded fault
///   signal would return the task to the faulting instruction for ever.
///
/// A kernel raise *instead of* an event - a timer expiry, a closed pipe, an
/// `alarm` the init armed itself - is **not** forced, and is measured to be
/// discarded: SIGALRM's default action is to terminate, and an init that armed
/// one without a handler survived it. So the kernel is a sender like any other
/// here, and only `force_signal` speaks for the kernel's forced kills.
///
/// The discarded signal still answers success to its sender, because that is
/// what Linux answers: the check is on delivery, not on permission. That is the
/// point of the rule - it exists so that a member of a namespace cannot take its
/// init down by accident, not so that it can *tell* that it may not.
///
/// One clause of Linux's `sig_ignored` is deliberately not here, and is named in
/// `docs/notes/` §6.3 rather than guessed at: a **traced** task does not ignore
/// signals either (`return !t->ptrace`), and whether a traced init receives one
/// this way has not been measured here.
fn init_discards(task: &Task, sig: u8, forced: bool) -> bool {
    let kernel_only = sig == crate::sched::signal::SIGKILL || sig == crate::sched::signal::SIGSTOP;
    task.pid_ns.is_init(task.tgid.0)
        && task.blocked & crate::sched::signal::bit(sig) == 0
        && task.dispositions.get(sig).is_default()
        && !(forced && kernel_only)
}

/// Add `sig` to `task`'s pending set and store the `siginfo_t` a handler will
/// read for it. The one place a bit and its record are set together, so no
/// raise site can leave a handler looking at a zeroed `signo`.
///
/// An ignored signal never gets here in effect: `task`'s disposition decides,
/// and the kernel's own raises (a timer expiry, a broken pipe, a child's exit)
/// follow the same rule a `kill` does - including against a namespace's init,
/// which is measured to survive an `alarm(2)` it armed itself.
pub(crate) fn queue_signal(task: &mut Task, sig: u8, info: crate::sched::signal::SigInfo) {
    if discarded_when_generated(task, sig) || init_discards(task, sig, false) {
        return;
    }
    enqueue(task, sig, info);
}

/// Add `sig` to `task`'s pending set as a **forced** kernel raise - Linux's
/// `force_sig`, the `SEND_SIG_PRIV` of a `do_exit`'s neighbourhood rather than a
/// sender's `kill` - and wake nobody: the callers wake their own targets.
///
/// The one kernel path that reaches past a pid namespace init's protection
/// ([`init_discards`]), which is why it exists: a namespace's death is delivered
/// with SIGKILL, and a nested namespace's *own* init is one of its targets - a
/// task whose members cannot end it, so a non-forced kill would leave a
/// namespace running inside one that is gone.
pub(crate) fn force_signal(task: &mut Task, sig: u8) {
    if discarded_when_generated(task, sig) || init_discards(task, sig, true) {
        return;
    }
    enqueue(task, sig, crate::sched::signal::SigInfo::kernel(sig));
}

/// Queue the signal a dying child was born to report to the parent it leaves
/// behind - Linux's `do_notify_parent`, and the delivery half of `clone`'s low
/// byte whose *kind* half is [`ChildKind`].
///
/// `sig` is the child's `exit_signal`, the byte its `clone` carried, which is
/// **not** always `SIGCHLD`. Answers whether the record was queued; the caller
/// wakes the parent regardless, because a `wait` parked for a child no signal
/// will ever announce still has to be let go.
///
/// Whether the parent is told is the parent's own decision, and the rule is not
/// what either half of it suggests. Measured one scenario per disposition on a
/// host (`docs/notes/probes/probe_exitsig.c`), the child's byte the only variable:
///
///   * `0`: nothing, whatever the parent's mask - "no signal" is the request
///     (C1: a `SIGCHLD`-blocked parent reads nothing, while `__WCLONE` still
///     collects the corpse);
///   * the byte is `SIGCHLD` (17): the pre-existing special case, unchanged -
///     queued when the parent has a handler *or* has it **blocked**, never when
///     it is `SIG_IGN` ("a blocked signal is never ignored" holds everywhere
///     except here, where the ignore is asked first - K1);
///   * any other signal: queued when the parent has a handler, **or** has it
///     blocked, **or** its default action is not one Linux ignores. So a
///     `SIG_IGN` parent that blocks it still gets the record (F1: a blocked,
///     ignored `SIGTERM` is delivered where the `SIGCHLD` shape is dropped), a
///     `SIG_DFL` parent gets it only while blocked (G1/H1: `clone(SIGURG)` is
///     dropped unblocked and delivered blocked), and a `SIG_DFL`, unblocked
///     parent is **killed** by a `clone(SIGTERM)` child's death (I1) - the
///     reason the byte has to be delivered rather than folded into `SIGCHLD`.
///     `SIGCONT` is one of these and not an ignored-by-default signal: a
///     `clone(SIGCONT)` child's death is delivered, and on Linux it *resumes* a
///     stopped parent (`docs/notes/probes/probe_exitsig_cont.c`). This path `enqueue`s
///     the record as it does every other byte's; the state change that resume
///     is - Linux's sender-side `signal_wake_up` - lives in the `kill` path and
///     is not done for a death record, which is named rather than pretended.
///
/// The namespace-init protection ([`init_discards`]) applies here as it does to
/// a `kill`, so a parent that is the init of its pid namespace is not ended by
/// a child of its own. `discarded_when_generated` deliberately does **not**:
/// that predicate drops every `SIG_IGN` signal, which would erase F1 above
/// before the rule that wants it ran.
pub(crate) fn notify_parent_of_death(
    parent: &mut Task,
    sig: u8,
    info: crate::sched::signal::SigInfo,
) -> bool {
    if sig == 0 {
        return false;
    }
    let action = parent.dispositions.get(sig);
    let blocked = parent.blocked & crate::sched::signal::bit(sig) != 0;
    let deliver = if action.is_ignore() {
        // `SIG_IGN` asks first for `SIGCHLD` and last for everything else: only
        // a blocked signal is "never ignored", and `SIGCHLD` is the one signal
        // exempted from that (K1 against F1).
        sig != crate::sched::signal::SIGCHLD && blocked
    } else {
        !action.is_default() || blocked || !crate::sched::signal::ignored_by_default(sig)
    };
    if !deliver || init_discards(parent, sig, false) {
        return false;
    }
    enqueue(parent, sig, info)
}

/// Put a raised signal where its ABI says it belongs. A standard signal
/// coalesces into `siginfo[sig]` — a second copy before the first is handled
/// changes nothing, and a `sigqueue` of a standard signal is never refused
/// (measured: at `RLIMIT_SIGPENDING` itself, `sigqueue(SIGUSR1)` succeeds and
/// the signal is pending). A real-time signal is pushed onto the per-task FIFO
/// ring so every copy survives with its own `si_value`, and its `Pending` bit
/// stays set while the ring still holds one of that number.
///
/// Answers whether the copy was taken. `false` is only reachable for a
/// real-time signal whose ring is full, and the caller reads it as the door it
/// came through reads it: see [`Sent`].
fn enqueue(task: &mut Task, sig: u8, mut info: crate::sched::signal::SigInfo) -> bool {
    if crate::sched::signal::is_rt(sig) {
        // Stamp the number so `RtQueue::pop`/`holds` can match it later; a
        // user `siginfo_t` could otherwise carry an unrelated `si_signo`.
        info.signo = sig as i32;
        if task.rtq.push(info) {
            crate::sched::signal::add(&mut task.signals, sig);
            return true;
        }
        return false;
    }
    crate::sched::signal::add(&mut task.signals, sig);
    if (sig as usize) < crate::sched::signal::SIGINFO_SLOTS {
        task.siginfo[sig as usize] = info;
    }
    true
}

/// Is the record behind `sig` a **freed** one - a deleted timer's, whose
/// `sigqueue` went while the pending bit stayed?
///
/// One question in one place because three doors have to agree about it, and a
/// door that disagrees is how a stale bit keeps a promise nobody can keep:
/// Linux's answer to all of them is "there is no signal here" (measured on
/// 7.3.4, the del3.c/del4.c probes - unblocking runs no handler, a
/// `signalfd` read is `EAGAIN`, and a blocking `sigtimedwait` parks its whole
/// timeout and then answers `EAGAIN`), and the bit is dropped by whichever door
/// looks first.
fn record_is_freed(task: &Task, sig: u8) -> bool {
    if crate::sched::signal::is_rt(sig) {
        // A real-time record is freed in place, so ask the queue: `holds` stays
        // true until the record is popped, which is exactly the stale shape.
        task.rtq.holds_freed(sig)
    } else {
        let slot = (sig as usize).min(crate::sched::signal::SIGINFO_SLOTS - 1);
        task.siginfo[slot].signo == sig as i32 && task.siginfo[slot].freed
    }
}

/// What a [`send_signal_info`] found at the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// The target took the signal, or discarded it as its own disposition said
    /// (an ignored signal, an orphaned group's stop, a namespace init's). Every
    /// one of those is a success to the sender, which is what Linux answers.
    Taken,
    /// No such task, or it has already exited: the syscall layer answers
    /// `ESRCH`.
    NoTask,
    /// The target's queued-signal budget is full, so the copy was **not**
    /// queued. Only `sigqueue`/`rt_sigqueueinfo` report this (`EAGAIN`);
    /// `kill`/`tgkill` drop the copy and still answer 0, which is Linux's
    /// measured split (`docs/notes/probes/probe_sigpending.c`, `probe_sigpending8.c`).
    QueueFull,
}

/// Send `sig` to `id` with an `SI_USER` record naming the caller. The plain
/// `kill`/`tgkill` shape; a `sigqueue` goes through [`send_signal_info`] so it
/// can carry a payload.
///
/// A full queue is not an error here: Linux's `kill` reports nothing for one,
/// and dropping the copy is what it does with it.
pub fn send_signal(id: TaskId, sig: u8) -> bool {
    let (pid, uid) = with_table(|t| {
        let cur = t.task(t.cur());
        // The sender's **number**, not its slot: `si_pid` is read by a handler
        // and compared against the `getpid()` that sent the signal, so a slot
        // here was right only while the two were the same integer. The number is
        // asked of the sender's own namespace - the one whose numbers the
        // receiver, being in the same chain, spells the sender with
        // (`docs/notes/` §6.121).
        let number = cur.pid_ns.number_of(cur.tgid.0);
        (
            number.map_or(cur.tgid.0 as i32, |n| n as i32),
            cur.identity.ruid as i32,
        )
    });
    send_signal_info(id, sig, crate::sched::signal::SigInfo::user(sig, pid, uid)) != Sent::NoTask
}

/// Send `sig` to `id` with the record a **`tkill`/`tgkill`** door owes:
/// `SI_TKILL` (-6), not the `SI_USER` (0) a plain `kill` produces.
///
/// The code names which door raised the signal, and a receiver reads it: Linux
/// gives `kill(2)` `SI_USER` and `tkill`/`tgkill` `SI_TKILL`, which is the one
/// negative code `rt_sigqueueinfo` refuses to accept from a caller because it
/// names a sender only the kernel can have produced. Measured on 7.3.4
/// (the t4.c probe, one blocked signal read through a `signalfd`
/// per door): `raise` -6, `kill(self)` 0, `tgkill(self)` -6, `tkill(self)` -6,
/// `sigqueue` -1. This kernel answered 0 for all four sender doors, so a
/// receiver could not tell `tgkill` from `kill` at all.
///
/// `libc`'s `raise` is `tgkill`, which is why the same measurement is what pins
/// `raise`'s record too.
pub fn send_signal_tkill(id: TaskId, sig: u8) -> bool {
    let (pid, uid) = with_table(|t| {
        let cur = t.task(t.cur());
        let number = cur.pid_ns.number_of(cur.tgid.0);
        (
            number.map_or(cur.tgid.0 as i32, |n| n as i32),
            cur.identity.ruid as i32,
        )
    });
    let info =
        crate::sched::signal::SigInfo::signed(sig, 0, crate::sched::signal::SI_TKILL, pid, uid, 0);
    send_signal_info(id, sig, info) != Sent::NoTask
}

/// Generate `SIGPIPE` for the running task: the signal a `write`-family door
/// owes when it answers `EPIPE`.
///
/// Linux raises it **inside** the call, so the handler runs on the way out of
/// the same syscall and sees the write's `EPIPE` in its `ucontext` - measured
/// on a current host (`docs/notes/probes/probe_sigpipe.c`, Linux 7.2.11): a handler's
/// flag is already set when `write` returns, and a blocked signal is pending
/// with the write's `EPIPE` returned. The record is `SI_USER`, which is what
/// `send_sig(SIGPIPE, current, 0)` stamps (measured `si_code == 0`).
///
/// Whether the door raises at all is the door's question, not this one's:
/// `MSG_NOSIGNAL` and a sequenced-packet AF_UNIX send are the two measured
/// suppressions (`docs/notes/` §4.1.13).
pub fn raise_sigpipe() {
    let _ = send_signal(crate::sched::current(), crate::sched::signal::SIGPIPE);
}

/// Send `sig` to `id`, recording `info` as the `siginfo_t` a handler will read.
///
/// `NoTask` when the task does not exist or has already exited, which the
/// syscall layer reports as `ESRCH`; `QueueFull` when its queued-signal budget
/// refused the copy, which only the `sigqueue` door reports.
///
/// `sig` of 0 is the POSIX existence probe: it delivers nothing and only
/// reports liveness. With no handler machinery there is nothing to deliver to
/// anyway: the bit waits in the task's pending set, and the task dies at its
/// next blocking point.
///
/// The budget is `RLIMIT_SIGPENDING`, and it is Linux's in three ways measured
/// on a real kernel (the probe_sigpending5.c/probe_sigpending7.c/probe_sigpending9.c/probe_sigpending10.c probes): the quantity is
/// the *user's* queued total, counted across that user's tasks and across signal
/// numbers (a sibling that queued nothing is refused while the caller holds the
/// quota); the limit is the **target's**, not the sender's (a sender with a
/// limit of 1 still delivered to a target whose limit was 4); and a standard
/// signal is never charged at all, because a second copy of it coalesces
/// instead of allocating.
pub fn send_signal_info(id: TaskId, sig: u8, info: crate::sched::signal::SigInfo) -> Sent {
    with_table(|t| {
        // The first look is immutable: whether the signal is delivered,
        // discarded or refused, the answer is read off the same facts.
        let Some(task) = t.tasks.get(id.0).and_then(Option::as_ref) else {
            return Sent::NoTask;
        };
        if task.exited {
            return Sent::NoTask;
        }
        if sig == 0 {
            // The existence probe delivers nothing. Every answer it has is in
            // the `Taken` above.
            return Sent::Taken;
        }
        // POSIX 2.4.3: a stop signal generated for a member of an orphaned
        // process group is discarded. The group is one whose members' parents
        // are all gone or all in other sessions - a group nothing could
        // un-stop, because the only un-stop is a SIGCONT from outside and no
        // same-session parent outside the group is left to send one. A shell
        // that finds itself in the background of its terminal raises SIGTTIN
        // to its own group exactly this way; discarding it is the difference
        // between "job control off" and a login that freezes forever.
        // `SIGSTOP` is not on the list: it is uncatchable, and `kill -STOP`
        // stays exactly what it says.
        if crate::sched::signal::stops_by_default(sig)
            && sig != crate::sched::signal::SIGSTOP
            && orphaned_group(t, task.pgid)
        {
            return Sent::Taken;
        }
        // And a namespace's init is not endable from inside its own namespace.
        // The `forced` half is Linux's: a sender in an **ancestor** namespace
        // may push SIGKILL/SIGSTOP through, and that is the whole of it - a
        // SIGTERM from that same ancestor is still discarded. The kernel's own
        // raises are not forced either (measured: an `alarm` an init armed
        // itself is discarded); `force_signal` is what speaks for those. The
        // signal is discarded, not refused: the `true` below is the answer
        // Linux gives, and a `kill` dropped this way still returns 0.
        let forced = t.task(t.cur()).pid_ns.is_ancestor_of(&task.pid_ns);
        if init_discards(task, sig, forced) {
            return Sent::Taken;
        }
        // The queued-signal budget, read while the borrow is still shared - the
        // count walks every task of the target's user, and the mutable borrow
        // below would have taken the table. It comes after the "discarded
        // anyway" rules above because a copy that is about to be thrown away
        // never needs a slot, and Linux agrees: `prepare_signal` discards
        // before the allocation that can fail.
        if crate::sched::signal::is_rt(sig)
            && !discarded_when_generated(task, sig)
            && queued_for_user(t, task.identity.ruid)
                >= task.rlimits[crate::abi::RLIMIT_SIGPENDING].cur
        {
            return Sent::QueueFull;
        }
        let Some(task) = t.tasks.get_mut(id.0).and_then(Option::as_mut) else {
            return Sent::NoTask;
        };
        // An ignored signal is discarded as it is generated: the process has
        // said it does not want it, and a bit left pending would come back to
        // life - with its *default* action - the moment the disposition
        // changed. `SIGCONT` is exempt, and the state change it carries is
        // below this: ignoring a resume does not mean "stay stopped".
        if !discarded_when_generated(task, sig) && !enqueue(task, sig, info) {
            // The target's own ring, which the user budget above has not
            // already refused: only reachable when the limit was raised past
            // the storage, and still an honest "no room" rather than a drop.
            return Sent::QueueFull;
        }
        // `SIGCONT` is the one signal whose effect is on the *state* of a task
        // rather than on its pending set, and this is the only place a task's
        // state can be changed from outside it.
        if sig == crate::sched::signal::SIGCONT {
            // It cancels the stop signals still queued, so that a task woken
            // by it does not stop again on the way out.
            for stop_sig in [
                crate::sched::signal::SIGSTOP,
                crate::sched::signal::SIGTSTP,
                crate::sched::signal::SIGTTIN,
                crate::sched::signal::SIGTTOU,
            ] {
                task.signals &= !crate::sched::signal::bit(stop_sig);
            }
            // And it ends a group stop. A *traced* stop is deliberately not
            // ended here: only the tracer may resume its tracee, and a
            // `SIGCONT` that resumed one would not break the stop so much as
            // the protocol the stop exists for.
            //
            // A **listening** stop is the one exception, and it is measured
            // (the l6.c probe): `SIGCONT` while listening leaves
            // the tracee stopped and hands the tracer an *event* stop -
            // `status >> 8 == 0x8005`, `/proc/<pid>/stat` still `t` - because
            // `PTRACE_LISTEN` is the tracer saying "do not resume me, tell me".
            // Clearing the stop there would run a tracee the tracer still owns.
            if let Some(stop) = task.trace.stop {
                if stop.listening {
                    task.trace.stop = Some(crate::sched::runtime::task::Stop {
                        signal: crate::sched::signal::SIGTRAP,
                        event: crate::abi::PTRACE_EVENT_STOP,
                        group: false,
                        listening: false,
                        reported: false,
                        ..stop
                    });
                    task.trace.continued = false;
                } else if stop.group {
                    task.trace.stop = None;
                    task.trace.continued = true;
                }
            }
        }
        // A stop signal has nothing to say to a task that is already stopped,
        // and waking it would say the opposite of the signal: the park a group
        // stop sits in is held by the scheduler's sleep, so a wake releases it
        // and the task runs on with a stop nobody ended. `kill -STOP` on a
        // *running* task still has to wake it, or the stop waits for the next
        // syscall boundary - and one that arrives while it is parked in a
        // `PTRACE_ATTACH`'s own queue is the case a debugger's target is in.
        let held = crate::sched::signal::stops_by_default(sig)
            && task.trace.stop.is_some_and(|stop| stop.group);
        if !held {
            t.sched.wake(id);
        }
        Sent::Taken
    })
}

/// The queued real-time records the user `ruid` holds, across every one of that
/// user's tasks and across signal numbers.
///
/// This is the quantity Linux's `RLIMIT_SIGPENDING` bounds — its
/// `user_struct::sigpending`, charged in `__sigqueue_alloc` from the *target*
/// task's credentials. Measured on a real kernel (`docs/notes/probes/probe_sigpending7.c`):
/// filling one number to the limit refuses a `sigqueue` of a different number,
/// and a sibling process of the same uid is refused while the filler holds the
/// quota (`docs/notes/probes/probe_sigpending.c`).
pub(crate) fn queued_for_user(t: &Table, ruid: u32) -> u64 {
    t.tasks
        .iter()
        .flatten()
        .filter(|other| other.identity.ruid == ruid)
        .map(|other| other.rtq.queued() as u64)
        .sum()
}

/// Whether `pgid` is an orphaned process group: no live member has a live
/// parent in the same session outside the group.
///
/// That is POSIX's definition, in the words this kernel can now honour. The
/// parent that keeps a group un-orphaned is one `wait`ing in the same
/// session but a different group - the shell behind a job. A getty's session
/// has no such parent: the login shell's parent, login, is in the group, and
/// login's own parent, init, sits in another session - so a login shell that
/// raises a stop signal to itself has it discarded rather than stranded
/// forever with the screen frozen behind it.
fn orphaned_group(t: &Table, pgid: TaskId) -> bool {
    t.tasks.iter().flatten().all(|task| {
        !(task.pgid == pgid
            && task
                .parent
                .and_then(|parent| t.tasks.get(parent.0).and_then(Option::as_ref))
                .is_some_and(|parent| {
                    !parent.exited && parent.session == task.session && parent.pgid != pgid
                }))
    })
}

/// The process group the running task belongs to.
pub fn current_pgid() -> TaskId {
    with_table(|t| t.task(t.cur()).pgid)
}

/// The group `id` is in, or `None` when the task is gone.
pub fn pgid_of(id: TaskId) -> Option<TaskId> {
    with_table(|t| t.tasks.get(id.0)?.as_ref().map(|task| task.pgid))
}

/// The session a task belongs to, by the ABI's number.
///
/// A *group* has one too - every member of a group is in the same session, so
/// the leader's answer is the group's - and that is the question `TIOCSPGRP`
/// asks before it moves a terminal's foreground: a terminal carries the
/// signals of its own session, not of any group that names it.
pub fn session_of(id: TaskId) -> usize {
    with_table(|t| t.task(id).session.0)
}

/// Bind the running task's controlling terminal, by the terminal's device id.
///
/// `TIOCSCTTY` is the caller. Binding is two facts at once: `/dev/tty` opens
/// onto this terminal for this process from now on, and - the Linux
/// `__proc_set_tty` behaviour - the terminal's foreground goes to the
/// acquiring process's group, so the getty that just became a session leader
/// also owns the line before anyone reads or writes it.
pub fn acquire_controlling_tty(dev_id: (u32, u32)) {
    with_table(|t| {
        t.task_mut(t.cur()).ctty = Some(dev_id);
    });
    // Outside the table borrow: the foreground is the tty's own state, and
    // `set_foreground` takes its own critical section.
    if let Some(tty) = crate::vfs::tty::by_dev_id(dev_id) {
        tty.set_foreground(Some(current_pgid()));
    }
}

/// The controlling terminal of the running task, by device id - what an
/// open of `/dev/tty` resolves to. `None` is a process that has acquired
/// none, and there is no default to fall back on: a controlling terminal is
/// the process's own history, not a machine-wide answer.
#[cfg(target_os = "none")]
pub fn controlling_tty_of_current() -> Option<(u32, u32)> {
    with_table(|t| t.task(t.cur()).ctty)
}

/// Whether the running task leads its own session.
///
/// The session field names the leader, so a leader is the task whose own id it
/// is - the identity [`become_session_leader`] writes. `TIOCNOTTY` asks it
/// because the two askers are answered differently: the leader gives up the
/// session's terminal, and anybody else gives up only its own record of it.
pub fn current_is_session_leader() -> bool {
    with_table(|t| {
        let me = t.cur();
        t.task(me).session == me
    })
}

/// Hand the running task's controlling terminal back.
///
/// `TIOCNOTTY` has two shapes, and Linux tells them apart by who asks. A
/// session leader gives up the *session's* terminal: every task still naming it
/// loses the name - which is what makes the whole session's `/dev/tty` stop
/// opening - and the terminal itself is left with no foreground group. Any
/// other task gives up only its own record, and the session keeps the line.
///
/// Both halves are measurements, not readings of `tty_ioctl` (a current host,
/// `docs/notes/probes/probe_tty_notty.c`): a child's `TIOCNOTTY` leaves the leader's
/// `/proc/<pid>/stat` `tty_nr` unchanged and the terminal still answer
/// `TIOCGPGRP` with the leader's group, while a leader's leaves `tty_nr` at
/// zero, `tcgetpgrp` at `ENOTTY` and `/dev/tty` at `ENXIO`.
pub fn release_controlling_tty(dev_id: (u32, u32), session_wide: bool) {
    with_table(|t| {
        if session_wide {
            for task in t.tasks.iter_mut().flatten() {
                if task.ctty == Some(dev_id) {
                    task.ctty = None;
                }
            }
        } else {
            t.task_mut(t.cur()).ctty = None;
        }
    });
}

/// The identity of the running task: the real, effective and saved ids of
/// its user and group. This is what `getuid`'s family reads and what
/// `setuid`'s family writes, after the syscall layer has applied the man
/// page's rules - the rules live there, because they are answers about
/// calls, and only the storage lives here.
#[cfg(target_os = "none")]
pub fn current_identity() -> Identity {
    with_table(|t| t.task(t.cur()).identity.clone())
}

/// The six ids of an [`Identity`], as [`crate::cred`] compares them.
fn ids_of(identity: &Identity) -> crate::cred::Ids {
    crate::cred::Ids {
        ruid: identity.ruid,
        euid: identity.euid,
        suid: identity.suid,
        rgid: identity.rgid,
        egid: identity.egid,
        sgid: identity.sgid,
    }
}

/// The running process's credentials, as a snapshot.
pub fn current_credentials() -> crate::cred::Credentials {
    with_table(|t| t.task(t.cur()).mm.credentials())
}

/// The user namespace the running task reads its ids through.
///
/// Every observation of an id goes through this: `getuid`'s family translates
/// the stored id it holds, and the moment the caller is in a namespace with an
/// empty table (which is the state `unshare(CLONE_NEWUSER)` leaves it in) it
/// reads [`crate::userns::NO_MAP_ID`] for everything, its own id included. A task
/// on a machine that never unshared is in the machine's namespace, whose identity
/// map makes this a pass-through.
pub fn current_user_ns() -> Arc<crate::userns::UserNs> {
    with_table(|t| Arc::clone(&t.task(t.cur()).user_ns))
}

/// Change one field of the running process's credentials in place. The
/// read-modify-write is the table lock's, so two of these cannot interleave.
pub fn with_current_credentials<R>(f: impl FnOnce(&mut crate::cred::Credentials) -> R) -> R {
    with_table(|t| t.task(t.cur()).mm.with_credentials(f))
}

/// Another task's credentials, or `None` when no such task is live.
pub fn credentials_of(id: TaskId) -> Option<crate::cred::Credentials> {
    with_table(|t| {
        let task = t.tasks.get(id.0).and_then(Option::as_ref)?;
        (!task.exited).then(|| task.mm.credentials())
    })
}

/// Another task's user and group identity, or `None` when no such task is
/// live.
///
/// The shape [`credentials_of`] has, and it exists for the same reason: the
/// caller is not the task, so `current_identity` cannot answer. `waitid`
/// writes a *stopped* or *continued* child's real uid into its record, and
/// those two events are reported while the child is still in the table - a
/// death, which is not, carries the uid on the record instead
/// ([`crate::sched::Retired`]).
pub fn identity_of(id: TaskId) -> Option<Identity> {
    with_table(|t| {
        let task = t.tasks.get(id.0).and_then(Option::as_ref)?;
        (!task.exited).then(|| task.identity.clone())
    })
}

/// May the running task inspect `target` - the question `PTRACE_ATTACH` and
/// `process_vm_readv`/`writev` both ask? The policy is
/// [`crate::cred::ptrace_may_access`]; this gathers the two sides of it.
///
/// Three answers rather than two, because the callers owe different errnos:
/// `None` when no such task is live (`ESRCH`), `Some(false)` when it is live
/// and refused (`EPERM`), `Some(true)` when it may be inspected. A task always
/// passes for its own thread group, so a thread reading its own memory through
/// `process_vm_*` is unaffected.
/// The descriptor table a task holds, for `kcmp`'s `KCMP_FILE` and `KCMP_FILES`.
///
/// The `Arc` **is** the identity, which is what makes this the right accessor for
/// a call whose answer is a pointer comparison: `dup` puts one `Arc<File>` in two
/// slots, two `open`s put two, and a `clone(CLONE_FILES)` thread shares the whole
/// table while a forked child gets a copy. Answering with a bool instead would
/// lose the distinction `KCMP_FILES` is asked for.
pub fn fds_of(target: TaskId) -> Option<alloc::sync::Arc<crate::vfs::file::FdTable>> {
    with_table(|t| {
        let task = t.tasks.get(target.0).and_then(Option::as_ref)?;
        if task.exited {
            return None;
        }
        Some(task.fds.clone())
    })
}

/// The thread group a slot belongs to, or the slot itself when it is a group
/// leader with nobody else in it.
///
/// `kcmp`'s `KCMP_VM`/`KCMP_FS`/`KCMP_SIGHAND`/`KCMP_IO` all compare a
/// **group-owned** object in this kernel: an address space, a cwd/root/umask
/// triple, a handler table and an I/O context are shared by the group rather than
/// held per task. So the identity to compare is the group's, and `self`/`self` is
/// equal while a forked child is not - which is what Linux answered for the same
/// pairs (the kcmp2.c probe).
pub fn group_identity(target: TaskId) -> usize {
    thread_group_of(target).unwrap_or(target).0
}

pub fn may_inspect(target: TaskId) -> Option<bool> {
    with_table(|t| {
        let me = t.cur();
        let them = t.tasks.get(target.0).and_then(Option::as_ref)?;
        if them.exited {
            return None;
        }
        let same_group = t.task(me).tgid == them.tgid;
        Some(crate::cred::ptrace_may_access(
            ids_of(&t.task(me).identity),
            &t.task(me).mm.credentials(),
            ids_of(&them.identity),
            &them.mm.credentials(),
            same_group,
        ))
    })
}

/// Store the running task's identity. The caller has validated the change;
/// this is the table's half of the bargain.
///
/// It is also where the credential rules hang, because every path that moves a
/// uid or gid - `setuid`/`setresuid`/`setreuid` and their group spellings -
/// lands here and nowhere else. A `setgroups` also lands here, with the same
/// six ids, which is why the rule asks whether any of them actually moved
/// before touching a capability: Linux does not clear a capability because a
/// process re-declared its supplementary groups.
#[cfg(target_os = "none")]
pub fn set_current_identity(identity: Identity) {
    with_table(|t| {
        let id = t.cur();
        let old = t.task(id).identity.clone();
        let mm = Arc::clone(&t.task(id).mm);
        let (old_ids, new_ids) = (ids_of(&old), ids_of(&identity));
        t.task_mut(id).identity = identity;
        mm.with_credentials(|c| c.on_identity_change(old_ids, new_ids));
    });
}

/// The running task's file-creation mask - what `umask(2)` reports, and what
/// every create masks the mode it was given with.
pub fn current_umask() -> u32 {
    with_table(|t| t.task(t.cur()).fs.umask())
}

/// Store the running task's file-creation mask. The syscall layer has already
/// narrowed it to the twelve bits a mode can hold. It lands on the process's
/// shared [`crate::sched::FsStruct`], so a thread's `umask` is its process's.
pub fn set_current_umask(mask: u32) {
    with_table(|t| t.task(t.cur()).fs.set_umask(mask));
}

/// The OOM score adjustment of `pid` and the floor of it, as
/// `/proc/<pid>/oom_score_adj` reads the pair. `None` when no such task exists
/// Which is what makes the file go away with the process it described.
#[cfg(target_os = "none")]
/// The execution-environment word `personality(2)` reports for `pid`.
///
/// **One owner.** This kernel has exactly one persona - `PER_LINUX`, word `0` -
/// and refuses every other with `EINVAL`, so the function is a constant; it
/// exists as a function rather than a constant a caller may copy so that
/// `/proc/<pid>/personality` and the `personality(2)` handler answer from the
/// same place. Two copies of `0` would drift the day a second persona lands,
/// and the proc file would be the one nobody remembered to move
/// (`docs/notes/` §6.101's rule: a field readable in the common case must be
/// answered from the kernel, not from the case that happens to be usual).
///
/// `None` only for a task slot that names nobody.
pub fn personality_of(pid: usize) -> Option<u32> {
    with_table(|t| t.tasks.get(pid).and_then(Option::as_ref).map(|_| 0))
}

pub fn oom_score_adj_of(pid: usize) -> Option<(i32, i32)> {
    with_table(|t| {
        t.tasks
            .get(pid)
            .and_then(Option::as_ref)
            .map(|tk| (tk.oom_score_adj, tk.oom_score_adj_min))
    })
}

/// Write `pid`'s OOM score adjustment, taking the floor down with it when the
/// new value asks for a more protective one - Linux's `sig->oom_score_adj_min`,
/// the record of the most protective value this process has ever been given.
/// `false` says the process is gone, so a write racing an exit reports the
/// vanished file instead of pretending to have changed it.
///
/// Who may lower the floor is not decided here: that is a rule about the
/// writer, and the file answers it where the errnos are mapped.
#[cfg(target_os = "none")]
pub fn set_oom_score_adj(pid: usize, value: i32) -> bool {
    with_table(|t| match t.tasks.get_mut(pid) {
        Some(Some(task)) => {
            task.oom_score_adj = value;
            if value < task.oom_score_adj_min {
                task.oom_score_adj_min = value;
            }
            true
        }
        _ => false,
    })
}

/// `pid`'s nice value, or `None` when no such live task exists. Backs
/// `getpriority`'s `PRIO_PROCESS`.
#[cfg(target_os = "none")]
pub fn nice_of(pid: usize) -> Option<i32> {
    with_table(|t| {
        t.tasks
            .get(pid)
            .and_then(Option::as_ref)
            .filter(|tk| !tk.exited)
            .map(|tk| tk.nice)
    })
}

/// The target task's `RLIMIT_NICE` soft ceiling (`rlim_cur`), for
/// `setpriority`'s `can_nice` direction check (`crate::abi::nice_raise_allowed`).
/// `None` when no live task sits at `slot`; [`nice_of`] answers the same
/// liveness and the later `set_nice` reports `ESRCH` for a task that is gone.
#[cfg(target_os = "none")]
pub fn nice_ceiling_of(slot: TaskId) -> Option<u64> {
    with_table(|t| {
        t.tasks
            .get(slot.0)
            .and_then(Option::as_ref)
            .filter(|tk| !tk.exited)
            .map(|tk| tk.rlimits[crate::abi::RLIMIT_NICE].cur)
    })
}

/// One task's block-I/O priority word - `ioprio_get`'s `IOPRIO_WHO_PROCESS`
/// answer, and `None` for a task that is gone.
#[cfg(target_os = "none")]
pub fn ioprio_of(task: TaskId) -> Option<u16> {
    with_table(|t| {
        t.tasks
            .get(task.0)
            .and_then(|slot| slot.as_ref())
            .map(|task| task.ioprio)
    })
}

/// Set `task`'s block-I/O priority word. `false` says the task is gone.
#[cfg(target_os = "none")]
pub fn set_ioprio(task: TaskId, word: u16) -> bool {
    with_table(|t| match t.tasks.get_mut(task.0) {
        Some(Some(task)) if !task.exited => {
            task.ioprio = word;
            true
        }
        _ => false,
    })
}

/// The word `ioprio_get`'s **`IOPRIO_WHO_PGRP`/`_USER`** shapes answer: the
/// strongest priority any member holds.
///
/// Measured on Linux 7.3.4 (the iop5.c probe), and it is not a
/// plain max: the **class** is the highest any member has, and among members
/// *of that class* the **data is the lowest number** - so a parent at `BE/7`
/// beside a child at `BE/1` answers `BE/1` (`0x4001`), because a lower data
/// value is the stronger best-effort priority. A parent at `IDLE` beside a child
/// at `BE/4` answers `BE/4`, the higher class winning regardless of data.
///
/// `None` when no member is left, which the door reports as `ESRCH`.
#[cfg(target_os = "none")]
pub fn strongest_ioprio(members: &[TaskId]) -> Option<u16> {
    with_table(|t| {
        members
            .iter()
            .filter_map(|id| t.tasks.get(id.0).and_then(|s| s.as_ref()))
            .filter(|task| !task.exited)
            .map(|task| task.ioprio)
            // Highest class first, then the lowest data within that class.
            .max_by_key(|word| ((word >> 13) & 7, u16::MAX - (word & 0x1fff)))
    })
}

/// Set `pid`'s nice value. `false` says the process is gone (or was never
/// there), which `setpriority` reports as `ESRCH`.
#[cfg(target_os = "none")]
pub fn set_nice(pid: usize, value: i32) -> bool {
    with_table(|t| match t.tasks.get_mut(pid) {
        Some(Some(task)) if !task.exited => {
            task.nice = value;
            true
        }
        _ => false,
    })
}

/// The live tasks whose real uid is `ruid`. Backs `getpriority`/`setpriority`'s
/// `PRIO_USER`.
#[cfg(target_os = "none")]
pub fn uid_members(ruid: u32) -> alloc::vec::Vec<TaskId> {
    with_table(|t| {
        t.tasks
            .iter()
            .enumerate()
            .filter(|(_, slot)| {
                slot.as_ref()
                    .is_some_and(|task| task.identity.ruid == ruid && !task.exited)
            })
            .map(|(slot, _)| TaskId(slot))
            .collect()
    })
}

/// Record the running process's `comm` from `PR_SET_NAME`: `name` is the
/// caller's bytes, stored NUL-terminated within the 16 that `TASK_COMM_LEN`
/// allows. This is what makes `PR_SET_NAME` do something - and `/proc`'s `comm`
/// and `PR_GET_NAME` report it - instead of accepting and dropping.
#[cfg(target_os = "none")]
pub fn set_current_comm(name: &[u8]) {
    with_table(|t| t.task(t.cur()).mm.set_comm_name(name));
}

/// The running process's `comm` as the 16 bytes `PR_GET_NAME` hands back: the
/// `PR_SET_NAME` bytes verbatim if one was set, else the derived basename packed
/// NUL-terminated - matching Linux, which reports the image name, not nothing.
#[cfg(target_os = "none")]
pub fn current_comm_bytes() -> [u8; 16] {
    with_table(|t| {
        let task = t.task(t.cur());
        let stored = task.mm.comm_name_bytes();
        if stored[0] != 0 {
            return stored;
        }
        let derived = comm_of(task);
        let mut out = [0u8; 16];
        for (slot, &b) in out.iter_mut().zip(derived.as_bytes().iter().take(15)) {
            *slot = b;
        }
        out
    })
}

/// The UTS namespace the running task reads its names from - `uname`'s
/// `nodename` and `domainname`, and what `/proc/sys/kernel/{hostname,domainname}`
/// report.
///
/// The `Arc` is cloned out of the table and the table's lock dropped before the
/// caller asks the namespace anything, so reading a name cannot happen with the
/// scheduler's lock held while it allocates the `String` it hands back. That is
/// the same shape as `current_fds` above, and for the same reason.
#[cfg(target_os = "none")]
pub fn current_uts() -> Arc<crate::uts::Uts> {
    with_table(|t| Arc::clone(&t.task(t.cur()).uts))
}

/// Whether the running task's UTS namespace answers `uname`'s
/// `release`/`version` with §10.5's private disk-counter protocol.
///
/// One read per caller, lock held only to clone an `Arc`, exactly like
/// [`current_uts`] - and the same reason: the caller may format strings after
/// this returns, which allocates, which must not happen under the table lock.
/// The network namespace the running task resolves through, or `None` for the
/// machine's own.
///
/// A plain number, not the object: `net` names `sched` (it wakes the tasks parked
/// on a socket), so `sched` returning a `net` type would make the dependency
/// mutual - and `net` is the layer that resolves this number to a stack, which is
/// the only place the stack needs to exist.
#[cfg(target_os = "none")]
pub fn current_net_ns() -> Option<u64> {
    with_table(|t| t.task(t.cur()).net_ns)
}

/// The IPC namespace the running task's `ipcs` objects live in, or `None` for
/// the machine's own - the key the four tables use.
///
/// A number rather than an object, `net`'s reason exactly: the four tables live
/// in `sched`, `mm` and `vfs`, and none of them may be named from a namespace
/// object here. Read through the machine's own number so that a task that
/// `setns`ed *into* the machine's namespace keys the same table space as one
/// that never unshared: `Some(machine_ipc_id())` and `None` are one namespace,
/// and a table that treated them as two would lose every object at a `setns`
/// back into it (`net` normalises its registry the same way).
#[cfg(target_os = "none")]
pub fn current_ipc_ns() -> Option<u64> {
    with_table(|t| {
        t.task(t.cur())
            .ipc_ns
            .as_ref()
            .map(|ns| ns.id())
            // A descriptor can name the *machine's* namespace, and joining it
            // must key the machine's tables rather than a space of its own -
            // `net`'s registry normalises the same way, and a table that missed
            // it would lose every object on a `setns` back into it.
            .filter(|id| *id != crate::vfs::ns::machine_ipc_id())
    })
}

/// Whether the running task has set `PR_SET_NO_NEW_PRIVS`: the one-way promise
/// `execve` and the seccomp door both read.
#[cfg(target_os = "none")]
pub fn current_no_new_privs() -> bool {
    with_table(|t| t.task(t.cur()).no_new_privs)
}

/// Set it. There is no clear: measured, `prctl(PR_SET_NO_NEW_PRIVS, 0)` is
/// `EINVAL`, and the flag outlives the image that set it.
#[cfg(target_os = "none")]
pub fn set_no_new_privs() {
    with_table(|t| {
        let me = t.cur();
        t.task_mut(me).no_new_privs = true;
    });
}

/// Whether the running process is a **child subreaper** - read off the group
/// leader, because the flag is the process's and `prctl` may be called from any
/// thread of it.
#[cfg(target_os = "none")]
pub fn current_child_subreaper() -> bool {
    with_table(|t| t.task(t.task(t.cur()).tgid).subreaper)
}

/// Store it on the group leader for the same reason.
#[cfg(target_os = "none")]
pub fn set_child_subreaper(on: bool) {
    with_table(|t| {
        let leader = t.task(t.cur()).tgid;
        t.task_mut(leader).subreaper = on;
    });
}

/// The running task's `PR_SET_PDEATHSIG` value, or 0 for none.
#[cfg(target_os = "none")]
pub fn current_pdeathsig() -> u32 {
    with_table(|t| t.task(t.cur()).pdeathsig)
}

/// Store it. The value has already been range-checked by the caller
/// (`prctl`'s `valid_signal`), and the exit path is what reads it.
#[cfg(target_os = "none")]
pub fn set_pdeathsig(sig: u32) {
    with_table(|t| {
        let me = t.cur();
        t.task_mut(me).pdeathsig = sig;
    });
}

/// Move the running task into an IPC namespace: `unshare(CLONE_NEWIPC)` and
/// `setns` on `/proc/<pid>/ns/ipc` both land here. Unlike `NET` there is nothing
/// to move *with* the task - the objects it could already name are looked up in
/// the table of the namespace it is in now, so an id from the old one answers
/// `EINVAL` (measured, §6.16).
#[cfg(target_os = "none")]
pub fn set_ipc_ns(ns: Option<alloc::sync::Arc<crate::vfs::ns::IpcNs>>) {
    with_table(|t| {
        let me = t.cur();
        t.task_mut(me).ipc_ns = ns;
    });
}

/// Move the running task into a fresh IPC namespace, made on the spot: Linux's
/// `unshare(CLONE_NEWIPC)`, measured to leave every object of the namespace it
/// came from behind.
///
/// The live ceiling's place was taken by `handle_unshare` before any namespace
/// kind moved, so this cannot refuse and the caller's word is applied whole;
/// the place comes back with the object's last reference.
#[cfg(target_os = "none")]
pub fn unshare_ipc_reserved() {
    let ns = crate::vfs::ns::IpcNs::fresh_reserved(current_user_ns());
    set_ipc_ns(Some(ns));
}

/// Move the running task into a cgroup namespace: the view-root becomes the
/// group the caller is in, and `/proc/<pid>/cgroup` renders the path from
/// there as `/`. Linux's `unshare(CLONE_NEWCGROUP)` - a fresh namespace each
/// call, with its own number even when the root is the one the task came from
/// (`docs/notes/probes/probe_cgroup_ns_identity.c`).
#[cfg(target_os = "none")]
pub fn unshare_cgroup() {
    let (root, owner) = with_table(|t| {
        let me = t.cur();
        (
            crate::vfs::cgroupfs::ns_root(me.0),
            alloc::sync::Arc::clone(&t.task(me).user_ns),
        )
    });
    let fresh = crate::vfs::ns::CgroupNs::fresh(root, owner);
    with_table(|t| {
        t.task_mut(t.cur()).cgroup_ns = Some(fresh);
    });
}

/// The running task's cgroup view-root, when it is inside a cgroup
/// namespace: what `/proc/<pid>/cgroup` renders its path against and what a
/// `setns` descriptor records. `None` is the machine's own view.
#[cfg(target_os = "none")]
pub fn current_cgroup_root() -> Option<alloc::sync::Arc<str>> {
    with_table(|t| {
        t.task(t.cur())
            .cgroup_ns
            .as_ref()
            .map(|ns| alloc::sync::Arc::clone(ns.root()))
    })
}

/// Join a cgroup namespace a descriptor named: the caller moves into *that*
/// namespace - the object, so the number is the one every other task in it
/// reads - and nothing else about the task changes. The tree underneath is
/// still the machine's, and every membership write it makes reaches the real
/// files.
#[cfg(target_os = "none")]
pub fn setns_cgroup(ns: alloc::sync::Arc<crate::vfs::ns::CgroupNs>) {
    with_table(|t| {
        t.task_mut(t.cur()).cgroup_ns = Some(ns);
    });
}

/// The cgroup view-root a *named* task carries - `/proc/<pid>/cgroup`'s
/// rendering root, and `None` for a task that is not in the table (whose
/// answer the caller makes the machine's own).
#[cfg(target_os = "none")]
pub fn task_cgroup_root_for(id: TaskId) -> Option<alloc::sync::Arc<str>> {
    with_table(|t| {
        t.task(id)
            .cgroup_ns
            .as_ref()
            .map(|ns| alloc::sync::Arc::clone(ns.root()))
    })
}

/// Move the running task into a network namespace: the `clone(CLONE_NEWNET)`
/// child's own assignment (the stack itself is `net`'s, minted before this is
/// called, because the scheduler may not name that layer).
#[cfg(target_os = "none")]
pub fn set_net_ns(ns: Option<u64>) {
    with_table(|t| {
        let me = t.cur();
        t.task_mut(me).net_ns = ns;
    });
}

#[cfg(target_os = "none")]
pub fn current_diskstat() -> bool {
    with_table(|t| t.task(t.cur()).uts.diskstat())
}

/// Arm §10.5's disk-counter protocol on the boot task's UTS namespace.
///
/// Called once, by the boot flow, before pid 1 exists — and it lands on the
/// *init namespace*, which every later task inherits by reference, so one call
/// arms the machine. A task that unshares its UTS namespace copies the flag
/// with the names: the payload is rendered from the live counters at read
/// time, so a private namespace inside an armed boot still reads real numbers.
///
/// The arming goes through `uts::arm_init`, not through the task table: the
/// boot flow runs this before `sched::init()` adopts the boot task, when there
/// is no table entry for `t.cur()` to name yet (the boot task is adopted
/// into slot 0 only there), and `Table::task` panics on an absent slot. The
/// init namespace is what every later task is created with (`create_at` hands
/// each new task `uts::init()`), so arming it before any task exists reaches
/// every task afterwards — which is the same inheritance the doc above
/// describes, just taken from the namespace rather than from a table row.
#[cfg(target_os = "none")]
pub fn arm_diskstat_boot_namespace() {
    crate::uts::arm_init();
}

/// Give the running task a namespace of its own: `unshare(CLONE_NEWUTS)`.
///
/// The new namespace is a **copy** of the old one - Linux's `copy_utsname`,
/// reached from `create_new_namespaces` - so the caller keeps reporting the names
/// it was already reporting and can now change them without the namespace it came
/// from following. The second half is the whole feature: a caller handed an
/// *empty* namespace would have its own `uname` change under it at the instant of
/// the call, which is not what a program asking for its own namespace is asking
/// for, and would make the call a way to lose state rather than to isolate it.
///
/// Only the calling task moves. A thread of the same process is deliberately left
/// pointing at the old namespace, which is the same thing Linux's per-task
/// `nsproxy` means - `unshare` splits the *caller* from its process, and a thread
/// that wanted to drag its siblings along would have to say so.
#[cfg(target_os = "none")]
pub fn unshare_uts() {
    with_table(|t| {
        // The namespace is made by the caller, so it belongs to the user
        // namespace the caller is standing in *now* - which is the new one when
        // this is the second half of an `unshare(CLONE_NEWUSER|CLONE_NEWUTS)`,
        // because USER is served first (Linux's own order).
        let fresh = {
            let task = t.task(t.cur());
            let owner = Arc::clone(&task.user_ns);
            crate::vfs::ns::fresh_uts(&task.uts, owner)
        };
        t.task_mut(t.cur()).uts = fresh;
    });
}

/// The namespace one **named** task is in, for `/proc/<pid>/ns/<kind>`.
///
/// The twin of [`current_fs_context`] for a pid, and the reason this exists is
/// the whole reason that surface does: `/proc/<pid>/ns` is about *another*
/// process, so a reader has to be able to ask for a task it is not. `None` when
/// nothing answers to that pid (the directory checked a moment ago; this is the
/// same answer one instant later, which is what a name about live state means
/// here), and `None` for a task that has never unshared resolves to the
/// machine's own table and names - the namespace every process starts in.
pub fn ns_of(pid: usize, entry: crate::vfs::ns::Entry) -> Option<crate::vfs::ns::Namespace> {
    use crate::vfs::ns::Slot;
    with_table(|t| {
        let task = t.tasks.get(pid).and_then(|slot| slot.as_ref())?;
        // Linux's `exit_task_namespaces` drops the `nsproxy` at exit, so a
        // zombie's nsproxy kinds answer `ENOENT`; `user` and the task's **own**
        // `pid` survive because they live on the credentials and the pid. The
        // children slots do not: `pid_for_children` and `time_for_children` are
        // nsproxy fields too. Measured on a current host
        // (`docs/notes/probes/probe_zombie_ns.c`): a zombie read `user:[…]` and
        // `pid:[…]` back through `/proc/<pid>/ns/*`, and got `errno=2` from
        // `mnt`, `ipc`, `uts`, `net`, `cgroup`, `time`, `time_for_children` and
        // `pid_for_children`.
        if task.exited
            && !matches!(
                (entry.kind, entry.slot),
                (crate::vfs::ns::Kind::User, _) | (crate::vfs::ns::Kind::Pid, Slot::Own)
            )
        {
            return None;
        }
        Some(match (entry.kind, entry.slot) {
            // The namespace object, `None` rendered as the machine's own. The
            // number is the object's, so two tasks that unshared separately
            // compare as the two namespaces Linux made (`docs/notes/` §6.3's
            // rung note).
            (crate::vfs::ns::Kind::Cgroup, _) => crate::vfs::ns::Namespace::Cgroup(
                task.cgroup_ns
                    .clone()
                    .unwrap_or_else(crate::vfs::ns::machine_cgroup_ns),
            ),
            (crate::vfs::ns::Kind::Mount, _) => crate::vfs::ns::Namespace::Mount(
                task.fs_ns
                    .clone()
                    .unwrap_or_else(crate::vfs::mount::machine_table),
            ),
            (crate::vfs::ns::Kind::Uts, _) => crate::vfs::ns::Namespace::Uts(task.uts.clone()),
            // Linux's `pidns_get` answers the namespace the task *is in* - the
            // one its own number comes from - while a `setns` against this
            // descriptor moves the namespace its *children* go to. The
            // asymmetry is Linux's, and it is what makes `setns` on
            // `/proc/self/ns/pid` a no-op that still means "my children stay
            // where they are". `/proc/<pid>/ns/pid_for_children` is the other
            // slot and answers the other half with no asymmetry at all.
            (crate::vfs::ns::Kind::Pid, Slot::Own) => {
                crate::vfs::ns::Namespace::Pid(task.pid_ns.clone())
            }
            (crate::vfs::ns::Kind::Pid, Slot::ForChildren) => {
                crate::vfs::ns::Namespace::Pid(task.pid_ns_children.clone())
            }
            // A task in the machine's namespace holds no number of its own, so
            // the link names the machine's - minted in the identity layer, which
            // both this layer and `net` may name.
            (crate::vfs::ns::Kind::Net, _) => crate::vfs::ns::Namespace::Net(
                task.net_ns.unwrap_or_else(crate::vfs::ns::machine_net_id),
            ),
            // One slot, and the machine's number for a task that never unshared
            // - the same shape NET has just above.
            (crate::vfs::ns::Kind::Ipc, _) => crate::vfs::ns::Namespace::Ipc(task.ipc_ns.clone()),
            // Both slots, and here the two really do differ for a task that has
            // unshared: `time` is the namespace its own clocks come from and
            // `time_for_children` the one the next child will be born under,
            // which is the namespace `/proc/<pid>/timens_offsets` writes.
            (crate::vfs::ns::Kind::Time, Slot::Own) => {
                crate::vfs::ns::Namespace::Time(task.time_ns.clone())
            }
            (crate::vfs::ns::Kind::Time, Slot::ForChildren) => {
                crate::vfs::ns::Namespace::Time(task.time_ns_children.clone())
            }
            // One slot, because the kind has only one: `CLONE_NEWUSER` moves the
            // caller, so there is no `user_for_children` name and both spellings
            // - there is only one - answer the task's own namespace.
            (crate::vfs::ns::Kind::User, _) => {
                crate::vfs::ns::Namespace::User(task.user_ns.clone())
            }
        })
    })
}

/// Join a mount namespace: `setns(fd, CLONE_NEWNS)`'s scheduler half, and the
/// deliberate opposite of [`unshare_mnt`] - a join *adopts* the namespace the
/// descriptor holds rather than copying the caller's, so the caller and every
/// process already in that namespace see each other's mounts from here on
/// (Linux's `mntns_install`). Joining the namespace one is already in is
/// therefore a no-op that still succeeds, which is what `setns` on
/// `/proc/self/ns/mnt` is for everybody who has never unshared.
///
/// The caller's root moves with it, for the reason [`MountTable::ns_root`]
/// states. The caller's *cwd* does not: Linux re-resolves it by path inside the
/// new namespace, and a directory the new namespace cannot reach is left where
/// it is - the inode stays valid either way, and the re-resolution is named as
/// not modelled in `docs/notes/` rather than half-done here.
pub fn setns_mnt(table: Arc<crate::vfs::mount::MountTable>) {
    with_table(|t| {
        let me = t.cur();
        let root = table.ns_root();
        t.task_mut(me).fs_ns = Some(table);
        if let Some(root) = root {
            t.task(me).fs.set_root(root);
        }
    });
}

/// Join a UTS namespace: `setns(fd, CLONE_NEWUTS)`'s half. The names come with
/// the object, by reference - the caller now reads and renames the namespace
/// the descriptor named, and the one it left is untouched.
pub fn setns_uts(uts: Arc<crate::uts::Uts>) {
    with_table(|t| {
        let me = t.cur();
        t.task_mut(me).uts = uts;
    });
}

/// Give the running task's **children** a time namespace of their own:
/// `unshare(CLONE_NEWTIME)`.
///
/// The new namespace is **empty** - zero offsets - and the caller does not move
/// into it. Both halves are Linux's and both are measurable: `create_time_ns`
/// makes a fresh one rather than a copy, and it is `time_ns_for_children` that
/// the call replaces, so the caller's own `CLOCK_MONOTONIC` is untouched
/// whatever the offsets are set to afterwards. That is why the order a userland
/// caller has to use is *unshare, write the offsets, fork* - and why a test that
/// read the caller's own clock here would see nothing and prove nothing.
///
/// Only the calling task's children move, the rule [`unshare_uts`] states and
/// `unshare_pid` follows: `unshare` splits the caller, and a sibling that wanted
/// the same namespace would have to ask too.
#[cfg(target_os = "none")]
pub fn unshare_time() {
    with_table(|t| {
        let me = t.cur();
        let owner = Arc::clone(&t.task(me).user_ns);
        let fresh = crate::vfs::ns::fresh_time(owner);
        t.task_mut(me).time_ns_children = fresh;
    });
}

/// Join a time namespace a descriptor names: `setns(fd, CLONE_NEWTIME)`'s half.
///
/// The same slot `unshare` replaces - `nsset->nsproxy->time_ns_for_children` in
/// Linux's `timens_install`, which is a join rather than a copy and which does
/// **not** move the caller either. Measured: `setns` onto a namespace that
/// already has a process in it answers `0` (the freeze governs the offsets
/// file, not who may come in), and the caller's own clocks go on reading the
/// namespace it was in.
#[cfg(target_os = "none")]
pub fn setns_time(ns: Arc<crate::timens::TimeNs>) {
    with_table(|t| {
        let me = t.cur();
        t.task_mut(me).time_ns_children = ns;
    });
}

/// Move the running task into a user namespace of its own:
/// `unshare(CLONE_NEWUSER)`.
///
/// **The caller moves** - the shape `CLONE_NEWNET` has and the opposite of the
/// two for-children kinds - which is why this sets `user_ns` itself rather than a
/// children's slot. The namespace it lands in is **empty**, so the caller's own
/// ids have no inside name until it writes the map: measured, `getuid()` reads
/// `65534` between this call and the first `uid_map` write (§6.3).
///
/// **Making the namespace is the grant.** The caller holds the full capability
/// set the instant it is in the namespace it made, whatever it held before -
/// which is why this door asks for no capability of its own and why an
/// unprivileged caller can use it at all. The rule, its four measured doors
/// and what it deliberately does *not* touch are [`crate::cred::Credentials::on_enter_user_ns`]'s;
/// it is applied here, beside the move, so the two cannot drift apart.
#[cfg(target_os = "none")]
pub fn unshare_user() {
    with_table(|t| {
        let me = t.cur();
        let mm = Arc::clone(&t.task(me).mm);
        // The namespace being made belongs to the one the caller is standing in
        // *now*, which is the parent of the one it is about to move into: a
        // user namespace's owner is its parent, and that is the rung `setns`
        // into one is measured to ask about (`docs/notes/probes/probe_ns_owner.c`:
        // joining a child user namespace from the machine's own is served,
        // joining a *sibling* from inside one is `EPERM`).
        let parent = Arc::clone(&t.task(me).user_ns);
        let owner_uid = t.task(me).identity.euid;
        let fresh = crate::vfs::ns::fresh_user_ns(parent, owner_uid);
        t.task_mut(me).user_ns = fresh;
        mm.with_credentials(|c| c.on_enter_user_ns());
    });
}

/// Join a user namespace a descriptor names: `setns(fd, CLONE_NEWUSER)`'s half.
///
/// A join, not a copy, and it moves the caller like [`unshare_user`] does. The
/// one measured divergence from every other kind's `setns` is that joining the
/// namespace the caller is **already in** is refused `EINVAL` rather than being
/// the no-op `0` MNT's and TIME's are - which is why this answers a `Result`
/// where its siblings answer nothing.
///
/// The join is a grant as well as a move: entering the namespace hands the
/// caller the full set in it, measured the same as `unshare`'s
/// (`on_enter_user_ns`, probe-userns7.c scenario E - a caller holding only
/// `CAP_SYS_ADMIN`, the one the join needs, read the full set back afterwards).
#[cfg(target_os = "none")]
pub fn setns_user(ns: Arc<crate::userns::UserNs>) -> Result<(), isize> {
    with_table(|t| {
        let me = t.cur();
        if Arc::ptr_eq(&t.task(me).user_ns, &ns) {
            return Err(crate::err::EINVAL);
        }
        let mm = Arc::clone(&t.task(me).mm);
        t.task_mut(me).user_ns = ns;
        mm.with_credentials(|c| c.on_enter_user_ns());
        Ok(())
    })
}

/// The offsets the running task's own clocks are read through, as
/// `(monotonic, boottime)` nanoseconds. Zero on both for every task that never
/// entered a time namespace, which is every ordinary task on the machine.
///
/// Asked of the task's `time_ns` and not of its `time_ns_children`: this is the
/// namespace the caller is *in*, which is the one its `clock_gettime` reads, and
/// a task that unshared sees its own clocks unmoved precisely because those two
/// slots differ.
pub fn time_offsets() -> (i64, i64) {
    with_table(|t| t.task(t.cur()).time_ns.offset_nanos())
}

/// Charge one clock tick of CPU time to the running task's process group,
/// attributed user or system by the ring the timer interrupt took the core out
/// of. Called from the tick handler before it preempts, so the ticks land on the
/// task that was actually running. Two atomic increments - no allocation, no
/// sleep, bounded, as `AGENTS.md` rule 5 requires of interrupt context.
#[cfg(target_os = "none")]
pub fn charge_cpu(in_user: bool) {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    // Read `current` through the same `get(...).and_then(as_ref)` the panic
    // path uses, not `task()` - `task()` asserts a slot exists and the tick can
    // land while `current` names a slot that is momentarily empty. Nobody to
    // charge means the tick is simply not attributed; the machine is whole.
    with_table(|t| {
        let current = t.tasks.get(t.cur().0).and_then(|slot| slot.as_ref());
        if let Some(task) = current {
            // Two charges, one tick: the group's (what `RUSAGE_SELF` and
            // `times()` report) and the thread's (`RUSAGE_THREAD`). Linux keeps
            // both and they differ the moment a process has two threads, so the
            // pair below is the whole distinction - see `Task::cpu_user`.
            task.mm.charge_tick(in_user);
            let counter = if in_user {
                &task.cpu_user
            } else {
                &task.cpu_system
            };
            counter.fetch_add(1, Ordering::Relaxed);
        }
        // The machine's own counters: one tick in exactly one of the four CPU
        // columns (`sched::cpustat`, `/proc/stat`'s `cpu` line). A user-mode
        // tick of a task whose nice is above zero is the `nice` column, not
        // `user` - Linux's `account_user_time` split, from the nice this
        // scheduler already holds.
        //
        // "Nobody was running" is `current == SCHED_ID`, not "no current task":
        // the scheduler's own loop *is* the current task whenever it has nothing
        // to hand the CPU to (`hand_over` enters `SCHED_ID` and the picker runs
        // there), so a slot test alone would charge every idle tick to the
        // scheduler and `/proc/stat`'s idle column would stay zero on a sleeping
        // machine - which is the reading the pin caught on its first boot.
        let running = !super::is_scheduler(t.cur());
        let niced = in_user && current.is_some_and(|task| task.nice > 0);
        // An idle tick on a core that owns an **uninterruptible** waiter is
        // Linux's `iowait`: the block drivers park there, and the waiter's
        // `home_core` is the core whose idle time that park is charged to. The
        // predicate reads the task table (which the tick already holds) rather
        // than teaching the policy about task fields.
        //
        // The sleeper may already be **ready**: the block wait's poll deadline
        // is one tick, so on a slow device every tick ends the park and the
        // tick finds the task queued rather than asleep. `take_uninterruptible_wake`
        // is that interval's record, set where the wake happened (`wake` and
        // the scheduler turn's `advance_with`) and cleared when a real task
        // enters this core.
        let core = crate::hal::core_index() as usize % crate::percpu::MAX_CPUS;
        let woke = crate::sched::cpustat::take_uninterruptible_wake(core);
        let iowait = !running && {
            let sched = &t.sched;
            let tasks = &t.tasks;
            sched.uninterruptible_matching(|id| {
                tasks
                    .get(id.0)
                    .and_then(Option::as_ref)
                    .is_some_and(|task| task.home_core as usize % crate::percpu::MAX_CPUS == core)
            }) > 0
                || woke
        };
        crate::sched::cpustat::charge(in_user, running, niced, iowait);
        // The load average's sample, on Linux's own schedule: one tick in every
        // five seconds, not every tick. `active` is Linux's `nr_running +
        // nr_uninterruptible`: the ready queues, the one task that is running
        // (a picked task is in neither queue), and the sleepers whose wait
        // ignores signals - `t-blk-sleep`'s transfers park there, and Linux
        // counts a task in `D` as load. Measured on the host
        // (the p.c probe): the three figures move only at
        // 5-second boundaries, and four spinners lift the one-minute average
        // from 1.94 to 2.27 at the next one.
        //
        // Only the boot processor's tick counts: `sample_tick` counts *calls*,
        // and every core now takes a periodic tick of its own, so four cores
        // sampling would resample four times per five seconds. `TICKS` is the
        // machine's one clock and only core 0 moves it (`timer::tick`), so
        // gating here makes the interval the machine's, not the fleet's.
        if crate::hal::core_index() == 0 && crate::sched::loadavg::sample_tick(crate::hal::TICK_HZ)
        {
            // The same identity `cpustat::charge` uses: the scheduler's loop is
            // not a runnable task, and counting it would floor an idle machine's
            // load at about 0.9 instead of letting it decay to zero.
            let active =
                t.sched.ready_count() + t.sched.uninterruptible_count() + t.running_count();
            crate::sched::loadavg::AVENRUN.update(active as u64);
        }
    });
}

/// How many tasks could run right now: the ready queues plus every task a core
/// is holding.
///
/// This is `/proc/loadavg`'s fourth field's numerator - Linux's `nr_running`,
/// which a shell reads as "how many jobs are waiting" - and deliberately not
/// the number the load average itself samples, which also counts the sleepers
/// in an uninterruptible wait (`charge_cpu` adds them). The two numbers differ
/// exactly while a transfer is in flight, and measured on the host
/// (the p.c probe) the field changes between every pair of reads
/// while the averages change once per five seconds.
#[cfg(target_os = "none")]
pub fn runnable_count() -> usize {
    with_table(|t| t.sched.ready_count() + t.running_count())
}

/// How many tasks are in an **uninterruptible** wait right now: Linux's
/// `nr_uninterruptible`, which `procs_blocked` counts and which the load
/// average folds into `active` alongside the runnable ones.
///
/// The wait that lands here is the one a signal may not interrupt - the block
/// transfer's and the ext4 claim's (`sched::policy::Sleeper::uninterruptible`,
/// `§6.98`) - so a task counted here is blocked on the device, not on
/// userland's own choice.
#[cfg(target_os = "none")]
pub fn blocked_count() -> usize {
    with_table(|t| t.sched.uninterruptible_count())
}

/// The running **thread**'s CPU time in internal clock ticks, `(user,
/// system)` - what `getrusage(RUSAGE_THREAD)` reports.
///
/// Distinct from [`current_cpu_ticks`], which is the group's: a process with two
/// threads where one spins has a growing `RUSAGE_SELF` and an unchanged
/// `RUSAGE_THREAD` in the idle thread (measured on Linux 7.2.14,
/// the b.c probe: 0.033 s -> 0.046 s against 0.031 s -> 0.031 s).
/// `(0, 0)` before the scheduler runs or if `current` names no live task.
#[cfg(target_os = "none")]
pub fn current_thread_cpu_ticks() -> (u64, u64) {
    with_table(
        |t| match t.tasks.get(t.cur().0).and_then(|slot| slot.as_ref()) {
            Some(task) => (
                task.cpu_user.load(Ordering::Relaxed),
                task.cpu_system.load(Ordering::Relaxed),
            ),
            None => (0, 0),
        },
    )
}

/// The running process's context switches, `(voluntary, involuntary, child
/// voluntary, child involuntary)` - what `getrusage(RUSAGE_SELF)` and
/// `RUSAGE_CHILDREN` report as `ru_nvcsw`/`ru_nivcsw`.
///
/// The group's, not the thread's, for the same reason the CPU pair is: a
/// worker that sleeps moves the process's count (measured on Linux 7.2.14,
/// the threadsw.c probe: a hundred sleeps in a joined thread moved
/// `RUSAGE_SELF` 0/0 -> 101/1 while that thread's own `RUSAGE_THREAD` read
/// 100/0). `(0, 0, 0, 0)` before the scheduler runs.
#[cfg(target_os = "none")]
pub fn current_switches() -> (u64, u64, u64, u64) {
    with_table(
        |t| match t.tasks.get(t.cur().0).and_then(|slot| slot.as_ref()) {
            Some(task) => task.mm.switches_all(),
            None => (0, 0, 0, 0),
        },
    )
}

/// A task's group switches by id, own-plus-children - the live-task shape of
/// [`current_switches`], for the two `wait` event classes reported while the
/// child is still in the table (a stop and a resume). `None` when the slot is
/// gone, which a caller reads as the zero a cleared record carries.
#[cfg(target_os = "none")]
pub fn switches_of(id: TaskId) -> Option<(u64, u64)> {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(|slot| slot.as_ref())
            .map(|task| task.mm.switches_both())
    })
}

/// The running **thread**'s own context switches, `(voluntary, involuntary)` -
/// what `getrusage(RUSAGE_THREAD)` reports. Distinct from
/// [`current_switches`], which is the group's.
#[cfg(target_os = "none")]
pub fn current_thread_switches() -> (u64, u64) {
    with_table(
        |t| match t.tasks.get(t.cur().0).and_then(|slot| slot.as_ref()) {
            Some(task) => (
                task.nvcsw.load(Ordering::Relaxed),
                task.nivcsw.load(Ordering::Relaxed),
            ),
            None => (0, 0),
        },
    )
}

/// Charge one completed I/O call to the running thread and its group.
///
/// Called from the seven doors that move bytes - `read`, `write`, `readv`,
/// `writev`, `pread64`, `pwrite64` and the vectored-at-position pair - at the
/// point where the answer is known, which is what makes the counters mean what
/// Linux's mean. `chars` is the **return value**: zero for a refusal, the count
/// for a transfer. `calls` is always one, because Linux counts a call whether or
/// not it moved anything - measured (the charge3.c probe): a
/// `read` that answered `EISDIR` or `EFAULT` still moved `syscr`, while one that
/// answered `EBADF` did not (it never got past the descriptor).
///
/// `reading` picks which pair of counters moves; the other pair is untouched, so
/// a read can never land in `wchar`.
#[cfg(target_os = "none")]
pub fn charge_io(reading: bool, chars: u64) {
    with_table(|t| {
        let current = t.tasks.get(t.cur().0).and_then(|slot| slot.as_ref());
        if let Some(task) = current {
            // Two books, one call: the group's (`/proc/<pid>/io`) and the
            // thread's (`/proc/<pid>/task/<tid>/io`), for `charge_cpu`'s reason.
            task.mm.charge_io(reading, chars);
            let (chars_counter, calls_counter) = if reading {
                (&task.rchar, &task.syscr)
            } else {
                (&task.wchar, &task.syscw)
            };
            chars_counter.fetch_add(chars, Ordering::Relaxed);
            calls_counter.fetch_add(1, Ordering::Relaxed);
        }
    });
}

/// The running process's `(rchar, wchar, syscr, syscw)` - `/proc/<pid>/io`'s
/// first four lines, the group's totals.
#[cfg(target_os = "none")]
pub fn current_io() -> (u64, u64, u64, u64) {
    with_table(
        |t| match t.tasks.get(t.cur().0).and_then(|slot| slot.as_ref()) {
            Some(task) => task.mm.io_all(),
            None => (0, 0, 0, 0),
        },
    )
}

/// The running **thread**'s own `(rchar, wchar, syscr, syscw)` -
/// `/proc/<pid>/task/<tid>/io`. Distinct from [`current_io`], which is the
/// group's, and the difference is what a process with two threads shows.
#[cfg(target_os = "none")]
pub fn current_thread_io() -> (u64, u64, u64, u64) {
    with_table(
        |t| match t.tasks.get(t.cur().0).and_then(|slot| slot.as_ref()) {
            Some(task) => (
                task.rchar.load(Ordering::Relaxed),
                task.wchar.load(Ordering::Relaxed),
                task.syscr.load(Ordering::Relaxed),
                task.syscw.load(Ordering::Relaxed),
            ),
            None => (0, 0, 0, 0),
        },
    )
}

/// A task's own `(rchar, wchar, syscr, syscw)` by id - the per-thread reading
/// for a target that is not the caller, which is what
/// `/proc/<pid>/task/<tid>/io` needs. `None` when the slot is gone.
#[cfg(target_os = "none")]
pub fn io_of(id: TaskId) -> Option<(u64, u64, u64, u64)> {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(|slot| slot.as_ref())
            .map(|task| {
                (
                    task.rchar.load(Ordering::Relaxed),
                    task.wchar.load(Ordering::Relaxed),
                    task.syscr.load(Ordering::Relaxed),
                    task.syscw.load(Ordering::Relaxed),
                )
            })
    })
}

/// A task's **group's** `(rchar, wchar, syscr, syscw)` by any member's id - what
/// `/proc/<pid>/io` prints. `None` when the slot is gone.
///
/// The group book, not the task's: `/proc/<pid>/io` is the process's totals even
/// when the pid names a thread, and `/proc/<pid>/task/<tid>/io` is the thread's.
#[cfg(target_os = "none")]
pub fn io_of_group(id: TaskId) -> Option<(u64, u64, u64, u64)> {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(|slot| slot.as_ref())
            .map(|task| task.mm.io_all())
    })
}

/// The running process's minor faults as `getrusage` splits them:
/// `(group own, group children, this thread own)`.
///
/// Three numbers because Linux keeps three: `RUSAGE_SELF` reads the group's
/// own count, `RUSAGE_CHILDREN` the total the reap folded in, and
/// `RUSAGE_THREAD` this thread's own - measured as one book with `/proc`'s
/// fields 10 and 11 (the o.c probe: `5227`/`4281`/`4557` from
/// the three `who` values a moment apart, and `statflags/r.c` for the thread
/// half). `(0, 0, 0)` before the scheduler runs or if `current` names no live
/// task.
#[cfg(target_os = "none")]
pub fn current_faults() -> (u64, u64, u64) {
    with_table(
        |t| match t.tasks.get(t.cur().0).and_then(|slot| slot.as_ref()) {
            Some(task) => (
                task.mm.minor_faults_own(),
                task.mm
                    .minor_faults_both()
                    .saturating_sub(task.mm.minor_faults_own()),
                task.minflt.load(Ordering::Relaxed),
            ),
            None => (0, 0, 0),
        },
    )
}

/// This group's own **major** faults by id - `RUSAGE_SELF`'s `ru_majflt` and
/// `/proc/<pid>/stat`'s field 12, the other half of the minor book
/// [`current_faults`] reads.
///
/// Two books because the fact that separates them is only known where the page
/// came from: `finish_adopt` charges from the [`crate::mm::vma::Fill`] the
/// mapped object answered (`docs/BUGS.md` BUG-005).
#[cfg(target_os = "none")]
pub fn major_faults_of(id: TaskId) -> Option<u64> {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(|slot| slot.as_ref())
            .map(|task| task.mm.major_faults_own())
    })
}

/// This group's own **plus its reaped children's** major faults by id -
/// `cmajflt` is the difference, the same shape [`current_faults`] answers for
/// the minor book.
#[cfg(target_os = "none")]
pub fn major_faults_both_of(id: TaskId) -> Option<u64> {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(|slot| slot.as_ref())
            .map(|task| task.mm.major_faults_both())
    })
}

/// A live task's own-plus-children minor faults by id - the [`switches_of`]
/// shape, for the two `wait` event classes reported while the child is still
/// in the table (a stop and a resume). `None` when the slot is gone, which a
/// caller reads as the zero a cleared record carries.
#[cfg(target_os = "none")]
pub fn minflt_of(id: TaskId) -> Option<u64> {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(|slot| slot.as_ref())
            .map(|task| task.mm.minor_faults_both())
    })
}

/// The running process's resident-set peak in KB, `(own, reaped-children)`.
/// `getrusage(RUSAGE_SELF)` and `RUSAGE_THREAD` both read the first: Linux
/// keeps the peak on the process's shared signal struct, so a thread has no
/// separate high water (the q.c probe reads SELF == THREAD);
/// `RUSAGE_CHILDREN` reads the second, the MAX of the children this process
/// has waited for (the u.c probe). `(0, 0)` before the scheduler
/// runs. This is `ru_maxrss` - the field `write_rusage` left as one of its
/// twelve unmeasured longs until §6.113 gave the kernel a high-water record.
#[cfg(target_os = "none")]
pub fn current_maxrss() -> (u64, u64) {
    with_table(
        |t| match t.tasks.get(t.cur().0).and_then(|slot| slot.as_ref()) {
            Some(task) => task.mm.maxrss_all(),
            None => (0, 0),
        },
    )
}

/// A live task's `RUSAGE_BOTH` peak by id - the [`switches_of`] shape for the
/// two `wait` event classes reported while the child is still in the table (a
/// stop and a resume). `None` when the slot is gone; a caller reads that as the
/// zero a cleared record carries. A death carries its own peak on the record,
/// because the slot may be gone by the time `wait` reads it.
#[cfg(target_os = "none")]
pub fn maxrss_of(id: TaskId) -> Option<u64> {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(|slot| slot.as_ref())
            .map(|task| task.mm.maxrss_both())
    })
}

/// The running process's CPU time in internal clock ticks, `(user, system)`.
/// `times()` and `getrusage(RUSAGE_SELF)` read it and convert to their own
/// units; there is no per-thread split because there are no threads here, and a
/// group's `Mm` is where the whole process's ticks gather. `(0, 0)` before the
/// scheduler runs or if `current` names no live task.
#[cfg(target_os = "none")]
pub fn current_cpu_ticks() -> (u64, u64, u64, u64) {
    with_table(
        |t| match t.tasks.get(t.cur().0).and_then(|slot| slot.as_ref()) {
            Some(task) => task.mm.cpu_all(),
            None => (0, 0, 0, 0),
        },
    )
}

/// The group ids the running task holds - real, effective and saved.
///
/// Linux asks this as "is the file's group one of the caller's?", and this
/// kernel keeps no supplementary groups, so the three words are the whole of
/// the answer.
pub fn current_groups() -> [u32; 3] {
    let id = current_identity();
    [id.rgid, id.egid, id.sgid]
}

/// `setsid`'s kernel half beyond the group move: the caller becomes the
/// leader of its own session and loses the controlling terminal, which
/// belongs to the session it just left. The getty that calls this re-acquires
/// a terminal with `TIOCSCTTY` immediately after; everything else that
/// `setsid`s meant to leave its terminal behind anyway.
/// The effective user and group of the running process - the ids a file it
/// creates belongs to.
///
/// A *filesystem* asks, because that is where a new node is stamped and there
/// is no way to stamp it later without walking the tree: the creator's
/// identity is not a property of the name, it is a property of the moment.
/// The effective ids are the ones Linux uses, not the real ones.
pub fn current_owner() -> (u32, u32) {
    let id = current_identity();
    (id.euid, id.egid)
}

/// The pair a **filesystem** asks: `fsuid`/`fsgid`, which `setfsuid(2)` moves
/// without moving the effective ids. Measured on a current host
/// (the probe_fsuid.c probe, Linux 7.2.11): a root caller that sets
/// `fsuid=65534` is refused `EACCES` on a `0600` root file, and allowed again
/// after `setfsuid(0)`, while its `euid` never moved. `current_owner` stays the
/// effective pair: Linux's `ipcperms` and the capability questions read that
/// one, and only file access reads this one.
pub fn current_fs_owner() -> (u32, u32) {
    let id = current_identity();
    (id.fsuid, id.fsgid)
}

/// The *real* ids of the running task, which is the pair `access(2)` asks
/// about rather than the effective one above. The distinction is the whole
/// point of the call: a setuid program asking whether the user who invoked
/// it could open a file must not be answered with its own raised
/// privileges.
pub fn current_real_owner() -> (u32, u32) {
    let id = current_identity();
    (id.ruid, id.rgid)
}

/// Whether the running task is superuser, by its real id - the test Linux
/// substitutes for `CAP_SYS_ADMIN` on a kernel without namespaces, which is what
/// the console's ioctls ask when a caller is not the terminal's own foreground
/// session. Real rather than effective because that is the id `tty_ioctl`'s
/// checks read (`uid_eq(tty_audit_uid(...))` aside, the console has never been a
/// place where a setuid bit bought you someone else's screen).
pub fn current_is_root() -> bool {
    current_identity().ruid == 0
}

pub fn become_session_leader() {
    with_table(|t| {
        let id = t.cur();
        let task = t.task_mut(id);
        task.session = id;
        task.ctty = None;
    });
}

/// The session id of the session whose controlling terminal is `dev_id`, or
/// `None` when no task holds that terminal - what `TIOCGSID` reports, and what
/// `tcgetsid` is.
///
/// A job-control shell asks this before it decides whether the terminal is
/// *its* terminal to claim: the session leader that owns the line is the one
/// that may take it, and a shell that cannot find out has to assume it may
/// not. The answer is the leader's id, which is the session id everywhere in
/// the ABI.
pub fn session_of_tty(dev_id: (u32, u32)) -> Option<usize> {
    with_table(|t| {
        t.tasks
            .iter()
            .flatten()
            .find(|task| !task.exited && task.ctty == Some(dev_id))
            .map(|task| task.session.0)
    })
}

/// Everyone in a process group, for a signal that has to reach all of them at
/// once - which is what makes Ctrl-C stop a whole pipeline rather than one
/// program of it.
pub fn group_members(pgid: TaskId) -> alloc::vec::Vec<TaskId> {
    with_table(|t| {
        t.tasks
            .iter()
            .enumerate()
            .filter(|(_, slot)| {
                slot.as_ref()
                    .is_some_and(|task| task.pgid == pgid && !task.exited)
            })
            .map(|(slot, _)| TaskId(slot))
            .collect()
    })
}

/// The **one task per thread group** a signal aimed at a process group is
/// delivered to: the leader when it is alive, and otherwise a live worker.
///
/// A process group's members are threads, but a signal sent to the group is
/// Linux's `group_send_sig_info`, which puts **one** copy in the thread
/// group's shared pending set - so a two-thread process runs its handler
/// once, not once per thread. Measured on a current host inside a fresh pid
/// namespace before this walk was written (`docs/notes/probes/probe_kill_pgrp.c`,
/// Linux 7.2.11): `kill(-pgrp, SIGUSR1)` at a two-thread process is exactly
/// one handler run.
///
/// The leader is preferred because that is where a process's own record lives
/// (`/proc/<pid>` names it); the fallback exists because a leader may already
/// have exited under a live worker and the process is still there to signal
/// (`docs/notes/` §15.86).
fn group_signal_targets(pgid: TaskId) -> alloc::vec::Vec<TaskId> {
    with_table(|t| {
        let mut chosen: alloc::collections::BTreeMap<usize, TaskId> =
            alloc::collections::BTreeMap::new();
        for (slot, entry) in t.tasks.iter().enumerate() {
            let Some(task) = entry.as_ref() else {
                continue;
            };
            if task.pgid != pgid || task.exited {
                continue;
            }
            let id = TaskId(slot);
            // The leader replaces whichever worker was seen first; a worker
            // never displaces a leader.
            match chosen.get(&task.tgid.0) {
                None => {
                    chosen.insert(task.tgid.0, id);
                }
                Some(_) if task.tgid == id => {
                    chosen.insert(task.tgid.0, id);
                }
                Some(_) => {}
            }
        }
        chosen.into_values().collect()
    })
}

/// Send `sig` to every **process** of a process group, one delivery each, to the
/// member of each that may take it. Answers whether it reached anyone, which is
/// what `kill` reports for a group.
///
/// A process group is a set of processes, not of threads: Linux's `kill_pgrp`
/// hands each process one copy on its thread group's shared pending set, where
/// `complete_signal` picks a thread that does not block it. This kernel's
/// pending set is per task, so the member is chosen per process here
/// ([`process_signal_target`]) - the shape the old `send_signal` fan-out got
/// wrong twice over: a thread that had blocked the signal kept the only copy,
/// and a parked sibling never saw it (`docs/notes/` §2.12).
pub fn send_signal_group(pgid: TaskId, sig: u8) -> bool {
    let mut delivered = false;
    for id in group_signal_targets(pgid) {
        delivered |= send_signal_process(thread_group_of(id).unwrap_or(id), sig);
    }
    delivered
}

/// What a *permission-checked* group send found.
///
/// The three answers are three errnos at the syscall door: a group with no
/// member at all is `ESRCH`, a group whose members are all outside the
/// caller's authority is `EPERM`, and a group with at least one member the
/// caller may signal is 0 - **even if** that member's own disposition
/// discards the signal, because Linux's `kill` reports delivery, not effect.
pub enum GroupSend {
    NoGroup,
    Refused,
    Delivered,
}

/// Whether the running caller may send `sig` to `target` - Linux's
/// `check_kill_permission`: `kill_ok_by_cred`, `CAP_KILL` in the **target's**
/// user namespace, and one door beside them for a continuation.
///
/// The uid half is [`crate::cred::kill_ok`] (the sender's real/effective id
/// against the target's real/saved id); the capability half is
/// [`crate::userns::Caller::capable_in`], asked of the namespace the target
/// stands in rather than the caller's own. Both halves were measured on a
/// current host before they were wired here (the probe_killperm.c probe:
/// uid 1000's `kill(1, 0)` is `EPERM`; `docs/notes/probes/probe_ns_owner.c`: a
/// capability is a fact about the object's namespace).
///
/// The third door is the **session**: a caller whose ids and capabilities both
/// refuse may still send `SIGCONT` to a process it shares a session with, and
/// nothing else. Measured on a current host with the shape the uid rule needs -
/// a 65534 child and its root parent (`docs/notes/probes/probe_sigcont_session.c`,
/// Linux 7.2.11): the same-session child reads `EPERM` for `kill(0)` and
/// `SIGUSR1` but `0` for `SIGCONT` through `kill`, `tgkill` and
/// `rt_sigqueueinfo`, while a `setsid` child reads `EPERM` for all four; a
/// caller the ids already allow reads `0` whatever the sessions are. So the
/// session is not a second authority, it is the one bypass `SIGCONT` has.
///
/// This is deliberately **not** inside [`send_signal`]: the kernel's own
/// raises - a timer, a child's death, a console handover - have no userspace
/// sender to judge and must keep working exactly as they did.
pub fn may_signal(sig: u8, target: TaskId) -> bool {
    with_table(|t| {
        let Some(target) = t.tasks.get(target.0).and_then(Option::as_ref) else {
            return false;
        };
        let caller = t.task(t.cur());
        if crate::cred::kill_ok(
            caller.identity.ruid,
            caller.identity.euid,
            target.identity.ruid,
            target.identity.suid,
        ) {
            return true;
        }
        let capable = crate::userns::Caller {
            ns: caller.user_ns.clone(),
            euid: caller.identity.euid,
            effective: caller.mm.credentials().effective,
        }
        .capable_in(&target.user_ns, crate::cred::CAP_KILL);
        capable || (sig == crate::sched::signal::SIGCONT && caller.session == target.session)
    })
}

/// [`send_signal_group`] behind [`may_signal`], member by member.
///
/// A group is not one authority: a group can hold a process the caller may
/// signal beside one it may not (the shell's own group after a `sudo`, say),
/// and Linux's `kill_pgrp` skips the latter rather than refusing the call. The
/// answer therefore has to carry whether *anyone* was permitted, which is why
/// it is not a `bool`.
pub fn send_signal_group_checked(pgid: TaskId, sig: u8) -> GroupSend {
    let members = group_signal_targets(pgid);
    if members.is_empty() {
        return GroupSend::NoGroup;
    }
    let mut permitted = false;
    for id in members {
        if may_signal(sig, id) {
            permitted = true;
            // The signal itself may be discarded by the target's disposition
            // or namespace init rule; that is still Linux's 0, not a refusal.
            // One copy per **process**, on the thread that may take it
            // (`process_signal_target`), not on the thread `group_signal_targets`
            // happened to name.
            let _ = send_signal_process(thread_group_of(id).unwrap_or(id), sig);
        }
    }
    if permitted {
        GroupSend::Delivered
    } else {
        GroupSend::Refused
    }
}

/// [`send_signal_group_checked`] carrying the caller's `siginfo_t` instead of
/// minting an `SI_USER` record per member.
///
/// `pidfd_send_signal`'s `PIDFD_SIGNAL_PROCESS_GROUP` is the one door that sends
/// a caller-authored record to a whole group, so the record must survive the
/// fan-out unchanged - one delivery of the caller's `si_code`/`si_value` per
/// **process**, not one record rewritten per member.
pub fn send_signal_group_info(
    pgid: TaskId,
    sig: u8,
    info: crate::sched::signal::SigInfo,
) -> GroupSend {
    let members = group_signal_targets(pgid);
    if members.is_empty() {
        return GroupSend::NoGroup;
    }
    let mut permitted = false;
    for id in members {
        if may_signal(sig, id) {
            permitted = true;
            // The record is the caller's and does not change per member; what
            // changes is which thread of each process receives it
            // (`process_signal_target`).
            let _ = send_signal_process_info(thread_group_of(id).unwrap_or(id), sig, info);
        }
    }
    if permitted {
        GroupSend::Delivered
    } else {
        GroupSend::Refused
    }
}

/// `kill(-1, sig)`: every **process** the caller may signal, one signal per
/// thread group, with the caller's own group and its namespace's init excepted.
///
/// Linux's `kill_something_info` loop, and every clause below was measured on
/// a current host inside a fresh user+pid namespace before it was written
/// (`docs/notes/probes/probe_kill_neg1.c`, Linux 7.2.11, the probe standing as pid 1
/// of its own namespace so nothing outside it could be touched):
///
/// * the set is **not** a process group: a sibling that made itself a group
///   leader of its own receives the signal (the old answer here was the
///   caller's own group, which is a different set entirely);
/// * a process is a candidate only where it has a number **in the caller's pid
///   namespace** and that number is above 1 - so a process in a nested
///   namespace is not named at all, and neither namespace's init is a target
///   (measured: the fresh namespace's pid 1 with no children answers `ESRCH`
///   even though it is inside its own namespace);
/// * the caller's **own thread group** is not a target either (measured: the
///   lone init's `kill(-1, SIGUSR1)` set no flag on itself);
/// * every other thread group is one delivery, not one per thread (the
///   two-thread shape `group_signal_targets` carries);
/// * a target outside the caller's authority is **counted and skipped**, not
///   an error: Linux never lets a member's `EPERM` decide the call, which
///   answers 0 as soon as one process was a candidate;
/// * with no candidate at all the answer is `ESRCH` (measured: `kill(-1, 0)`
///   is `ESRCH` for a lone caller).
///
/// Kernel tasks are not candidates: they have no userland to run a handler
/// and are not processes this ABI can name from `/proc` (Linux's loop over
/// `for_each_process` does include them, and only their count could tell).
pub fn send_signal_every_process(sig: u8) -> GroupSend {
    let targets: alloc::vec::Vec<TaskId> = with_table(|t| {
        let reader = t.task(t.cur()).pid_ns.clone();
        let me = t.task(t.cur()).tgid;
        let mut chosen: alloc::collections::BTreeMap<usize, TaskId> =
            alloc::collections::BTreeMap::new();
        for (slot, entry) in t.tasks.iter().enumerate() {
            let Some(task) = entry.as_ref() else {
                continue;
            };
            if !task.user || task.exited {
                continue;
            }
            let id = TaskId(slot);
            match chosen.get(&task.tgid.0) {
                None => {
                    chosen.insert(task.tgid.0, id);
                }
                Some(_) if task.tgid == id => {
                    chosen.insert(task.tgid.0, id);
                }
                Some(_) => {}
            }
        }
        chosen
            .into_iter()
            .filter_map(|(leader, target)| {
                // The caller's own process is outside the set.
                if TaskId(leader) == me {
                    return None;
                }
                // A number where the caller stands, above the namespace's own
                // init: `task_pid_vnr(p) > 1`.
                match reader.number_of(leader) {
                    Some(number) if number > 1 => Some(target),
                    _ => None,
                }
            })
            .collect()
    });
    if targets.is_empty() {
        return GroupSend::NoGroup;
    }
    // The *last* non-`EPERM` answer is Linux's return: every ordinarily-sent
    // signal leaves 0, and a target that raced its own exit leaves `ESRCH`.
    let mut answer = GroupSend::Delivered;
    for id in targets {
        if !may_signal(sig, id) {
            continue;
        }
        // One copy per process, on the thread of it that may take it - the
        // `target` here answered "which task represents this process", which is
        // a different question once a thread's mask is part of the answer
        // (`process_signal_target`, `docs/notes/` §2.12).
        if !send_signal_process(thread_group_of(id).unwrap_or(id), sig) {
            answer = GroupSend::NoGroup;
        }
    }
    answer
}

/// What a number written to a `kill`-family door names, resolved in the
/// caller's namespace.
///
/// Two answers, because Linux has two: a live thread the signal can be put on,
/// or a number that is still *owned* with nothing left to take anything - a
/// zombie process, or a group leader that exited under a group that still
/// exists. Both are successes to the sender and only "no such number" is
/// `ESRCH`; the difference is whether a copy is queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Named {
    /// A live thread, which is where the copy goes.
    Thread(TaskId),
    /// The number is owned but its thread has exited: nothing is delivered and
    /// the sender still hears success.
    Gone(TaskId),
}

impl Named {
    /// The slot the number resolved to, which is the one the permission
    /// question is asked about - a zombie's credentials are still its own.
    pub fn slot(self) -> TaskId {
        match self {
            Named::Thread(id) | Named::Gone(id) => id,
        }
    }
}

/// Resolve a number to the **process** it names, which is what `kill` signals.
///
/// A number in a `kill` names a process, and a process outlives the thread
/// that carries its number: Linux keeps a thread group's `struct pid` alive
/// while any of its threads is, so `kill(<pid>)` reaches the surviving worker
/// after the leader has exited (`group_send_sig_info` broadcasts to the whole
/// group). Measured on a current host before this walk was written
/// (`docs/notes/probes/probe_kill_leaderless.c`, Linux 7.2.11): a child whose leader
/// thread `pthread_exit`ed under a parked worker answers `kill(pid, 0)` **0**,
/// and a real signal to that number runs the *worker's* handler.
///
/// Resolving to the named slot instead answers `ESRCH` for that whole shape -
/// the leader has exited and [`send_signal_info`] refuses an exited target -
/// which is what this machine measured as `kill(6, 0) = -1 errno=3` where Linux
/// answers 0, and it is why a program that `kill`s its own leaderless group
/// could not be reaped (`docs/notes/` §6.77e).
///
/// A **worker's** number is different: it dies with the thread, so once that
/// thread has exited the number names nobody. Measured the same way
/// (`probe_kill_leaderless.c`): `kill(<dead worker's tid>, 0)` is `ESRCH` on
/// Linux even while the group is alive - whereas `kill(<dead leader's pid>, 0)`
/// is 0 - which is why the leader test below is on the slot itself.
pub fn named_process(number: u32) -> Option<Named> {
    let (slot, tgid, named_exited) = with_table(|t| {
        let slot = t.task(t.cur()).pid_ns.task_of(number)?;
        let task = t.tasks.get(slot)?.as_ref()?;
        Some((slot, task.tgid, task.exited))
    })?;
    // A number that names a worker names that thread: once it has exited there
    // is no process left behind its number, even if the group lives on.
    if named_exited && slot != tgid.0 {
        return None;
    }
    let members = process_members(tgid);
    // The leader when it is alive, because that is the task `/proc` and the
    // ABI's other numbers rest on; a worker after it, which is what Linux's
    // shared pending set does without choosing (`docs/notes/` §15.86).
    if let Some(leader) = members.iter().copied().find(|id| *id == tgid) {
        return Some(Named::Thread(leader));
    }
    match members.first().copied() {
        Some(worker) => Some(Named::Thread(worker)),
        // No live thread: the group is a zombie, and its number still names it.
        None => Some(Named::Gone(tgid)),
    }
}

/// Resolve a number to the **thread** it names, which is what `tkill` and
/// `tgkill` signal.
///
/// The difference from [`named_process`] is measured, not stylistic: a
/// `tkill` aimed at a dead leader answers 0 and delivers nothing, because a
/// leader's number *is* its group's number and outlives the thread, while the
/// same call aimed at a dead worker is `ESRCH` because that number died with
/// it. Both readings on a current host
/// (`docs/notes/probes/probe_kill_leaderless.c`, Linux 7.2.11): `tkill(<dead leader>,
/// 0)` = 0 with the worker's handler never running, `tkill(<dead worker>, 0)`
/// = -1 `ESRCH` whether that thread waits to be joined or has been.
pub fn named_thread(number: u32) -> Option<Named> {
    with_table(|t| {
        let slot = t.task(t.cur()).pid_ns.task_of(number)?;
        let task = t.tasks.get(slot)?.as_ref()?;
        if !task.exited {
            return Some(Named::Thread(TaskId(slot)));
        }
        // A leader's number is its group's number and stays owned while the
        // group does; a worker's number goes with the thread.
        (task.tgid.0 == slot).then_some(Named::Gone(TaskId(slot)))
    })
}

/// The group a slot belongs to, whatever state that slot is in: `tgkill`'s
/// second name is checked against this, and a zombie's group is still its own.
pub fn thread_group_of(id: TaskId) -> Option<TaskId> {
    with_table(|t| Some(t.tasks.get(id.0)?.as_ref()?.tgid))
}

/// The live tasks of one thread group: the process that a pid names.
pub fn process_members(tgid: TaskId) -> alloc::vec::Vec<TaskId> {
    with_table(|t| {
        t.tasks
            .iter()
            .enumerate()
            .filter(|(_, slot)| {
                slot.as_ref()
                    .is_some_and(|task| task.tgid == tgid && !task.exited)
            })
            .map(|(slot, _)| TaskId(slot))
            .collect()
    })
}

/// Whether `id` is still the task that was handed `generation` - the one
/// question every pidfd operation asks before it acts.
///
/// A pidfd (`crate::vfs::pidfd`) records a slot **and** the generation that
/// slot's tenant had when the descriptor was made; a reused slot has a new
/// generation, so the descriptor answers "gone" rather than signalling the
/// next tenant. A zombie is still the task: its slot is occupied and its
/// generation has not moved, which is why `pidfd_send_signal` answers 0 on one
/// and `ESRCH` only after the reap.
pub fn pidfd_still_names(id: TaskId, generation: u64) -> bool {
    with_table(|t| {
        t.tasks.get(id.0).is_some_and(Option::is_some) && t.generations[id.0] == generation
    })
}

/// The number `pidfd_open` records for the process `pid` names - `(slot,
/// generation)` - or `None` when no such *process* is there.
///
/// A pidfd names a thread group, not a thread: Linux answers `ENOENT` for a
/// non-leader tid (`docs/notes/` §15.86), and a leader that has already exited
/// is still the process's name while its group lives, which is why this asks
/// the slot's existence rather than its runnability. The generation is read in
/// the same borrow that finds the slot, so a reap handing the slot to the next
/// tenant cannot slip between "it is there" and "which tenant was it".
pub fn pidfd_identity(id: TaskId) -> Option<(TaskId, u64)> {
    with_table(|t| {
        let task = t.tasks.get(id.0).and_then(Option::as_ref)?;
        (task.tgid == id).then(|| (id, t.generations[id.0]))
    })
}

/// The generation the slot's current tenant carries, or `None` when nothing
/// is in it. Used by the pidfd door and by its tests; the generation itself is
/// meaningful only beside a task, because a free slot keeps the dead tenant's
/// number until somebody takes it.
pub fn pidfd_generation(id: TaskId) -> Option<u64> {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .map(|_| t.generations[id.0])
    })
}

/// Whether the task itself - not merely its group - is still runnable.
///
/// `PIDFD_SIGNAL_THREAD` names one thread, and a thread that has exited is not
/// there to take a signal even when its group lives on. Linux still answers 0
/// for the send (the leader's zombie is a valid target that will never read
/// it); what the flag decides is that the signal goes to *that* thread and not
/// to a worker (measured, `docs/notes/probes/probe_pidfd7.c`: flags=1 on a group whose
/// leader is a zombie answers 0, and the worker never sees it).
pub fn pidfd_task_alive(id: TaskId, generation: u64) -> bool {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .is_some_and(|task| !task.exited && t.generations[id.0] == generation)
    })
}

/// Whether a **process** pidfd still names a live thread group.
///
/// Linux's process pidfd becomes readable when the last thread leaves, not
/// when the leader does: a leader that exited while a worker lives is not the
/// process's death (`docs/notes/` §15.86). Measured on a current host
/// (`docs/notes/probes/probe_pidfd5.c`): the fd's poll is 0 while the worker lives and
/// `POLLIN` once it too is gone.
pub fn pidfd_group_alive(id: TaskId, generation: u64) -> bool {
    with_table(|t| {
        t.tasks.get(id.0).is_some_and(Option::is_some)
            && t.generations[id.0] == generation
            && super::trace::group_has_live_task(t, id)
    })
}

/// The descriptor table of the process a pidfd names, while that process is
/// still the tenant that descriptor was made for and has not exited.
///
/// `None` is Linux's `ESRCH` for `pidfd_getfd(2)`: a reaped slot, a slot now
/// held by another tenant, or a task that has already exited. Measured on a
/// current host (the probe_pidfd_getfd.c/probe_pidfd_getfd2.c probes, Linux 7.2.11): a
/// zombie's pidfd answers `ESRCH` - both while it waits to be reaped and after
/// the reap - and so does a leader that exited under a live worker, even though
/// the worker's descriptors are still the group's.
///
/// The table is handed out as an `Arc` so the caller can look a descriptor up
/// without holding the scheduler's table lock: a target that exits in between
/// closes its descriptions and the lookup answers `EBADF`, which is the same
/// race Linux runs (the task is pinned, its files are not).
pub fn pidfd_fd_table(id: TaskId, generation: u64) -> Option<Arc<crate::vfs::file::FdTable>> {
    with_table(|t| {
        let task = t.tasks.get(id.0).and_then(Option::as_ref)?;
        (!task.exited && t.generations[id.0] == generation).then(|| task.fds.clone())
    })
}

/// A live thread of the group a process pidfd names, the leader preferred.
///
/// This is where a signal aimed at the *process* lands: Linux queues it on the
/// group's shared pending set, so one thread handles it; this kernel has a
/// pending set per task, so it picks a live one. The leader is the choice when
/// it is alive because it is the task `kill(pid)` already names; a zombie
/// leader hands the signal to a worker, which is what Linux's shared set does
/// without choosing (`docs/notes/` §15.86).
pub fn pidfd_live_member(id: TaskId, generation: u64) -> Option<TaskId> {
    if !pidfd_still_names(id, generation) {
        return None;
    }
    let members = process_members(id);
    if members.contains(&id) {
        Some(id)
    } else {
        members.first().copied()
    }
}

/// Linux's `kill_pid(vc->vt_pid, sig, 1)`: hand `sig` to one *process* - the
/// thread of the group `tgid` leads that may take it
/// ([`process_signal_target`]) - and answer the question the console layer
/// actually acts on: whether that process still exists at all.
///
/// The answer matters more than the delivery. `VT_SETMODE`'s `VT_PROCESS` is a
/// promise made by a process, and Linux's `change_console` and `vt_acquire` send
/// its `relsig`/`acqsig` to the recorded pid precisely so that the death of that
/// process is *heard* - as `kill_pid` failing - at the next handover. That is
/// what lets a dead compositor's screen be taken back on the spot (`reset_vc`,
/// and the switch falls through as if the console had been `VT_AUTO`) instead of
/// stranding it behind a timer nobody living can answer. A sender that reported
/// only success would leave the console with no way to learn its promise has no
/// keeper left, and a promise aimed at a *terminal* rather than at the process
/// that made it is worse still: it kills whichever session happens to be in the
/// foreground when the signal goes out.
pub fn send_signal_process(tgid: TaskId, sig: u8) -> bool {
    let (pid, uid) = with_table(|t| {
        let cur = t.task(t.cur());
        // The sender's **number**, not its slot: `si_pid` is read by a handler
        // and compared against the `getpid()` that sent the signal, so a slot
        // here was right only while the two were the same integer. The number is
        // asked of the sender's own namespace - the one whose numbers the
        // receiver, being in the same chain, spells the sender with
        // (`docs/notes/` §6.121).
        let number = cur.pid_ns.number_of(cur.tgid.0);
        (
            number.map_or(cur.tgid.0 as i32, |n| n as i32),
            cur.identity.ruid as i32,
        )
    });
    send_signal_process_info(
        tgid,
        sig,
        crate::sched::signal::SigInfo::user(sig, pid, uid),
    ) != Sent::NoTask
}

/// The thread of `tgid` a **process-directed** signal is handed to: Linux's
/// `wants_signal`, asked of every live thread of the group.
///
/// A `kill`, a `kill(-pgid)`, a `kill(-1)`, an `rt_sigqueueinfo` and a
/// `pidfd_send_signal` all name a **process**, and Linux does not put a
/// process-directed signal on a thread that has blocked it: the copy waits on
/// the thread group's *shared* pending set, `complete_signal` walks the group
/// and the first thread whose mask lets the signal through takes it — and if
/// every thread blocks it, it stays on the shared set until one unblocks.
/// Measured on a current host (the probe_futex_signal.c probe, Linux
/// 7.2.11): a process whose leader blocks `SIGTERM` while its only worker
/// unblocks it and parks in `FUTEX_WAIT` has the handler run **on the worker**
/// (`handler ran=1 on tid 9`, the main thread being tid 2), and that worker's
/// futex call returns `-1`/`EINTR` — while a `tgkill` at the leader's tid,
/// which names a *thread*, runs nothing at all.
///
/// This kernel's pending set is **per task**, so the member Linux's shared set
/// would have found has to be chosen here. The choice is the one the itimer
/// path already makes for its process-directed expiry (`src/sched/runtime/`
/// `task.rs`'s `TimerNotify::Signal` arm): the leader when its mask allows it,
/// because the leader is the task the ABI's other numbers rest on; otherwise
/// the first live thread that may take it; and when every thread blocks it,
/// the leader again — not a refusal, because a blocked signal is *pending*, and
/// the leader is where a later `rt_sigprocmask` would have found it on Linux.
///
/// Handing the copy to one thread is also what makes a standard signal one
/// delivery: the group has one pending copy on Linux, and a fan-out to every
/// member would run a handler once per thread instead. Answers `None` only
/// when the group has no live thread at all.
pub fn process_signal_target(tgid: TaskId, sig: u8) -> Option<TaskId> {
    with_table(|t| {
        let bit = crate::sched::signal::bit(sig);
        let mut taker = None;
        let mut leader = None;
        let mut live = None;
        for (slot, entry) in t.tasks.iter().enumerate() {
            let Some(task) = entry.as_ref() else {
                continue;
            };
            if task.tgid != tgid || task.exited {
                continue;
            }
            let id = TaskId(slot);
            live.get_or_insert(id);
            if id == tgid {
                leader = Some(id);
            }
            if task.blocked & bit == 0 {
                if id == tgid {
                    return Some(id);
                }
                taker.get_or_insert(id);
            }
        }
        taker.or(leader).or(live)
    })
}

/// [`send_signal_process`] carrying the caller's `siginfo_t` instead of minting
/// an `SI_USER` record, so a process-directed `rt_sigqueueinfo` and a
/// `pidfd_send_signal` reach the member [`process_signal_target`] chose rather
/// than a number's slot.
pub fn send_signal_process_info(
    tgid: TaskId,
    sig: u8,
    info: crate::sched::signal::SigInfo,
) -> Sent {
    let Some(target) = process_signal_target(tgid, sig) else {
        return Sent::NoTask;
    };
    send_signal_info(target, sig, info)
}

/// `setpgid(pid, pgid)` — put a task into a process group, creating the group
/// when the caller names the task's own id.
///
/// Linux's rules, less the session half: the target has to exist, the group
/// has to exist or be the target itself, and the caller may only move itself
/// or one of its own children. The one that matters in practice is a shell
/// calling `setpgid(0, 0)` in a freshly forked child, which is what gives a
/// job a group of its own to be signalled through.
pub fn set_pgid(id: TaskId, pgid: TaskId) -> isize {
    with_table(|t| {
        let Some(target) = t.tasks.get(id.0).and_then(Option::as_ref) else {
            return crate::err::ESRCH;
        };
        let (parent, leader_of) = (target.parent, target.pgid);
        if pgid.0 >= MAX_TASKS {
            return crate::err::EPERM;
        }
        // A caller may move itself, or a child that has not yet exec'd - and
        // the second is the case a shell actually uses.
        if id != t.cur() && parent != Some(t.cur()) {
            return crate::err::ESRCH;
        }
        // A group leader cannot leave the group it leads: the group is named
        // after it, and there would be nothing left to name.
        if leader_of == id && id != pgid {
            return crate::err::EPERM;
        }
        // The group must already exist - either because this task is about to
        // become its leader, or because somebody is in it.
        let exists = pgid == id || t.tasks.iter().flatten().any(|task| task.pgid == pgid);
        if !exists {
            return crate::err::EPERM;
        }
        t.task_mut(id).pgid = pgid;
        0
    })
}

/// What `id` would do if `sig` arrived now. `None` when the task is gone.
pub fn signal_action(id: TaskId, sig: u8) -> Option<crate::sched::signal::Action> {
    with_table(|t| {
        t.tasks
            .get(id.0)?
            .as_ref()
            .map(|task| task.dispositions.get(sig))
    })
}

/// Record `sig`'s disposition for `id`. `false` when the task is gone or has
/// already exited - a disposition nobody will ever read is not worth storing.
pub fn set_signal_action(id: TaskId, sig: u8, action: crate::sched::signal::Action) -> bool {
    with_table(
        |t| match t.tasks.get_mut(id.0).and_then(|slot| slot.as_mut()) {
            Some(task) if !task.exited => {
                task.dispositions.set(sig, action);
                true
            }
            _ => false,
        },
    )
}

/// The alternate signal stack `id` installed, if any. `None` both for a
/// process that never asked for one and for a task that no longer exists -
/// neither has a stack to report.
pub fn signal_alt_stack(id: TaskId) -> Option<crate::sched::signal::AltStack> {
    with_table(|t| t.tasks.get(id.0)?.as_ref().and_then(|task| task.alt_stack))
}

/// Install (`Some`) or clear (`None`) `id`'s alternate signal stack. `false`
/// when the task is gone, which the syscall layer reports as `ESRCH`.
pub fn set_signal_alt_stack(id: TaskId, stack: Option<crate::sched::signal::AltStack>) -> bool {
    with_table(
        |t| match t.tasks.get_mut(id.0).and_then(|slot| slot.as_mut()) {
            Some(task) if !task.exited => {
                task.alt_stack = stack;
                true
            }
            _ => false,
        },
    )
}

/// Take one pending signal off the running task, skipping the ones it has
/// blocked: a blocked signal stays pending until it is unblocked, which is the
/// whole reason `rt_sigprocmask` exists.
///
/// Signals whose disposition is `SIG_IGN` are dropped here rather than
/// reported, since there is nothing anyone could do with them.
pub fn take_deliverable_signal() -> Option<u8> {
    with_table(|t| {
        let id = t.cur();
        let task = t.task_mut(id);
        let mut ready = task.signals & !task.blocked;
        while let Some(sig) = crate::sched::signal::take(&mut ready) {
            if task.dispositions.get(sig).is_ignore() {
                continue;
            }
            task.signals &= !crate::sched::signal::bit(sig);
            return Some(sig);
        }
        None
    })
}

/// Note that a `timer_create` expiry's record has just been handed to its
/// reader, which is the moment Linux's `it_overrun_last` moves: a delivered
/// record's count becomes what `timer_getoverrun` answers, and the live
/// accumulator starts again from zero for the next record.
///
/// Measured on 7.3.4 (the life2.c probe): a record delivered
/// with `si_overrun` 9 leaves `timer_getoverrun` answering 9, three further
/// unread expiries leave it at 9 (it does not track the accumulation), and the
/// next record delivers 2 - which is what "reset the accumulator on delivery"
/// produces.
///
/// A record whose number names no live timer - a deleted timer's - is left
/// alone, and so is every class but `SI_TIMER`, whose `si_overrun` slot means
/// something else or nothing at all. The counters live on `PosixTimer`, so the
/// write itself is `Task::note_timer_delivered`.
fn note_timer_record_delivered(task: &mut Task, sig: u8, info: &crate::sched::signal::SigInfo) {
    if info.code != crate::sched::signal::SI_TIMER {
        return;
    }
    task.note_timer_delivered(sig, info.tid as u32, info.overrun.max(0) as u32);
}

/// The number [`take_deliverable_siginfo`] would hand back, without taking
/// anything - so a caller can ask *which* signal is next before it commits to
/// consuming one.
///
/// The delivery door needs the distinction and not the signal: a traced task's
/// pending signals are its tracer's business, with one exception - the fault
/// whose signal the tracer has just passed on - and telling that exception
/// apart from "some other signal is pending" has to happen before the take
/// destroys the answer. Reading it and then putting it back is not possible
/// (`take_deliverable_siginfo` clears the bit and pops a real-time record), so
/// the question is asked first.
pub fn deliverable_signal() -> Option<u8> {
    with_table(|t| {
        let task = t.task(t.cur());
        let mut ready = task.signals & !task.blocked;
        while let Some(sig) = crate::sched::signal::take(&mut ready) {
            if task.dispositions.get(sig).is_ignore() {
                continue;
            }
            // A record whose `sigqueue` was freed is not a signal any more, so
            // the take would skip it too; agreeing here is what keeps the two
            // doors from naming different signals.
            if record_is_freed(task, sig) {
                continue;
            }
            return Some(sig);
        }
        None
    })
}

/// Re-arm `sig` as pending **without touching its `siginfo_t` record**.
///
/// A tracer that passes a stop's signal on is re-delivering the signal the stop
/// was about, and that signal already has its record: the sender's, or - the
/// case this exists for - the fault's own `SEGV_MAPERR`/`SEGV_ACCERR` with
/// `si_addr` naming the address. [`queue_signal`] would overwrite it with an
/// `SI_USER` record naming the tracer's pid, which is what a handler reads to
/// decide whether the address it was given is one it can repair: measured, a
/// Linux handler for a passed-on `SIGSEGV` sees `si_code` `SEGV_MAPERR` and the
/// faulting address, never `SI_USER`.
pub(crate) fn requeue_keeping_record(task: &mut Task, sig: u8) {
    if discarded_when_generated(task, sig) || init_discards(task, sig, false) {
        return;
    }
    crate::sched::signal::add(&mut task.signals, sig);
}

/// As [`take_deliverable_signal`], but also handing back the `siginfo_t` the
/// sender attached, so the delivery path can build a handler's frame with the
/// real record - `si_code`, `si_pid`, the `sigqueue` payload - rather than a
/// fixed `SI_USER`.
pub fn take_deliverable_siginfo() -> Option<(u8, crate::sched::signal::SigInfo)> {
    with_table(|t| {
        let id = t.cur();
        let task = t.task_mut(id);
        let mut ready = task.signals & !task.blocked;
        while let Some(sig) = crate::sched::signal::take(&mut ready) {
            if task.dispositions.get(sig).is_ignore() {
                continue;
            }
            let info = if crate::sched::signal::is_rt(sig) {
                match task.rtq.pop(sig) {
                    Some(info) => info,
                    None => continue,
                }
            } else {
                let slot = (sig as usize).min(crate::sched::signal::SIGINFO_SLOTS - 1);
                let info = task.siginfo[slot];
                task.siginfo[slot] = crate::sched::signal::SigInfo::ZERO;
                info
            };
            // A record whose `sigqueue` was freed - a deleted timer's - is not
            // a signal any more: the bit goes (Linux drops it at the same
            // dequeue) and nothing is delivered. Measured on 7.3.4
            // (the del3.c probe): unblocking runs no handler and
            // a `signalfd` read is `EAGAIN`, where this kernel used to run the
            // handler and hand back a full record.
            if info.freed {
                task.signals &= !crate::sched::signal::bit(sig);
                continue;
            }
            // The bit clears only when the last copy of this number has drained:
            // a real-time signal stays pending while the ring still holds one, so
            // every queued copy wakes a handler (and is not lost to a single clear).
            if !task.rtq.holds(sig) {
                task.signals &= !crate::sched::signal::bit(sig);
            }
            note_timer_record_delivered(task, sig, &info);
            return Some((sig, info));
        }
        None
    })
}

/// Take one pending signal off the running task if it is in `mask`, whatever
/// its disposition says, and drop it from the pending set.
///
/// This is the `sigtimedwait` half of the signal machinery, and it is
/// deliberately different from [`take_deliverable_signal`]: a signal consumed
/// here never runs a handler and never takes its default action - not even for
/// `SIGKILL`, whose whole point is that it cannot be caught anywhere else. A
/// blocked signal in `mask` is exactly the one that can be waited for, which
/// is what makes `sigwait` work.
/// The record a pending signal was queued with, **without taking it**.
///
/// A tracer that has been woken at a signal-delivery stop asks
/// `PTRACE_GETSIGINFO` what its tracee is about to be handed, and Linux answers
/// the *record itself* - the fault's own `si_code`/`si_addr` for a CPU fault,
/// the sender's `si_pid`/`si_uid`/`si_value` for a `kill`/`sigqueue`/timer.
/// This kernel answered a zero-filled struct with the signal number and a code
/// derived from the stop's kind, so `si_addr` read `0` for every `SIGSEGV`: the
/// one field a crash tracer reads first was missing, while the record the fault
/// path had queued held it all along.
///
/// A free order matters here: the peek takes the table, reads, and releases it
/// before the caller renders anything (rendering formats numbers, and a
/// formatting path must not run under the table).
pub fn pending_record_of(id: TaskId, sig: u8) -> Option<crate::sched::signal::SigInfo> {
    with_table(|t| {
        let task = t.task(id);
        if crate::sched::signal::is_rt(sig) {
            return task.rtq.first_of(sig);
        }
        let slot = (sig as usize).min(crate::sched::signal::SIGINFO_SLOTS - 1);
        let record = task.siginfo[slot];
        // A freed record outlived its pending bit: there is nothing to hand
        // over, and answering it would describe a signal that will never run.
        (!record.freed).then_some(record)
    })
}

pub fn take_signal_in_set(
    mask: crate::sched::signal::Pending,
) -> Option<(u8, crate::sched::signal::SigInfo)> {
    with_table(|t| {
        let id = t.cur();
        let task = t.task_mut(id);
        let mut ready = task.signals & mask;
        match crate::sched::signal::take(&mut ready) {
            Some(sig) => {
                let record = if crate::sched::signal::is_rt(sig) {
                    match task.rtq.pop(sig) {
                        Some(r) => r,
                        None => return None,
                    }
                } else {
                    // The record comes out with the bit it belongs to: the
                    // `siginfo_t` a waiter reads has to be the one the sender
                    // left, not a fresh `SI_USER` one - musl's `SIGEV_THREAD`
                    // helper checks `si_code == SI_TIMER` before running the
                    // callback a POSIX timer exists to make.
                    let slot = (sig as usize).min(crate::sched::signal::SIGINFO_SLOTS - 1);
                    let r = task.siginfo[slot];
                    task.siginfo[slot] = crate::sched::signal::SigInfo::ZERO;
                    r
                };
                if !task.rtq.holds(sig) {
                    task.signals &= !crate::sched::signal::bit(sig);
                }
                // A freed record is not a signal to be taken: Linux answers
                // `EAGAIN` from this door and *drops the stale bit* doing it -
                // measured with a zero timeout and with a 150 ms one, which
                // parks the whole timeout first (the del2.c/del4.c probes). Clearing the bit here is what keeps the
                // stale marker from outliving its one misleading read.
                if record.freed {
                    task.signals &= !crate::sched::signal::bit(sig);
                    return None;
                }
                note_timer_record_delivered(task, sig, &record);
                Some((sig, record))
            }
            None => None,
        }
    })
}

/// Take a pending signal that has to end the task, wherever it happens to be.
///
/// This is what a blocked task can act on by itself: the default action for
/// every signal this kernel names is to die of it. A signal with a handler is
/// left pending - it needs the register frame on the way out of a syscall to
/// run on, and a task sitting in a blocking call has not reached one yet.
///
/// It only **takes** the signal; it does not die of it. Every caller must end
/// the task through `child_exit::die_of_fatal_signal`, which is the one place
/// that knows a fatal signal takes the whole thread group with it. This
/// function used to end the group itself, and that put the group's fate in the
/// hands of whichever thread happened to reach a blocking wait: a leader that
/// killed itself was ended at its `kill` call's own syscall-exit gate, which
/// called `exit` directly, so the parked sibling outlived it and the parent's
/// `wait` never returned (`docs/notes/` §7.4h, §6.77b, pinned by
/// `t-kill-ends-group`'s self-kill fixture).
pub fn take_fatal_signal() -> Option<u8> {
    with_table(|t| {
        let id = t.cur();

        {
            let task = t.task_mut(id);
            let mut ready = task.signals & !task.blocked;
            let mut found = None;
            while let Some(sig) = crate::sched::signal::take(&mut ready) {
                // Read from a copy, so a signal that is skipped stays pending.
                if task.dispositions.get(sig).is_handler() {
                    continue;
                }
                // Of the signals with no handler, only the ones whose default
                // action is to terminate end a task sitting in a blocking call.
                // `SIGSTOP` is not one of them - it stops, and stopping a task
                // that is already asleep changes nothing - and `SIGCONT` is not
                // one of them either. Before there was a stop state to be in,
                // "no handler" and "dies of it" really were the same thing.
                if crate::sched::signal::default_action(sig)
                    != crate::sched::signal::DefaultAction::Terminate
                {
                    continue;
                }
                // A **freed** record is not a signal at all - a deleted timer's
                // `sigqueue` with the bit left behind. Linux's answer is that
                // nothing happens: measured on 7.3.4, unblocking a stale bit
                // runs no handler *and does not kill the task* even though the
                // number's default action is to terminate
                // (the del2.c probe: `handler runs after unblock
                // = 0`). Dropping the bit here is the failed-dequeue half. This
                // door used to `die_of_fatal_signal` on it, so a guest program
                // that deleted an unread timer died of the signal it had just
                // cancelled (`exit=166`, signal 38).
                if record_is_freed(task, sig) {
                    task.signals &= !crate::sched::signal::bit(sig);
                    continue;
                }
                task.signals &= !crate::sched::signal::bit(sig);
                found = Some(sig);
                break;
            }
            found
        }
    })
}

/// What the running task would do about `sig`.
pub fn current_disposition(sig: u8) -> crate::sched::signal::Action {
    with_table(|t| t.task(t.cur()).dispositions.get(sig))
}

/// Forget a disposition, putting it back to `SIG_DFL`. `SA_RESETHAND` asks
/// for exactly this the moment a handler is entered, which is what keeps a
/// one-shot handler re-entrant-safe.
pub fn reset_disposition(sig: u8) {
    with_table(|t| {
        // The table is shared by the thread group, so `SA_RESETHAND` clears the
        // disposition for every thread - Linux's `sighand_struct` is one object
        // and `do_sigaction` writes it, not a per-task copy.
        t.task(t.cur())
            .dispositions
            .set(sig, crate::sched::signal::Action::default());
    });
}

/// The signals the running task has blocked.
pub fn current_blocked() -> crate::sched::signal::Pending {
    with_table(|t| t.task(t.cur()).blocked)
}

/// The signals the running task has waiting: the pending set as
/// `rt_sigpending(2)` reads it - a mask of what has arrived, not of what
/// is blocked. The two sets are independent: a signal can be both pending
/// and blocked, and this answer names it either way.
pub fn current_pending() -> crate::sched::signal::Pending {
    with_table(|t| t.task(t.cur()).signals)
}

/// Replace the running task's blocked set. `rt_sigprocmask` and the return
/// from a handler are its two callers.
pub fn set_current_blocked(mask: crate::sched::signal::Pending) {
    with_table(|t| {
        let id = t.cur();
        let task = t.task_mut(id);
        task.blocked = mask;
        // A permanent set replaces any temporary mask a pselect/ppoll-style
        // wait had installed; the wait's restore must not undo this later.
        task.temporary_blocked = false;
    });
}

/// Install the temporary signal mask of a wait (`epoll_pwait`, `ppoll`,
/// `rt_sigsuspend`, ...): the task's own mask is saved and the wait runs with
/// `mask` instead, as Linux's `set_user_sigmask` does. SIGKILL and SIGSTOP
/// cannot be blocked and stay out of the substitute.
pub fn set_temporary_blocked(mask: crate::sched::signal::Pending) {
    with_table(|t| {
        let id = t.cur();
        let task = t.task_mut(id);
        if !task.temporary_blocked {
            task.saved_blocked = task.blocked;
        }
        let reserved = crate::sched::signal::bit(crate::sched::signal::SIGKILL)
            | crate::sched::signal::bit(crate::sched::signal::SIGSTOP);
        task.blocked = mask & !reserved;
        task.temporary_blocked = true;
    });
}

/// Undo [`set_temporary_blocked`] on the way out of a syscall. A handler that
/// was delivered in the meantime has already replaced the mask through
/// [`set_current_blocked`], which clears the flag this checks.
pub fn restore_temporary_blocked() {
    with_table(|t| {
        let id = t.cur();
        let task = t.task_mut(id);
        if task.temporary_blocked {
            task.blocked = task.saved_blocked;
            task.temporary_blocked = false;
        }
    });
}

/// The mask a signal delivery saves in its handler frame and starts the
/// handler with. While a temporary mask is installed that is the saved original
/// mask, not the temporary one: Linux runs the handler with the process's own
/// mask and restores it on `rt_sigreturn`, and our probe of `epoll_pwait`
/// measured exactly that (`usr1_blocked=1` inside the handler and after the
/// call, with the temporary mask unblocking SIGUSR1).
pub fn delivery_blocked() -> crate::sched::signal::Pending {
    with_table(|t| {
        let task = t.task(t.cur());
        if task.temporary_blocked {
            task.saved_blocked
        } else {
            task.blocked
        }
    })
}

// ---------------------------------------------------------------------------
// ptrace: the tracer link, the stops, and what a wait collects
// ---------------------------------------------------------------------------
//
// A tracer and its tracee are two tasks in a protocol, and the protocol has
// exactly two directions:
//
//   * the tracee stops - at a syscall boundary, on a signal, on `execve` - and
//     parks itself until something resumes it;
//   * the tracer sits in `wait(2)` until one of its children has something to
//     report, reads the stop, and resumes it.
//
// Both directions are ordinary task-table operations. The tracee parks in the
// same sleep queue every other blocking call uses, with a deadline of "never"
// and a `stop` record beside it; the tracer's `wait` blocks on the same
// condition mechanism, with the stop record as its condition. There is no new
// synchronisation primitive here, and that is the point: the whole of what makes
// this safe is the rule the rest of the module already follows - publish the
// state and park the waiter in one critical section, so a waiter that has not
// looked yet finds it on its next look.
