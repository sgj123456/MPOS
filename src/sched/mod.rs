//! Task scheduling.
//!
//! Split the way the rest of the kernel is: `policy` decides which task runs
//! next and knows nothing about registers, so it is unit-tested on the host. The
//! runtime below it owns the task table and the stacks, and calls into
//! `arch::context` to move between them.

/// The machine's own counters - CPU time per mode, tasks made, switches - and
/// the one door `/proc/stat` reads. Host-compiled because they are integers.
pub mod cpustat;
pub mod exit;
pub mod fs;
pub mod futex;
pub mod keys;
/// The IF=0-stretch instrument: syscall spans timed at the gate, folded into
/// a maximum, a slow count and a log-2 histogram. Host-compiled because the
/// whole record is atomics and integer arithmetic - the machine-dependent
/// half is the two gate hooks, which reach it through `hal::kernel`.
pub mod latency;
/// The load average: `avenrun`'s fixed-point arithmetic, host-compiled because
/// it is integers, and the one sampling hook the tick handler calls. Its
/// readers are `/proc/loadavg` and `sysinfo`, which must report one value.
pub mod loadavg;
pub mod policy;
pub mod rseq;
pub mod signal;
/// System V message queues: the queue table, the receive's selection rules,
/// and the two waits a queue can hold a task in (full on a send, empty on a
/// receive). Host-compiled like its siblings - the selection arithmetic is
/// testable without a machine, and only the sleeping is not.
pub mod sysv_msg;
/// System V semaphores: the set table, the operations and their waiters, and
/// the per-process `SEM_UNDO` list. Host-compiled like `futex` - the table's
/// arithmetic is testable without a machine, and only the sleeping is not.
pub mod sysv_sem;
/// `userfaultfd`'s ranges, queue and parking (the fault path calls it, so it
/// lives here rather than in `vfs`).
#[cfg(target_os = "none")]
pub mod userfault;
/// `/proc/<pid>/wchan`'s word: the wait a task is in **now**, which is not the
/// last park `stat` field 35 records. Host-compiled because a name table and a
/// match are integers and strings.
pub mod wchan;

pub(crate) mod delivery;

#[cfg(target_os = "none")]
mod runtime;

/// The per-slot trap depth the console's park rule asks (and trap entries
/// maintain): "is this context a trap", not "is the interrupt mask set".
#[cfg(target_os = "none")]
pub(crate) mod irqctx;

/// The per-core scheduler slots: which task a core hands over to, and the
/// predicate "this id is a core's scheduler, not a task that runs".
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) use runtime::{SCHED_ID, irq_top_for, is_scheduler, sched_slot, stack_top_of};

/// The per-core scheduler doors: an AP makes its own scheduler task and runs
/// the loop, and the boot's probe starts a task only an AP may dispatch.
#[cfg(target_os = "none")]
pub(crate) use runtime::{
    init_core_scheduler, run_scheduler_here, spawn_ap_runnable, spawn_on_core,
};

#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) use runtime::spawn_masked;

#[cfg(target_os = "none")]
pub(crate) use runtime::machine_state;

/// [`machine_state`], for the boot flow's own report: the wiring layer may not
/// reach into `sched::runtime`, and a stop with no panic has no other reader.
#[cfg(target_os = "none")]
pub fn runtime_machine_state() -> alloc::string::String {
    runtime::machine_state()
}

/// [`runtime::task_states`], for the selftest progress heartbeat's full beats:
/// the parked tasks beside the running ones, so a capture can say which slot
/// waits on a deadline, which on a wake, and which stands in no queue at all.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub fn runtime_task_states() -> alloc::string::String {
    runtime::task_states()
}

/// Start `body` as an ordinary-priority kernel task that lives for the whole
/// boot.
///
/// The one door a boot step needs for work that is not the boot flow itself: the
/// wiring layer cannot name `sched::runtime`, and `spawn` is not public because
/// every in-kernel caller so far has gone through a named door that says what
/// the task is for. This one's name is its purpose - a report that outlives the
/// boot - and it is registered as **permanent**, which is the half that is not
/// decoration: `drain`, the boot's own "every task I started is finished",
/// panics on a task it does not know is meant to sit there for ever. Measured
/// 2026-12-07: a heartbeat spawned as an ordinary task turned the mask-only
/// ladder's silent stop into `drain: tasks nobody collects` before a single
/// program ran, which is the same trap `spawn_permanent` exists for.
#[cfg(target_os = "none")]
pub fn runtime_spawn_report(body: impl FnOnce() + Send + 'static) -> TaskId {
    runtime::spawn_permanent(body, policy::Priority::LOW)
}
/// The selftest door the `sched` suite's park pin asks.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) use runtime::pin_park_requeues_when_stop_cleared;
/// The selftest doors the boot's `smp` suite asks.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) use runtime::pin_reap_retires_the_slots_scheduler_entries;
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) use runtime::pin_reap_waits_for_switching_from;
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) use runtime::pin_timer_flags_are_published_under_the_table;
#[cfg(target_os = "none")]
pub(crate) use runtime::set_online_mask;
#[cfg(target_os = "none")]
pub(crate) use runtime::{affinity_of, online_mask, set_affinity};

/// One call a task is inside: what `/proc/<pid>/syscall` prints for it.
///
/// The nine numbers are Linux's whole line - the number, the six arguments in
/// the order the ABI's seven core registers carry them (the seventh is the
/// number), and the two registers that say where in the program the call was
/// made. They are captured **at dispatch entry**, because that is the only
/// moment the gate's frame is guaranteed to be this task's: the frame lives on
/// the task's kernel stack and nothing else may read it later, and the arguments
/// are overwritten in turn by every nested call.
#[derive(Clone, Copy)]
pub struct SyscallFrame {
    pub nr: u64,
    pub args: [u64; 6],
    pub sp: u64,
    pub pc: u64,
}

/// The scheduler's suite for a test build: its cases live beside the module they
/// test, and the wiring layer's harness lists this `const` with the others
/// (`docs/NOTES.md` §15.21). Nothing in a shipping kernel compiles it.
#[cfg(target_os = "none")]
#[cfg(all(target_os = "none", feature = "selftest"))]
pub mod kunit;

pub use fs::FsStruct;
pub use policy::{ARGS_BYTES_MAX, ARGV_MAX, Priority, TaskId, TaskMemory};

/// A process's mount namespace and root, as `/proc/<pid>/mounts` and
/// `mountinfo` describe it: the table its paths resolve through, and the
/// directory its absolute paths begin at (`None` for the machine's root).
///
/// One answer because the two files need both halves: the *table* says which
/// mounts exist, and the *root* says how Linux spells their mount points
/// (relative to the target's root) and which ones it hides (those outside it).
/// Read by [`crate::vfs::procfs`]'s renderer through
/// [`mount_subject`]; the runtime's is in `sched::runtime::procfs`.
pub struct MountSubject {
    pub table: alloc::sync::Arc<crate::vfs::mount::MountTable>,
    pub root: Option<alloc::sync::Arc<dyn crate::vfs::Inode>>,
}
/// How many tasks are alive forever, which is what [`kunit`]'s wait-for-the-other
/// tasks helper compares against.
///
/// Gated on the test build, and that is the finding this step ended at: with the
/// `vfs` suite no longer waiting on the task count, every reader of this function
/// is inside `sched::kunit` - so it is not part of the kernel's surface and not
/// even part of a shipping kernel's code. It was a hook, and it is now gone from
/// production rather than merely `pub(crate)` (`docs/NOTES.md` §15.22).
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) use runtime::permanent_tasks;
#[cfg(target_os = "none")]
pub use runtime::spawn_init;
/// Whether the scheduler's task table is borrowed right now - the question a
/// door asks before it waits for something that needs that table.
#[cfg(target_os = "none")]
pub use runtime::table_borrowed;
#[cfg(target_os = "none")]
#[cfg(feature = "selftest")]
pub use runtime::with_table_public;
// The private-file page source moved to `vfs` (it pages from an inode, and the
// loader's `Source::page_object` is a `vfs`-side answer); the `sched` path
// stays so `mmap`'s handler and every doc that names it keep their spelling.
#[cfg(target_os = "none")]
pub use crate::vfs::FilePages;
#[cfg(target_os = "none")]
pub use runtime::{
    ChildKind, CloneRequest, GroupSend, INIT_PID, ITIMER_PROF, ITIMER_REAL, ITIMER_VIRTUAL,
    Identity, ItimerClock, ItimerSnapshot, ItimerState, MAX_TASKS, MapFacts, Named, Redirect,
    SIGEV_NONE, SIGEV_SIGNAL, SIGEV_THREAD_ID, STACK_ORDER, Sent, SpawnError, Stop, TIMER_ABSTIME,
    TaskSnapshot, TimerArm, TimerClock, TimerNotify, VmaCopy, WaitEnd, WaitEvent, WaitFor,
    WaitPark, acquire_controlling_tty, address_space_of, adopt_pid, any_running,
    arm_diskstat_boot_namespace, become_session_leader, block_until, block_until_child_event,
    block_until_code, block_until_interruptible, block_until_interruptible_rolling_back,
    block_until_nanos, block_until_uninterruptible, block_until_uninterruptible_armed,
    block_until_uninterruptible_armed_until, block_until_uninterruptible_at,
    block_until_uninterruptible_until, blocked_count, break_cow_at, brk, charge_cpu, charge_io,
    check_itimer, child_event, child_event_pending, child_visible_to, claim_anon_gaps, clone,
    continued_report_pending, controlling_tty_of_current, credentials_of, current, current_blocked,
    current_cgroup_root, current_child_subreaper, current_comm_bytes, current_cpu_ticks,
    current_credentials, current_cwd, current_cwd_path, current_diskstat, current_disposition,
    current_exe, current_faults, current_fds, current_fs_context, current_fs_owner,
    current_generation, current_groups, current_identity, current_io, current_ipc_ns,
    current_is_root, current_is_seccomp_strict, current_is_session_leader, current_map_user,
    current_maxrss, current_mount_table, current_net_ns, current_no_new_privs, current_owner,
    current_pdeathsig, current_pending, current_pgid, current_pid_ns_id, current_pid_number,
    current_real_owner, current_rlimit, current_root, current_stack_range, current_switches,
    current_tgid, current_thread_cpu_ticks, current_thread_io, current_thread_switches,
    current_tid_address, current_tls, current_umask, current_user_ns, current_uts,
    deliver_pending_signal, deliverable_signal, delivery_blocked, descriptor_access,
    descriptor_file_of, descriptor_flags_of, descriptor_inode_of, descriptor_numbers,
    descriptors_of, destructive_advice_refused, detach_traced, die_of_fatal_signal,
    discard_exit_code, enter_syscall, environment_of, exec_replace, exit, exit_code, exit_group,
    fds_of, fill_owner, fork, frames_range_free, group_identity, group_members, has_children,
    has_deliverable_signal, has_live_child, has_matching_children, has_seccomp_filter, has_tracer,
    identity_of, in_task, init, insert_vma, io_of, io_of_group, ioprio_of, is_child, is_exited,
    is_running, is_seized, is_stopped, itimer_now, itimer_snapshot, itimer_swap,
    kernel_lazy_accessible, last_syscall, leave_syscall, lift_count, listen_traced, listening,
    lock_current, lock_future, locked_advice_refused, locked_pages, locked_within,
    madvise_dontneed, major_faults_both_of, major_faults_of, map_anon, map_anon_named, map_facts,
    map_facts_meta, map_frames, mapped_pages, mapping_name_at, mapping_span_at, maxrss_of,
    may_inspect, may_mint_pid_ns, may_signal, membarrier_registrations, minflt_of, mount_subject,
    move_eager_ranges, move_user_page, munmap_user, name_user_range, named_process, named_thread,
    nice_ceiling_of, nice_of, note_blk_counts, note_blk_mailbox, note_blk_wait,
    note_claim_registration, note_claim_wake, note_claim_wake_result, note_ext4_scratch,
    note_fill_begin, note_fill_end, note_fill_owner, note_run_begin, note_run_end, note_run_owner,
    note_syscall, ns_of, oom_score_adj_of, out_of_memory, own_pid_number, page_present,
    page_present_in, parent_group_of, parent_of, park_site, parks_of, pause, pending_record_of,
    personality_of, pgid_of, pid_chain_of, pid_number_of, pid_numbers_of, pidfd_fd_table,
    pidfd_generation, pidfd_group_alive, pidfd_identity, pidfd_live_member, pidfd_still_names,
    pidfd_task_alive, poll_any_child_event, poll_child_event, populate_forced_page_at,
    populate_user_page_at, preempt, preempt_at, prefault_clear_tid, prev_syscall, process_members,
    protect_user, protect_user_range, raise_sigpipe, range_is_mapped, read_user,
    read_user_forced_of, read_user_of, record_eager_range, register_membarrier,
    release_controlling_tty, release_user_frames, reserve_description, reserve_split,
    reset_disposition, resident_pages, resolve_anon_fault, resolve_cow_fault, resolve_pid,
    resolve_script, resolve_stack_growth, restore_temporary_blocked, resume_traced,
    resume_traced_with, retime_wall_timers, retired_slot_for_number, retired_status, rlimits_of,
    robust_head, robust_head_of, root_ns, run_owner, run_seccomp_filters, runnable_count,
    running_fd, saved_auxv_of, seal_user_range, send_signal, send_signal_every_process,
    send_signal_group, send_signal_group_checked, send_signal_group_info, send_signal_info,
    send_signal_process, send_signal_process_info, send_signal_tkill, session_of, session_of_tty,
    set_brk_base, set_child_subreaper, set_clear_tid, set_current_blocked, set_current_comm,
    set_current_identity, set_current_rlimit, set_current_tls, set_current_umask, set_cwd,
    set_cwd_path, set_ioprio, set_ipc_ns, set_lock_future, set_locked, set_mnt_table, set_net_ns,
    set_nice, set_no_new_privs, set_oom_score_adj, set_pdeathsig, set_pgid, set_robust_head,
    set_root, set_seccomp_filter, set_seccomp_strict, set_signal_action, set_signal_alt_stack,
    set_temporary_blocked, set_trace_options, set_tracer, setns_mnt, setns_pid, setns_time,
    setns_user, setns_uts, shm_attachment_at, shm_attachment_count, signal_action,
    signal_alt_stack, sleep_ns, sleep_ticks, sleep_until_process_cpu, sleep_until_wall,
    slot_tenant, snapshot, snapshots, space_root_of, spawn, spawn_permanent, spawn_user,
    stack_trace_text, started, stop_of, strongest_ioprio, switches_of, syscall_frame_of,
    take_child_event, take_continued_report, take_deliverable_siginfo, take_deliverable_signal,
    take_exit_code, take_fatal_signal, take_mmap_range, take_pending_event, take_signal_in_set,
    take_stop_report, take_vmas, task_alive, task_count, task_state, task_wait,
    thread_group_has_siblings, thread_group_of, thread_snapshots, time_offsets, timer_alloc,
    timer_arm, timer_lines, timer_overrun, timer_remove, timer_state, tls_of, trace_options,
    trace_syscall, tracer_of, try_spawn_user, uid_members, unlock_all, unmap_user, unshare_cgroup,
    unshare_files, unshare_fs, unshare_ipc_reserved, unshare_mnt, unshare_pid, unshare_time,
    unshare_user, unshare_uts, user_frame_at, user_mapped, user_range_sealed, vfork, vma_copy,
    vma_count_reached, vma_gaps, vma_kind_at, vma_prot_at, vma_range_free, wait_any_child_event,
    wait_child_event, wait_for_interrupt, wake, wake_wall_sleepers, with_current_credentials,
    with_placement, write_user, write_user_forced_of, write_user_of, yield_now,
};

/// The permissions the VMA covering a page grants - `UFFDIO_COPY` installs the
/// page with them, so a filled page arrives with the range's own protection.
#[cfg(target_os = "none")]
pub(crate) use runtime::prot_of_page;
/// The `wait(2)` doors read the whole retired record, not just its code: a
/// death's core-dump classification (`CLD_DUMPED`/`WCOREDUMP`) is the child's
/// `dumpable` flag at death, which no live task holds any more. Re-exported
/// `pub(crate)` because it names the crate-private record type.
#[cfg(target_os = "none")]
pub(crate) use runtime::take_retired_current;
/// The task table's one access door, re-exported for the sibling modules
/// (`sysv_sem`'s undo list lives on the task, and the exit path is its own
/// borrow of the table).
#[cfg(target_os = "none")]
pub(crate) use runtime::with_table;
/// The syscall trail: the last returns of the task that dies of a fault
/// signal, so the guest's sequence can be diffed against a `strace` of the same
/// program on real Linux. Machine-only, because both the recording path and the
/// print belong to the death path; the record call lives in the syscall layer
/// and the ring here, so the dependency stays downward.
#[cfg(target_os = "none")]
pub use runtime::{trail_print, trail_record};

/// The stop accessors and the register-file snapshot are the machine's to build
/// (`NOTES.md` §13): their `runtime` definitions carry a register file sized by
/// `hal::Contexts::ABI_REG_COUNT` and never look inside it - which register a
/// value is in stays the machine's conversion. So they build on both machines;
/// what is still x86_64's is the *syscall handler* that drives them, because
/// that is where the x86 gate frame's shape lives. On a machine with no such
/// handler nothing ever sets a tracer, and these answer honestly.
///
#[cfg(target_os = "none")]
pub use runtime::{
    clear_released_fault, exec_trap, fault_stop, fork_trap, group_stop, hw_breakpoint_trap,
    legacy_exec_trap, legacy_exec_trap_owed, released_fault, request_interrupt,
    seccomp_trace_armed, seccomp_trap, set_trace_debug_regs, set_trace_fpu, set_trace_regs,
    step_trap, stop_at_syscall, sync_debug_regs, take_interrupt_request, trace_debug_regs,
    trace_fpu, trace_regs, trace_signal_stop,
};

/// The `#NM` vector's entry, named only where the machine traps a lazy FPU.
#[cfg(mpos_fpu_trap)]
pub use runtime::device_not_available;

/// The other end of the lazy FPU's signal path: putting back the image a
/// handler's frame carried. Named only where the machine keeps that image in the
/// task's record rather than in its trap frame.
#[cfg(mpos_fpu_trap)]
pub use runtime::set_signal_fpu;

/// A host build has no task table and no namespaces, so every task is in the
/// init namespace - whose numbers *are* the slots. That makes both translations
/// the identity here, which is exactly what they are on a machine that never
/// unshares, and it is why these two are host stand-ins rather than cfg-fenced
/// call sites in `vfs` and `syscall`.
#[cfg(not(target_os = "none"))]
pub fn pid_number_of(slot: TaskId) -> Option<u32> {
    Some(slot.0 as u32)
}

/// The same stand-in for the chain a `/proc/<pid>/status` reader is shown: with
/// no namespaces there is one level, so the chain is the slot - the single number
/// a machine that never unshared prints, which is what the machine-side function
/// answers for one too.
#[cfg(not(target_os = "none"))]
pub fn pid_numbers_of(slot: TaskId) -> alloc::vec::Vec<u32> {
    alloc::vec![slot.0 as u32]
}

#[cfg(not(target_os = "none"))]
pub fn resolve_pid(number: i64) -> Option<TaskId> {
    (number > 0).then_some(TaskId(number as usize))
}

/// A host build has one process and it has never unshared, so every table read
/// is the machine's own namespace - which is `None`, the key the four IPC
/// tables use for it. A host test that wants to argue about isolation passes a
/// key of its own to the table directly, so nothing here has to pretend to
/// unshare.
#[cfg(not(target_os = "none"))]
pub fn current_ipc_ns() -> Option<u64> {
    None
}

/// A host build has no task table, so there is nothing to move: the stand-in
/// for the machine-only writer, kept so `ipc`'s host side compiles against the
/// same name.
#[cfg(not(target_os = "none"))]
pub fn set_ipc_ns(_ns: Option<alloc::sync::Arc<crate::vfs::ns::IpcNs>>) {}

/// The host has no namespaces to make: `unshare` is machine-compiled, and this
/// exists only so a host build of the crate that names it still links.
#[cfg(not(target_os = "none"))]
pub fn unshare_ipc_reserved() {}

#[cfg(target_os = "none")]
pub use runtime::{setns_cgroup, task_cgroup_root_for};

/// A host build has one process and no descendants, so nothing can be orphaned
/// to it: the flag round-trips through this value and the exit path that reads
/// it does not exist here.
#[cfg(not(target_os = "none"))]
static HOST_SUBREAPER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(not(target_os = "none"))]
pub fn current_child_subreaper() -> bool {
    HOST_SUBREAPER.load(core::sync::atomic::Ordering::Relaxed)
}

/// A host build has one process: the flag round-trips through this value and
/// the two doors that read it (the seccomp gate, `execve`'s privilege step) are
/// machine-only.
#[cfg(not(target_os = "none"))]
static HOST_NO_NEW_PRIVS: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[cfg(not(target_os = "none"))]
pub fn current_no_new_privs() -> bool {
    HOST_NO_NEW_PRIVS.load(core::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(target_os = "none"))]
pub fn set_no_new_privs() {
    HOST_NO_NEW_PRIVS.store(true, core::sync::atomic::Ordering::Relaxed);
}

#[cfg(not(target_os = "none"))]
pub fn set_child_subreaper(on: bool) {
    HOST_SUBREAPER.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// A host build has no address space, so nothing is mapped: `PR_SET_VMA_ANON_NAME`
/// gets the answer an unmapped range gets on the machine, which is the only one
/// that is true here.
#[cfg(not(target_os = "none"))]
pub fn name_user_range(
    _virt: usize,
    _len: usize,
    _name: Option<alloc::sync::Arc<str>>,
) -> Result<(), isize> {
    Err(crate::err::ENOMEM)
}

/// A host build has no `clone`d child words: nothing is recorded, which is the
/// same answer a machine gives a task whose creator did not ask for one.
#[cfg(not(target_os = "none"))]
pub fn current_tid_address() -> usize {
    0
}

/// A host build has one process and no parent to die: the setting is a value
/// the `prctl` unit test may round-trip and nothing else reads it.
#[cfg(not(target_os = "none"))]
static HOST_PDEATHSIG: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[cfg(not(target_os = "none"))]
pub fn current_pdeathsig() -> u32 {
    HOST_PDEATHSIG.load(core::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(target_os = "none"))]
pub fn set_pdeathsig(sig: u32) {
    HOST_PDEATHSIG.store(sig, core::sync::atomic::Ordering::Relaxed);
}

/// A host build has no processes, so no creator: root, which is what a node
/// with no owner model reports anyway.
#[cfg(not(target_os = "none"))]
pub fn current_owner() -> (u32, u32) {
    (0, 0)
}

/// The filesystem half of the same host stub: a host test has no `setfsuid`,
/// so the ids a created node is stamped with are root's.
#[cfg(not(target_os = "none"))]
pub fn current_fs_owner() -> (u32, u32) {
    (0, 0)
}

/// A host build has no address spaces, so nothing maps a segment: `shm_nattch`
/// is zero there, which is what a host-rendered `/proc/sysvipc/shm` reports and
/// what a host test of the segment table sees.
#[cfg(not(target_os = "none"))]
pub fn shm_attachment_count(_id: u64) -> usize {
    0
}

/// A host build has one process and it has never unshared, so it stands in the
/// machine's own user namespace - the identity map, whose parent is nobody.
#[cfg(not(target_os = "none"))]
pub fn current_user_ns() -> alloc::sync::Arc<crate::userns::UserNs> {
    crate::vfs::ns::machine_user_ns()
}

/// `ns_capable(ns, cap)`: is the running caller privileged over the namespace
/// `ns`?
///
/// The question Linux asks of an *object* - a namespace being joined by
/// `setns`, or the network namespace a packet socket is opened in - and the one
/// [`crate::cred::Credentials::has_effective`] cannot answer, because it is
/// asked of the caller's own namespace where this is asked of the object's.
/// The walk, its four clauses and the measured table are
/// [`crate::userns::Caller::capable_in`]'s; this is the three facts it needs,
/// read off the running task.
pub fn ns_capable_of(ns: &alloc::sync::Arc<crate::userns::UserNs>, cap: u32) -> bool {
    crate::userns::Caller {
        ns: current_user_ns(),
        euid: current_owner().0,
        effective: current_credentials().effective,
    }
    .capable_in(ns, cap)
}

/// A host build has no task table, so a process's credentials are one value -
/// the state a fresh process starts in. That is exactly what the `prctl`,
/// `capget`/`capset` and ptrace unit tests want to manipulate, and it reduces
/// to the machine's behaviour when there is one process.
#[cfg(not(target_os = "none"))]
static HOST_CREDENTIALS: crate::sync::spin::Locked<crate::cred::Credentials> =
    crate::sync::spin::Locked::new(crate::cred::Credentials::initial());

#[cfg(not(target_os = "none"))]
pub fn current_credentials() -> crate::cred::Credentials {
    HOST_CREDENTIALS.with(|c| *c)
}

#[cfg(not(target_os = "none"))]
pub fn with_current_credentials<R>(f: impl FnOnce(&mut crate::cred::Credentials) -> R) -> R {
    HOST_CREDENTIALS.with_mut(f)
}

/// On the host there is one process, and it is the caller: every pid names it,
/// so the answer is "yes, live" and the policy folds to the caller inspecting
/// itself - which `ptrace_may_access` allows unconditionally.
#[cfg(not(target_os = "none"))]
pub fn may_inspect(_target: TaskId) -> Option<bool> {
    Some(true)
}

/// A kernel stack trace is a machine table's reading; on the host there is no
/// task table to walk and the file answers empty.
#[cfg(not(target_os = "none"))]
pub fn stack_trace_text(_id: TaskId, _max: usize) -> Option<alloc::string::String> {
    None
}

/// The same absence for the *real* ids, which is the pair `access(2)` asks
/// about: with no task table there is no identity, and root is the answer a
/// node with no owner model gives anyway.
#[cfg(not(target_os = "none"))]
pub fn current_real_owner() -> (u32, u32) {
    (0, 0)
}

/// A host build has one process, so its creation mask is one value - which is
/// exactly what a per-process mask reduces to here, and what lets the `umask`
/// tests read one call's answer back from the next.
#[cfg(not(target_os = "none"))]
static HOST_UMASK: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(crate::abi::DEFAULT_UMASK);

#[cfg(not(target_os = "none"))]
pub fn current_umask() -> u32 {
    HOST_UMASK.load(core::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(target_os = "none"))]
pub fn set_current_umask(mask: u32) {
    HOST_UMASK.store(mask, core::sync::atomic::Ordering::Relaxed);
}

/// Taking turns on the host build's process-global test state, for tests: the
/// creation mask above (and the strict-mode latch below) is one value for the
/// whole process, so a test that *sets* it races any test that reads a node's
/// birth mode through it - and the two run in parallel threads in one binary.
/// The crate has no `std` and the host build has no `spin`, so this is a lock
/// made of one atomic, which is all a test needs to keep another test's mask
/// out of its own.
#[cfg(all(test, not(target_os = "none")))]
pub mod test_lock {
    use core::sync::atomic::{AtomicBool, Ordering};

    static LOCK: AtomicBool = AtomicBool::new(false);

    pub struct Held;

    pub fn take() -> Held {
        while LOCK.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        Held
    }

    impl Drop for Held {
        fn drop(&mut self) {
            LOCK.store(false, Ordering::Release);
        }
    }
}

/// A host build has one process and no dispatch to guard, but `prctl` and
/// `seccomp` are host-testable, so the strict-mode latch gets the same
/// single-value home the creation mask does: one way on, never off, so the
/// accessors can be checked against the state they are asked to keep.
#[cfg(not(target_os = "none"))]
static HOST_SECCOMP_STRICT: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[cfg(not(target_os = "none"))]
pub fn current_is_seccomp_strict() -> bool {
    HOST_SECCOMP_STRICT.load(core::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(target_os = "none"))]
pub fn set_seccomp_strict() {
    HOST_SECCOMP_STRICT.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// The host build's filter list, the same one-value stand-in the strict latch
/// above uses. It is not a convenience: a filter's *validation* - which
/// instructions are known, which jumps land inside the program, whether it ends
/// by returning - is arithmetic over the caller's bytes, and the install path
/// that copies those bytes out of a `sock_fprog` is the same code on both
/// targets. Without this the whole install path would be kernel-only and no
/// host test could argue with it.
#[cfg(not(target_os = "none"))]
static HOST_SECCOMP_FILTERS: crate::sync::spin::RefLock<alloc::vec::Vec<crate::seccomp::Program>> =
    crate::sync::spin::RefLock::new(alloc::vec::Vec::new());

#[cfg(not(target_os = "none"))]
pub fn has_seccomp_filter() -> bool {
    crate::sync::irq::with(|cs| !HOST_SECCOMP_FILTERS.borrow(cs).borrow().is_empty())
}

#[cfg(not(target_os = "none"))]
pub fn set_seccomp_filter(program: crate::seccomp::Program) {
    crate::seccomp::arm();
    crate::sync::irq::with(|cs| HOST_SECCOMP_FILTERS.borrow(cs).borrow_mut().push(program));
}

#[cfg(not(target_os = "none"))]
pub fn run_seccomp_filters(data: &[u8; crate::seccomp::DATA_BYTES]) -> Option<u32> {
    crate::sync::irq::with(|cs| {
        let filters = HOST_SECCOMP_FILTERS.borrow(cs).borrow();
        if filters.is_empty() {
            return None;
        }
        let mut answer = crate::seccomp::RET_ALLOW;
        for program in filters.iter() {
            answer = crate::seccomp::more_restrictive(answer, program.run(data));
        }
        Some(answer)
    })
}

/// A host build's one process holds only the group it runs as, and the harness
/// runs as root - so every file's group is one it holds, which is what the
/// `chmod`/`chown` rules need to be told.
#[cfg(not(target_os = "none"))]
pub fn current_groups() -> [u32; 3] {
    [0, 0, 0]
}

/// Without the runtime there is no task table to keep a `membarrier`
/// registration in, and no threads for a barrier to be about: the host build of
/// the ABI is a test harness. Zero - "this process has registered nothing" - is
/// both the honest answer and the one that lets the handler's refusal of an
/// unregistered expedited barrier be tested.
#[cfg(not(target_os = "none"))]
pub fn membarrier_registrations() -> usize {
    0
}

/// The same absence, for the descriptor table `/proc/<pid>/fd` is listed from:
/// with no task table, no process has anything open. The machine build reads
/// the real table in `runtime`.
#[cfg(not(target_os = "none"))]
pub fn descriptor_numbers(_pid: usize) -> alloc::vec::Vec<usize> {
    alloc::vec::Vec::new()
}

/// The call a task is inside: the host build has no task table and no gate, so
/// no task is inside one. The machine build reads the live record.
#[cfg(not(target_os = "none"))]
pub fn syscall_frame_of(_pid: usize) -> Option<SyscallFrame> {
    None
}

/// The host build's persona: the one this kernel has, on a harness that has
/// neither a task table nor anything to emulate. `Some(0)` for any number is
/// the same answer the machine gives for a slot that names a task - and the
/// host's "any number" only ever comes from a test.
#[cfg(not(target_os = "none"))]
pub fn personality_of(_pid: usize) -> Option<u32> {
    Some(0)
}

/// And for the direction `/proc/<pid>/fd/<N>`'s own mode is derived from: no
/// descriptor is open, so no direction is recorded. The machine build reads the
/// live description in `runtime`.
#[cfg(not(target_os = "none"))]
pub fn descriptor_access(_pid: usize, _fd: usize) -> Option<u32> {
    None
}

/// The host build has no task table, so another process's descriptor names
/// nothing: the machine build reads the live `FdTable` in `runtime`.
#[cfg(not(target_os = "none"))]
pub fn descriptor_inode_of(
    _pid: usize,
    _fd: usize,
) -> Option<alloc::sync::Arc<dyn crate::vfs::Inode>> {
    None
}

/// The open **file description** another process's descriptor holds, which is
/// what `/proc/<pid>/fdinfo/<n>` renders: its position, its open flag word and
/// its node are three facts on the description, and the description is the
/// only thing that has all three. The siblings above answer one fact each;
/// this one hands the whole description over because the four lines are read
/// from one description at one moment.
#[cfg(not(target_os = "none"))]
pub fn descriptor_file_of(_pid: usize, _fd: usize) -> Option<alloc::sync::Arc<crate::vfs::File>> {
    None
}

/// The per-**descriptor** flag word `fcntl(F_SETFD)` writes - the
/// `FD_CLOEXEC` bit, which is *not* on the description and so is not reachable
/// from [`descriptor_file_of`].
///
/// It is the half of `/proc/<pid>/fdinfo`'s `flags:` line that `F_GETFL` does
/// not report, `dup` does not copy, and `F_SETFD(0)` can take back out -
/// measured on Linux 7.2.14 (the cloexec.c probe).
#[cfg(not(target_os = "none"))]
pub fn descriptor_flags_of(_pid: usize, _fd: usize) -> Option<u32> {
    None
}

#[cfg(not(target_os = "none"))]
pub fn register_membarrier(_barrier: usize) {}

/// The robust-list head, with no task table to keep it on. The host build is a
/// single-process test harness, so one slot stands for "the current process"
/// and lets `set_robust_list`/`get_robust_list` round-trip under test; the
/// machine build reads and writes the real per-group head in `runtime`.
#[cfg(not(target_os = "none"))]
static HOST_ROBUST_HEAD: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[cfg(not(target_os = "none"))]
pub fn robust_head() -> usize {
    HOST_ROBUST_HEAD.load(core::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(target_os = "none"))]
pub fn set_robust_head(head: usize) {
    HOST_ROBUST_HEAD.store(head, core::sync::atomic::Ordering::Relaxed);
}

/// The `PR_SET_NAME` slot with no task table to keep it on. The host build is
/// a single-process test harness, so one 16-byte array stands for "the current
/// process's comm" and lets `PR_SET_NAME` be read back by `PR_GET_NAME` under
/// test; the machine build reads and writes the group's real slot in `runtime`.
#[cfg(not(target_os = "none"))]
static HOST_COMM: [core::sync::atomic::AtomicU8; 16] =
    [const { core::sync::atomic::AtomicU8::new(0) }; 16];

#[cfg(not(target_os = "none"))]
pub fn set_current_comm(name: &[u8]) {
    for i in 0..16 {
        let byte = match name.get(i).copied() {
            Some(0) | None => 0,
            Some(b) => b,
        };
        HOST_COMM[i].store(byte, core::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(not(target_os = "none"))]
pub fn current_comm_bytes() -> [u8; 16] {
    let mut out = [0u8; 16];
    for (slot, cell) in out.iter_mut().zip(HOST_COMM.iter()) {
        *slot = cell.load(core::sync::atomic::Ordering::Relaxed);
    }
    out
}

/// With no timer interrupt on the host there is nothing to charge, and no group
/// to charge it to. `current_cpu_ticks` answers `(0, 0)`; the machine build reads
/// the running group's real counters in `runtime`.
#[cfg(not(target_os = "none"))]
pub fn charge_cpu(_in_user: bool) {}

#[cfg(not(target_os = "none"))]
pub fn current_cpu_ticks() -> (u64, u64, u64, u64) {
    (0, 0, 0, 0)
}

#[cfg(not(target_os = "none"))]
pub fn current_thread_cpu_ticks() -> (u64, u64) {
    (0, 0)
}

#[cfg(not(target_os = "none"))]
pub fn current_switches() -> (u64, u64, u64, u64) {
    (0, 0, 0, 0)
}

#[cfg(not(target_os = "none"))]
pub fn current_thread_switches() -> (u64, u64) {
    (0, 0)
}

/// The host build moves no bytes through `runtime`'s doors, so the charge is a
/// no-op and all three readings are zero - the honest answer for a host test,
/// not a claim that a program never called `read`.
#[cfg(not(target_os = "none"))]
pub fn charge_io(_reading: bool, _chars: u64) {}

#[cfg(not(target_os = "none"))]
pub fn current_io() -> (u64, u64, u64, u64) {
    (0, 0, 0, 0)
}

#[cfg(not(target_os = "none"))]
pub fn current_thread_io() -> (u64, u64, u64, u64) {
    (0, 0, 0, 0)
}

#[cfg(not(target_os = "none"))]
pub fn io_of(_id: TaskId) -> Option<(u64, u64, u64, u64)> {
    None
}

#[cfg(not(target_os = "none"))]
pub fn io_of_group(_id: TaskId) -> Option<(u64, u64, u64, u64)> {
    None
}

/// The host build has no process table, so no number names a task: `NoTask` is
/// the honest answer for a host test, not a claim that a process was executed
/// without a vector.
#[cfg(not(target_os = "none"))]
pub fn saved_auxv_of(_id: TaskId) -> TaskMemory {
    TaskMemory::NoTask
}

/// The host build keeps no environment block for a task, for the same reason.
#[cfg(not(target_os = "none"))]
pub fn environment_of(_id: TaskId) -> TaskMemory {
    TaskMemory::NoTask
}

/// The host build has no address space for a number to name, so a memory-derived
/// file's open refuses in the shape a task that never existed gets.
#[cfg(not(target_os = "none"))]
pub fn address_space_of(_id: TaskId) -> TaskMemory {
    TaskMemory::NoTask
}

/// The host build keeps no resident-set record; the machine build reads the
/// group's high water in `runtime`. The zero is the host's honest answer, not a
/// claim that a process never mapped a page.
#[cfg(not(target_os = "none"))]
pub fn current_maxrss() -> (u64, u64) {
    (0, 0)
}

/// The host build resolves no fault through `runtime`'s counters, so all three
/// books read zero - the honest answer for a host test, not a claim that a
/// program never faulted.
#[cfg(not(target_os = "none"))]
pub fn current_faults() -> (u64, u64, u64) {
    (0, 0, 0)
}

#[cfg(not(target_os = "none"))]
pub fn minflt_of(_id: TaskId) -> Option<u64> {
    None
}

/// The host build resolves no fault through `runtime`'s books either, so both
/// major answers are `None` - the same honest absence as [`minflt_of`].
#[cfg(not(target_os = "none"))]
pub fn major_faults_of(_id: TaskId) -> Option<u64> {
    None
}

#[cfg(not(target_os = "none"))]
pub fn major_faults_both_of(_id: TaskId) -> Option<u64> {
    None
}

/// The host build has one task and it is always the caller, so the runnable
/// count is one - the same answer [`runnable_count`] gives on a machine with
/// nothing else to run, and the number `/proc/loadavg`'s fourth field prints
/// beside it.
#[cfg(not(target_os = "none"))]
pub fn runnable_count() -> usize {
    1
}

/// Nothing blocks in the host build's one-process fiction, which is what
/// `/proc/stat`'s `procs_blocked` reads as there.
#[cfg(not(target_os = "none"))]
pub fn blocked_count() -> usize {
    0
}

/// The host build's one process, so one slot stands for "the running task's
/// mount namespace" — the same arrangement `HOST_UTS` below uses for the names.
/// A host test that unshares gets a copy of the table it was in and can see the
/// copy is independent; nothing on the host drives a per-task table, because the
/// VFS tests resolve through explicit `MountTable` values instead.
#[cfg(not(target_os = "none"))]
static HOST_MNT: crate::sync::spin::RefLock<
    Option<alloc::sync::Arc<crate::vfs::mount::MountTable>>,
> = crate::sync::spin::RefLock::new(None);

/// The host build's mount context: `(table, root)`, with the machine's own
/// table standing in until something unshares. The root half answers the
/// table's own root — there is no per-process chroot to read on the host.
/// The host build's mount context. `None` for the table: a host resolution has
/// no per-task namespace to consult, and every host caller already drives an
/// explicit `MountTable` value — which is exactly what `process_fs_context`'s
/// `None` arm means there ("this table"), so the same answer keeps the walk
/// honest on both targets. A host test that wants to see a namespace copy works
/// on two `MountTable` values directly (`MountTable::copy`), which is the shape
/// [`two_tables_do_not_see_each_others_mounts`] pins.
///
/// [`two_tables_do_not_see_each_others_mounts`]: crate::vfs::mount::MountTable::copy
#[cfg(not(target_os = "none"))]
pub fn current_fs_context() -> (
    Option<alloc::sync::Arc<crate::vfs::mount::MountTable>>,
    Option<alloc::sync::Arc<dyn crate::vfs::Inode>>,
) {
    (None, None)
}

/// The one-process form of `unshare(CLONE_NEWNS)` on the host: the process
/// moves to a copy of the table it was in, held in `HOST_MNT`. No host test
/// drives it today — the VFS tests pass tables explicitly — but it exists so
/// the machine body and the host body of this pair both compile (V-11's rule:
/// a module with two bodies has both move).
#[cfg(not(target_os = "none"))]
pub fn unshare_mnt() -> bool {
    let fresh = current_mount_table();
    let owner = current_user_ns();
    let copied = match fresh {
        Some(table) => table.copy(owner),
        None => crate::vfs::mount::global().copy(owner),
    };
    match copied {
        Ok(copied) => {
            crate::sync::irq::with(|cs| *HOST_MNT.borrow(cs).borrow_mut() = Some(copied));
            true
        }
        Err(_) => false,
    }
}

/// The host build's one task, so a slot stands for "the running task's mount
/// table" the way `HOST_UTS` does for its names. `None` is the machine's table.
#[cfg(not(target_os = "none"))]
pub fn current_mount_table() -> Option<alloc::sync::Arc<crate::vfs::mount::MountTable>> {
    crate::sync::irq::with(|cs| HOST_MNT.borrow(cs).borrow().clone())
}

/// Install a table [`crate::vfs::mount::MountTable::copy_unowned`] made,
/// adopting it with the host's one user namespace.
#[cfg(not(target_os = "none"))]
pub fn set_mnt_table(table: alloc::sync::Arc<crate::vfs::mount::MountTable>) {
    let owner = current_user_ns();
    crate::vfs::mount::adopt(&table, owner);
    crate::sync::irq::with(|cs| *HOST_MNT.borrow(cs).borrow_mut() = Some(table));
}

/// The host build has no task table, so no slot names a process whose mounts
/// could be described: `process_dir` answers `None` on the host and this door
/// is never reached. `NoEntry` is the same answer the target gives for a slot
/// nothing holds, which is what "no such process here" means on both.
#[cfg(not(target_os = "none"))]
pub fn mount_subject(_slot: usize) -> crate::vfs::VfsResult<MountSubject> {
    Err(crate::vfs::VfsError::NoEntry)
}

/// The host build's one process, so one slot stands for "the running task's
/// namespace" and `unshare_uts` is observable without a task table - the same
/// arrangement the `comm` slot and the creation mask above use. It starts at
/// `uts::init()`, the namespace a boot's first task holds on the machine, so a
/// host test and the machine agree about where the names come from.
#[cfg(not(target_os = "none"))]
static HOST_UTS: crate::sync::spin::RefLock<Option<alloc::sync::Arc<crate::uts::Uts>>> =
    crate::sync::spin::RefLock::new(None);

/// Whatever namespace the host build's single process is in. A host test that
/// names it is naming the process the whole host build *is*, which is what makes
/// the round trip through `sethostname`/`uname` testable at all; the machine
/// build reads the running task's in `runtime`.
#[cfg(not(target_os = "none"))]
pub fn current_uts() -> alloc::sync::Arc<crate::uts::Uts> {
    crate::sync::irq::with(|cs| {
        HOST_UTS
            .borrow(cs)
            .borrow_mut()
            .get_or_insert_with(|| crate::uts::init(crate::vfs::ns::mint()))
            .clone()
    })
}

/// The host build's diskstat answer: never armed, because no host build boots
/// with a disk to count and arming is a boot-step fact. The pair with
/// `runtime`'s bare-metal body must both compile (V-11).
#[cfg(not(target_os = "none"))]
pub fn current_diskstat() -> bool {
    false
}

/// The host build's arm step: nothing to arm on a machine with no task table
/// and no disk; see the bare-metal body for what it does there (V-11's rule:
/// a module with two bodies has both move).
#[cfg(not(target_os = "none"))]
pub fn arm_diskstat_boot_namespace() {}

/// The one-process form of `unshare(CLONE_NEWUTS)`: the host build's process
/// moves to a copy of the namespace it was in, so a test can see the copy is
/// independent. Done in one critical section - the copy's own `critical_section`
/// is the reentrant kind on the host and a counting disable on the machine -
/// because the slot must not be read and written across a gap.
#[cfg(not(target_os = "none"))]
pub fn unshare_uts() {
    crate::sync::irq::with(|cs| {
        let mut slot = HOST_UTS.borrow(cs).borrow_mut();
        let fresh = slot
            .get_or_insert_with(|| crate::uts::init(crate::vfs::ns::mint()))
            .copied(crate::vfs::ns::mint());
        *slot = Some(fresh);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule `unshare(CLONE_NEWUTS)` rests on, on the one-process build where
    /// it is observable without a task table: the caller keeps the names it had,
    /// and a `sethostname` afterwards moves only the caller.
    ///
    /// A single test because the two halves are one fact - a copy that lost the
    /// names would pass the second half and fail the first, and a "copy" that was
    /// really the same object would pass the first and fail the second.
    #[test]
    fn unshare_gives_a_copy_of_the_names_and_not_the_names_themselves() {
        let before = current_uts();
        before.set_nodename("host");
        before.set_domainname("example.test");

        unshare_uts();

        let after = current_uts();
        assert!(
            !alloc::sync::Arc::ptr_eq(&before, &after),
            "no copy was made"
        );
        assert_eq!(
            after.nodename(),
            "host",
            "the copy did not inherit the name"
        );
        assert_eq!(after.domainname(), "example.test");

        after.set_nodename("inside");
        assert_eq!(after.nodename(), "inside");
        assert_eq!(
            before.nodename(),
            "host",
            "naming the caller renamed the namespace it came from"
        );

        // Leave the process in an unnamed namespace so a later test in the same
        // binary does not read a name this one invented.
        after.set_nodename("");
        after.set_domainname("");
    }
}
