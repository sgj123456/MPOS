#![no_std]

//! The arch-neutral Linux ABI facts: the `clone(2)` flag bits, the `ptrace(2)`
//! protocol constants, a process's default umask, and the resource-limit model.
//!
//! Why a leaf and not the syscall layer. `sched` reads every one of these on a
//! path that has nothing to do with dispatching a syscall - it builds a task's
//! initial umask, budgets its rlimits, decodes a `clone` flag word to decide
//! what a child shares, and decides from these `PTRACE_*` bits what a traced
//! task does at a stop. Naming `crate::syscall` for those values is what made
//! `sched` unbuildable without the x86_64 ABI layer (`NOTES.md` §11.2, the
//! `sched -> syscall` row); the ptrace protocol was the last reference to
//! leave, and moving it here took that row to 0. The values themselves are
//! shared across architectures - these `CLONE_*` bits, `PTRACE_*` words and
//! `RLIMIT_*` rows carry the same number on x86_64 and aarch64, because both
//! use the generic definitions - so they belong below the machine-specific ABI,
//! in a crate that a scheduler on any machine may name. What deliberately stays
//! in `syscall` is the part that is not arch-neutral: the syscall *numbers*
//! (`nr.rs`'s non-`CLONE` table), the architecture's register-file shape (the
//! x86_64 `user_regs_struct`, which is why `PTRACE_GETREGS` stays there too),
//! and the per-arch `MMAP_BASE`, which follows each architecture's
//! address-space layout and is decided with the aarch64 process-running stage
//! (`NOTES.md` §9.1's stage 6/7).
//!
//! This is the single source for each fact. `syscall::linux::nr` and
//! `syscall::linux::abi` re-export these rather than redefining them, so the
//! `unshare`/`clone` handlers and the `sched` core read one table, not two.

/// The mode bits a fresh process masks creation with: `0o022`, the `umask(2)`
/// default every shell and init inherits. `sched` seeds a task's umask with this
/// and the syscall layer reads it back for `umask(2)`'s first answer.
pub const DEFAULT_UMASK: u32 = 0o022;

/// The magic `release` word that turns `uname(2)` into §10.5's disk-read
/// counter.
///
/// A *private* ABI word, and saying so is the whole disclosure: Linux's
/// `kernel_osrelease` is a string no caller compares against a number, so a
/// value of `0x6D70_6F73_0000_0001` ("mpos" + version 1) in that field cannot
/// collide with anything a real kernel answers - and a program that parses
/// `uname -r` sees an odd-but-plausible release string tail rather than an
/// error. This is the same door `t-diskbench` reads its numbers through because
/// there is no other door to put them behind: `/proc/partitions` is column-
/// parsed by tools (`fdisk` opens it before anything else), so appending a
/// sixth column would break the readers that exist, and this kernel has no
/// sysfs attribute store a `/sys/class/block/*/stat` file could live in. The
/// counter lives where a measurement can reach it, and the fact that it is
/// private is written down here, in the UAPI table, and beside the handler.
///
/// The payload grammar is one row per registered disk, rendered live at call
/// time: `version` = `"#1 "` followed by `<name>:<reads>:<writes>,` for every
/// disk in registration order. The reader-side spelling of both halves — the
/// word and the rows — is `user/tests/src/bin/drivers/t-diskbench.rs`.
pub const DISKSTAT_OSRELEASE_MAGIC: u64 = 0x6D70_6F73_0000_0001;

// `clone(2)` flag bits. Each one names a part of the caller that the child
// **shares** instead of copying; a zero flag word is therefore plain `fork`.
//
// The eight namespace flags below put "give me a namespace of my own" in the
// same word as "share this part of me with the child." They live here rather
// than beside either handler because two calls read them - `unshare(2)` and
// `clone(2)` - and `sched` decodes them on the fork path; a table copied into
// each consumer would be several tables. `CLONE_NEWTIME` is the one worth
// staring at: Linux puts it at `0x80`, inside the low byte the exit signal
// (`CSIGNAL`, 0..=0x7f) lives in, so "a `CLONE_NEW*` is a bit in the high half"
// is a rule the header does not follow and a reader must not assume. Both of
// those were spelled wrong here once (`CLONE_NEWNS` as `CLONE_THREAD`,
// `CLONE_NEWTIME` as `CLONE_SETTLS`), which is why these values are pinned by a
// test and a comment rather than trusted.
pub const CLONE_VM: usize = 0x0000_0100;
pub const CLONE_FS: usize = 0x0000_0200;
pub const CLONE_FILES: usize = 0x0000_0400;
pub const CLONE_SIGHAND: usize = 0x0000_0800;
pub const CLONE_VFORK: usize = 0x0000_4000;
pub const CLONE_PARENT: usize = 0x0000_8000;
pub const CLONE_THREAD: usize = 0x0001_0000;
pub const CLONE_SYSVSEM: usize = 0x0004_0000;
pub const CLONE_SETTLS: usize = 0x0008_0000;
pub const CLONE_PARENT_SETTID: usize = 0x0010_0000;
pub const CLONE_CHILD_CLEARTID: usize = 0x0020_0000;
/// Historical no-op. Linux removed its meaning years ago but still accepts
/// the bit, and musl's `pthread_create` puts it in every thread's flag word -
/// refusing it refuses every pthread in the system.
pub const CLONE_DETACHED: usize = 0x0040_0000;
/// Historical no-op, same treatment: accepted so a caller from a kernel that
/// still sends it is not refused for a bit that does nothing.
pub const CLONE_UNTRACED: usize = 0x0080_0000;
pub const CLONE_CHILD_SETTID: usize = 0x0100_0000;

// The three bits `clone(2)` cannot carry at all: each asks for something the
// legacy call has no room to describe, so each is a `clone3(2)` flag. They live
// beside `clone`'s word because both handlers decode one vocabulary
// (`syscall::linux::abi::clone3_verdict` reads them with the rest) and the last
// two are above bit 31, which is exactly why `clone`'s 32-bit flag word could
// never have spelled them.
//
// `CLONE_PIDFD` is the bit this kernel serves for real: the child is made and
// the descriptor that names it is delivered in the same call, so a caller never
// has a window in which the pid it was told could have been reused. The other
// two are named refusals rather than silent no-ops - see `clone3_verdict`.
/// Hand the caller a pidfd for the new child, written through the argument
/// struct's `pidfd` field. Measured on Linux 7.2.11
/// (the probe_clone3*.c probe): the field is required (`pidfd = 0` is
/// `EFAULT`, because the write is attempted), and combining the bit with
/// `CLONE_PARENT_SETTID` is `EINVAL`.
pub const CLONE_PIDFD: usize = 0x0000_1000;
/// The child starts with every signal disposition reset to `SIG_DFL`, the mask
/// untouched. This kernel serves it (`CloneRequest::clear_sighand`).
pub const CLONE_CLEAR_SIGHAND: usize = 0x0001_0000_0000;
/// Put the child in the cgroup a descriptor names (`struct clone_args`'s last
/// word). Served since the cgroup2 tree landed (`docs/notes/` §6.26): the
/// descriptor must name a group directory, and `EBADF` is what a node that is
/// not one answers - Linux's own word. `clone(2)` accepts the bit and ignores
/// it, there being no descriptor argument there.
pub const CLONE_INTO_CGROUP: usize = 0x0002_0000_0000;

pub const CLONE_NEWTIME: usize = 0x0000_0080;
pub const CLONE_NEWNS: usize = 0x0002_0000;
pub const CLONE_NEWCGROUP: usize = 0x0200_0000;
pub const CLONE_NEWUTS: usize = 0x0400_0000;
pub const CLONE_NEWIPC: usize = 0x0800_0000;
pub const CLONE_NEWUSER: usize = 0x1000_0000;
pub const CLONE_NEWPID: usize = 0x2000_0000;
pub const CLONE_NEWNET: usize = 0x4000_0000;

/// All eight namespace bits at once - the mask that says "these bits are
/// namespace requests, not sharing requests", which is the distinction both
/// callers have to make before they can answer anything.
pub const CLONE_NAMESPACES: usize = CLONE_NEWTIME
    | CLONE_NEWNS
    | CLONE_NEWCGROUP
    | CLONE_NEWUTS
    | CLONE_NEWIPC
    | CLONE_NEWUSER
    | CLONE_NEWPID
    | CLONE_NEWNET;

// ---- the `ptrace(2)` protocol --------------------------------------------
//
// What a tracer and a tracee say to each other, as opposed to what they say it
// about. These values come from Linux's `linux/ptrace.h`, which is
// architecture-independent, so they carry the same number on x86_64 and aarch64
// - the same reason the `CLONE_*` bits above are here. Both sides read them:
// `sched`'s stop block decides with them what a tracee does, and `syscall`'s
// ptrace handler decodes them, and neither should have to name the other to
// agree on a bit.
//
// What deliberately does *not* live here is anything shaped by the register
// file. `PTRACE_GETREGS` and its three siblings exist only on the x86_64 column
// and fill the x86_64 `user_regs_struct`, so those request numbers stay in
// `syscall::linux::abi`, where the architecture's shape belongs.

/// `PTRACE_O_*`: what the tracer asked to be told about.
///
/// `TRACESYSGOOD` is the one that matters most in practice, and for a
/// cosmetic-looking reason that is not cosmetic: without it a syscall stop is
/// reported as a plain `SIGTRAP`, which a debugger cannot tell from a
/// breakpoint or a real `SIGTRAP` arriving. With it the reported signal is
/// `SIGTRAP | 0x80`, which cannot be anything else.
pub const PTRACE_O_TRACESYSGOOD: usize = 0x0000_0001;
pub const PTRACE_O_TRACEFORK: usize = 0x0000_0002;
pub const PTRACE_O_TRACEVFORK: usize = 0x0000_0004;
pub const PTRACE_O_TRACECLONE: usize = 0x0000_0008;
pub const PTRACE_O_TRACEEXEC: usize = 0x0000_0010;
pub const PTRACE_O_TRACEVFORKDONE: usize = 0x0000_0020;
pub const PTRACE_O_TRACEEXIT: usize = 0x0000_0040;
/// Ask to be told when a `SECCOMP_RET_TRACE` filter selects the running
/// syscall: the tracer gets a `PTRACE_EVENT_SECCOMP` stop before the call is
/// made. Without it a `TRACE` decision has no tracer to hand the call to and
/// the call fails `ENOSYS` (measured - a tracer present but silent is no
/// better than none).
pub const PTRACE_O_TRACESECCOMP: usize = 0x0000_0080;
pub const PTRACE_O_EXITKILL: usize = 0x0010_0000;

/// The bit `TRACESYSGOOD` sets in the reported stop signal.
pub const SYSCALL_TRAP: u8 = 0x80;

/// `PTRACE_EVENT_*`: the value in bits 23:16 of a `SIGTRAP` stop's status
/// word. Zero means "an ordinary stop", which is every syscall boundary and
/// every signal delivery.
pub const PTRACE_EVENT_NONE: u32 = 0;

/// The stop a tracee makes to announce a child it has just created.
///
/// Which of the three it is comes from the flags the child was asked for, not
/// from the call: `fork`, `vfork` and a thread-creating `clone` are one syscall
/// with different flags, and a tracer that asked about threads but not about
/// processes needs to be told which one it got. At this stop
/// `PTRACE_GETEVENTMSG` answers the **new child's pid**.
pub const PTRACE_EVENT_FORK: u32 = 1;
pub const PTRACE_EVENT_VFORK: u32 = 2;
pub const PTRACE_EVENT_CLONE: u32 = 3;

/// The exec event: raised on the far side of an `execve` that succeeded.
/// `PTRACE_GETEVENTMSG` answers the tid the task had *before* it exec'd at this
/// stop, which is the question a tracer that reassembles a thread group after
/// the leader exec'd is asking.
pub const PTRACE_EVENT_EXEC: u32 = 4;

/// The seccomp event: raised on entry to a syscall a `SECCOMP_RET_TRACE` filter
/// selected, before the call is made. `PTRACE_GETEVENTMSG` answers the action's
/// **data half** here (measured, `docs/notes/probes/probe-eventmsg-harness2.py`: a
/// `RET_TRACE|0x1234` on `gettid` reported `0x1234`), which is the number a
/// supervisor uses to route the call.
pub const PTRACE_EVENT_SECCOMP: u32 = 7;

/// The event a stop reports when it is not a syscall or signal boundary but a
/// **stop the tracee was asked to take**: `PTRACE_INTERRUPT` on a seized tracee,
/// and the first stop of a child auto-attached from a seized parent.
///
/// It is not a `PTRACE_O_*` request and no tracer opts into it; a tracer reads
/// it to tell "I asked you to pause" from an ordinary `SIGTRAP`, which is what
/// crashpad does. Measured on Linux 7.3.4
/// (the p.c probe): a seized tracee interrupted while running
/// reports `status >> 8 == 0x8005`, i.e. `SIGTRAP | (PTRACE_EVENT_STOP << 8)`,
/// where this kernel used to report a bare `0x0005`; `seize2/t.c` measures the
/// auto-attached child's first stop the same way. A seized tracee's *group*
/// stop is a different shape and is not produced here yet (measured: a `SIGSTOP`
/// to a seized tracee first reports a signal-delivery stop with plain `SIGSTOP`,
/// `0x13`).
pub const PTRACE_EVENT_STOP: u32 = 128;

/// The events this kernel accepts a name for and does not produce.
///
/// `VFORK_DONE` and `EXIT` are each a separate stop a tracer can ask to be told
/// about with the matching `PTRACE_O_*`, and mpos raises neither: an `EXIT` stop
/// would be a second stop at the very end of a task's life, in the middle of the
/// release path a terminating task is already inside, and `VFORK_DONE` needs a
/// parent that is suspended for the child's benefit - which mpos's `clone`
/// deliberately is not.
///
/// They are named rather than absent because `PTRACE_SETOPTIONS` refuses an
/// option it cannot name, and a tracer that died of `EINVAL` because the kernel
/// had never heard of `PTRACE_O_TRACEEXIT` would be worse served than one that
/// asked and was quietly not told. The allowance lives in one module so that the
/// set of "named but never produced" is one line to read.
pub mod unwatched_events {
    pub const VFORK_DONE: u32 = 5;
    pub const EXIT: u32 = 6;
}

/// How many resource limits a process carries. The rows are indexed by the
/// `RLIMIT_*` numbers, which are the same on x86_64 and aarch64 (asm-generic):
/// `3` stack, `6` process count, `7` descriptor table. The two rows between them
/// are `4` core file and `5` resident set. A table that put the descriptor
/// ceiling at `5` - which this one did until S6's batch 10 read the numbering
/// off a maintained table instead of off the kernel - answered
/// `getrlimit(RLIMIT_NOFILE)` with the process-count budget and `RLIMIT_RSS`
/// with the descriptor one.
pub const RLIM_NLIMITS: usize = 16;
/// The largest hard `RLIMIT_NOFILE` a process may hold - Linux's `fs.nr_open`,
/// lowered from Linux's 1,048,576 because this kernel's descriptor table is a
/// per-process store whose high-water mark a user can steer with one `dup2`.
/// 262,144 slots are 3 MiB of table blocks for a process that reaches them,
/// and the machine-wide `fs.file-max` (65,536 live descriptions) is the bound
/// that matters for open files; this is the per-process shape of the same
/// answer. A `setrlimit` that would lift the hard row past this is `EPERM`.
pub const MAX_NOFILE: u64 = 262_144;
/// `RLIMIT_SIGPENDING` (11 in `asm-generic/resource.h`): how many queued
/// real-time signal records one **user** may hold. It is the row the two
/// `sigqueue` doors are held to — `sigqueue`/`rt_sigqueueinfo` answer `EAGAIN`
/// at it and `kill`/`tgkill` drop the copy and answer 0, which is Linux's
/// measured split (`docs/notes/` §2.3).
pub const RLIMIT_SIGPENDING: usize = 11;
/// `RLIMIT_RSS` (5 in `asm-generic/resource.h`): the process's resident-set
/// ceiling. Linux prints this row's `rlim_cur` as `/proc/<pid>/stat`'s field 25
/// (`rsslim`) as a bare `u64` — infinity is the decimal `18446744073709551615`,
/// not `-1` — and the field moves with `setrlimit` (the q.c probe,
/// Linux 7.2.14: baseline `18446744073709551615`, a 4 MiB soft limit reads
/// `4194304`, restoring it reads the infinity word again). It is a named row
/// because `stat`'s 25th field is a promise about which of the sixteen limits
/// is being read, and a reader that reaches for the wrong index answers with
/// another resource's ceiling (`docs/notes/` §6.111).
pub const RLIMIT_RSS: usize = 5;
/// `RLIMIT_MEMLOCK` (8 in `asm-generic/resource.h`): the bytes of address space
/// one process may pin with `mlock`/`mlock2`/`mlockall`.
///
/// It is a real bound here rather than a row left at infinity, because the
/// calls that read it now take a lock: `MCL_FUTURE` and a `MAP_LOCKED` map both
/// pin pages, so an unlimited row would let a program pin everything it can map.
/// Linux's own default is 8 MiB (measured on a current host: `getrlimit`
/// answers `8388608/8388608`), and the kernel prints the pinned total as
/// `/proc/<pid>/status`'s `VmLck` (`docs/notes/` §6.119).
pub const RLIMIT_MEMLOCK: usize = 8;
/// `RLIMIT_NICE` (13 in `asm-generic/resource.h`): the ceiling on the nice
/// values an unprivileged process may raise itself to. Linux's `can_nice`
/// admits a priority raise when the requested nice's rlimit-style value
/// (`20 - nice`) is at or below this row's soft limit, or the caller holds
/// `CAP_SYS_NICE`; the startup default `0` admits no raise without the
/// capability (`nice_raise_allowed`, `docs/notes/` §6.94).
pub const RLIMIT_NICE: usize = 13;
/// `RLIMIT_RTPRIO` (14 in `asm-generic/resource.h`): the ceiling on realtime
/// priority for an unprivileged process; `0` says no realtime band above the
/// ordinary scheduler policy without `CAP_SYS_NICE`. Read back as `0/0`
/// beside [`RLIMIT_NICE`].
pub const RLIMIT_RTPRIO: usize = 14;
/// `RLIM_INFINITY`: what an unlimited limit reads as.
pub const RLIM_INFINITY: u64 = u64::MAX;

/// One resource limit pair: the soft ceiling a process is held to and the hard
/// ceiling it may raise the soft one to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rlimit {
    pub cur: u64,
    pub max: u64,
}

/// The limits a fresh process starts with: an 8 MiB stack, a descriptor
/// ceiling, a process count, a queued-signal ceiling, and infinity for the
/// rows nothing budgets. Every other resource reads these until `setrlimit`
/// says otherwise.
///
/// ```
/// use mpos_abi::{Rlimit, RLIM_INFINITY, default_rlimits};
///
/// let t = default_rlimits();
/// // The four budgeted rows sit at `asm-generic/resource.h`'s numbers:
/// // RLIMIT_STACK (3), RLIMIT_NPROC (6), RLIMIT_NOFILE (7) and
/// // RLIMIT_SIGPENDING (11) - so a caller asking for the descriptor ceiling
/// // reads the descriptor ceiling.
/// assert_eq!((t[3].cur, t[3].max), (8 * 1024 * 1024, 8 * 1024 * 1024));
/// assert_eq!((t[6].cur, t[6].max), (4096, 4096));
/// assert_eq!((t[7].cur, t[7].max), (1024, 262_144));
/// assert_eq!((t[11].cur, t[11].max), (16, 16));
/// // And the row the descriptor ceiling used to sit on (RLIMIT_RSS, 5)
/// // reads infinity - the two must never swap back.
/// assert_eq!(t[5], Rlimit { cur: RLIM_INFINITY, max: RLIM_INFINITY });
/// ```
///
/// The finite rows are `RLIMIT_STACK` (3), `RLIMIT_NPROC` (6), `RLIMIT_NOFILE`
/// (7), `RLIMIT_SIGPENDING` (11), `RLIMIT_MSGQUEUE` (12) and the two `0/0`
/// rows `RLIMIT_NICE` (13) / `RLIMIT_RTPRIO` (14) - the numbers
/// `asm-generic/resource.h`
/// gives, and so the ones a caller's `getrlimit`/`setrlimit`/`prlimit64`
/// speaks. They were written at `5` and `7` (Linux's `RLIMIT_RSS` and
/// `RLIMIT_NPROC` rows), which made a caller asking for the descriptor ceiling
/// read the process count and left the real `RLIMIT_NOFILE` row holding it.
pub fn default_rlimits() -> [Rlimit; RLIM_NLIMITS] {
    let mut t = [Rlimit {
        cur: RLIM_INFINITY,
        max: RLIM_INFINITY,
    }; RLIM_NLIMITS];
    t[3] = Rlimit {
        cur: 8 * 1024 * 1024,
        max: 8 * 1024 * 1024,
    }; // RLIMIT_STACK
    t[6] = Rlimit {
        cur: 4096,
        max: 4096,
    }; // RLIMIT_NPROC
    t[7] = Rlimit {
        cur: 1024,
        max: MAX_NOFILE,
    }; // RLIMIT_NOFILE
    // RLIMIT_MSGQUEUE (12): the bytes one user's POSIX message queues may
    // reserve. Linux's own default is 819200, and it is *not* left at infinity
    // here for the reason §8.0 gives: a queue reserves its whole maximal size at
    // creation (`mq_msgsize * mq_maxmsg`), so an unlimited row would let a
    // program reserve memory the allocator cannot refuse - this row is the bound
    // the family is held to, and `mq_open` answers `EMFILE` at it (measured:
    // with the limit at 0, creation is `EMFILE`).
    t[12] = Rlimit {
        cur: 819_200,
        max: 819_200,
    }; // RLIMIT_MSGQUEUE
    // RLIMIT_MEMLOCK (8): the bytes of address space one process may pin. Left
    // at infinity it would be a promise the kernel does not keep, because
    // `mlock` and `mlockall(MCL_FUTURE)` now take a lock the allocator has to
    // account for - the row is what holds that family to a bound the way
    // RLIMIT_MSGQUEUE holds the message queues (§8.0's worst-case rule). 8 MiB
    // is Linux's own default and the number a caller reads back from
    // `getrlimit` on a current host (the m.c probe, Linux 7.2.14).
    t[8] = Rlimit {
        cur: 8 * 1024 * 1024,
        max: 8 * 1024 * 1024,
    }; // RLIMIT_MEMLOCK
    // RLIMIT_SIGPENDING (11): the queued real-time records one user may hold.
    // It is *not* infinity, because the row is a real bound here: the records
    // live in a fixed per-task ring and `RT_QUEUE_LEN` is its size, so this is
    // what the kernel can actually hold. Linux's own default is policy
    // (`max_threads / 2`, ~125k) rather than ABI; a caller that reads this row
    // and queues that many is told the truth. `RT_QUEUE_LEN` cannot be named
    // from this leaf crate, so the number is spelled here and a host test in
    // the kernel (`rlimits_report_the_startup_defaults_and_refuse_unknown_rows`)
    // pins the two together.
    t[11] = Rlimit { cur: 16, max: 16 }; // RLIMIT_SIGPENDING
    // RLIMIT_NICE (13) and RLIMIT_RTPRIO (14): Linux answers `0/0` for both on
    // an ordinary process, and that zero is load-bearing rather than a
    // leftover - `can_nice` reads `RLIMIT_NICE` (`rlim_cur >= 20 - nice`) as
    // the *only* way a caller without `CAP_SYS_NICE` may raise a priority, and
    // `RLIMIT_RTPRIO`'s zero is what says "no realtime priority above zero
    // without the capability".  Leaving them at the table's `INFINITY`
    // starting value told a caller it might raise its priority freely when the
    // kernel would refuse, which is a promise the kernel does not keep
    // (measured: a host running unprivileged answers `0/0` here and refuses
    // `setrlimit(RLIMIT_NICE, {40,40})` with `EPERM`, while this kernel
    // answered `infinity` and accepted the pair - `docs/notes/` §6.94).
    //
    // The reading half is `nice_raise_allowed` (this leaf), which the
    // `setpriority` door's `nice_may_raise` calls: a raise (a smaller nice) is
    // admitted by `CAP_SYS_NICE` or when `20 - requested_nice <= rlim_cur`. The
    // default `0` admits no raise for an unprivileged caller - Linux's own
    // answer - and root, which alone can lift the hard row (`rlimit_admit`),
    // holds the capability anyway, so the value only moves for a limit root
    // sets and an unprivileged child inherits.
    t[13] = Rlimit { cur: 0, max: 0 }; // RLIMIT_NICE
    t[14] = Rlimit { cur: 0, max: 0 }; // RLIMIT_RTPRIO
    t
}

/// `setrlimit`'s one rule, returned as the errno a refusal carries (or the
/// accepted pair): the soft limit may not exceed the hard, and only root may
/// lift the hard ceiling above where it stands.
///
/// ```
/// use mpos_abi::{Rlimit, rlimit_admit};
///
/// let standing = Rlimit { cur: 100, max: 200 };
/// // A soft above the *new* hard is refused whatever else the pair says.
/// assert_eq!(
///     rlimit_admit(standing, Rlimit { cur: 300, max: 200 }, true),
///     Err(mpos_err::EINVAL)
/// );
/// // Lowering within the standing hard is accepted for anyone.
/// assert_eq!(
///     rlimit_admit(standing, Rlimit { cur: 50, max: 60 }, false),
///     Ok(Rlimit { cur: 50, max: 60 })
/// );
/// // Raising the hard ceiling above where it stands is root's alone.
/// assert_eq!(
///     rlimit_admit(standing, Rlimit { cur: 10, max: 300 }, false),
///     Err(mpos_err::EPERM)
/// );
/// assert_eq!(
///     rlimit_admit(standing, Rlimit { cur: 10, max: 300 }, true),
///     Ok(Rlimit { cur: 10, max: 300 })
/// );
/// ```
pub fn rlimit_admit(old: Rlimit, new: Rlimit, is_root: bool) -> Result<Rlimit, isize> {
    if new.cur > new.max {
        return Err(mpos_err::EINVAL);
    }
    if !is_root && new.max > old.max {
        return Err(mpos_err::EPERM);
    }
    Ok(new)
}

/// The `setpriority` direction verdict for one target — Linux's `can_nice`
/// plus the raise/lower gate `set_one_prio` wraps it in.
///
/// A caller may always **lower** a task's priority (a larger or equal nice);
/// only a **raise** (a smaller nice than the target's current one) needs
/// authority, and Linux admits it two ways: `CAP_SYS_NICE`, or an
/// `RLIMIT_NICE` soft ceiling that covers the requested value. The rlimit
/// style maps nice `[-20, 19]` to `[40, 1]` as `20 - nice`
/// (`nice_to_rlimit`), and `can_nice` asks `nice_rlim <= rlim_cur`. The
/// startup default `RLIMIT_NICE = 0` admits no raise without the capability,
/// which is Linux's answer for an ordinary process; [`RLIM_INFINITY`] admits
/// every value.
///
/// `current_nice`/`requested_nice` are the target's stored nice and the
/// requested new one (the caller clamps the request to `[-20, 19]` first);
/// `rlimit_nice_cur` is the target task group's `RLIMIT_NICE` soft limit
/// (`task_rlimit(p, RLIMIT_NICE)` on Linux; rlimits are inherited across
/// `fork`, so a self or same-uid child read equals the caller's).
///
/// ```
/// use mpos_abi::{nice_raise_allowed, RLIM_INFINITY};
///
/// // CAP_SYS_NICE raises anything; lowering priority needs no authority.
/// assert!(nice_raise_allowed(true, 0, -20, 0));
/// assert!(nice_raise_allowed(false, 0, 19, 0));
/// assert!(nice_raise_allowed(false, 5, 5, 0));
/// // Default RLIMIT_NICE=0: an unprivileged raise is the EACCES direction.
/// assert!(!nice_raise_allowed(false, 19, 0, 0));
/// assert!(!nice_raise_allowed(false, 0, -5, 0));
/// // A raised ceiling admits within it: nice -5 -> rlim 25 <= 25 ...
/// assert!(nice_raise_allowed(false, 19, -5, 25));
/// assert!(nice_raise_allowed(false, 0, -5, 25));
/// // ... and refuses past it: nice -10 -> rlim 30 > 25.
/// assert!(!nice_raise_allowed(false, -5, -10, 25));
/// // Infinity admits the whole nice range.
/// assert!(nice_raise_allowed(false, 0, -20, RLIM_INFINITY));
/// ```
pub fn nice_raise_allowed(
    has_cap_sys_nice: bool,
    current_nice: i32,
    requested_nice: i32,
    rlimit_nice_cur: u64,
) -> bool {
    if has_cap_sys_nice || requested_nice >= current_nice {
        return true;
    }
    let nice_rlim = (20 - requested_nice) as u64;
    nice_rlim <= rlimit_nice_cur
}

/// What a `clone`'s flag word asks *of the new task's namespaces*, decided
/// before anything is created. Linux creates the child inside copied
/// namespaces (`create_new_namespaces`, one flag per kind, behind
/// `CAP_SYS_ADMIN` checked there too); this kernel serves the kinds whose
/// copies are wired into the child's construction — the names (`copy_utsname`;
/// `t-clone`), the mount table (the child starts in a copy; `t-ns-mnt`), a pid
/// namespace to be the child's own init, a fresh network stack, and a fresh
/// **user** namespace the child is *born* in (`t-ns-user`'s child-side claims)
/// — and refuses every other kind whole. A caller asking for IPC or cgroup
/// isolation gets `EOPNOTSUPP`: nothing to hand over yet.
///
/// The capability gate is two rules, and the split is measured. A word
/// **without** `CLONE_NEWUSER` asks for its kinds against the caller's own
/// namespace, so an unprivileged caller is `EPERM` (`docs/notes/probes/probe-userns10.c`:
/// `CLONE_NEWUTS` and `CLONE_NEWNS` alone are, and so is every other kind
/// alone). A word **carrying** `CLONE_NEWUSER` asks against the fresh namespace
/// the child is already in — and making a user namespace *is* the grant, so
/// that namespace's holder has the full set and every kind beside it is
/// created: measured, `CLONE_NEWUSER` beside each of `NEWUTS`, `NEWNS`,
/// `NEWPID`, `NEWNET`, `NEWIPC` and `NEWCGROUP` all succeed unprivileged. So
/// `CLONE_NEWUSER` does not merely pass the gate, it **lifts** it for the rest
/// of the word.
///
/// The unserved-kind refusal is `EOPNOTSUPP`, not `EINVAL`: the bit is a real
/// namespace flag (an unknown bit is the caller's own validation job, upstream
/// of this), and what is missing is this kernel's ability, which is precisely
/// what `EOPNOTSUPP` means (`AGENTS.md` §3.2).
///
/// This is the leaf's rather than the syscall layer's because its reader is the
/// scheduler — `sched::clone` answers it before creating anything, and a
/// `sched → syscall` edge is exactly the V-* class Phase 11 keeps at zero. The
/// namespace bits it consults are defined above, so the rule has one home.
///
/// ```
/// use mpos_abi::{CLONE_NEWNS, CLONE_NEWPID, CLONE_NEWUSER, CLONE_THREAD,
///                clone_namespace_verdict};
///
/// // A served kind needs CAP_SYS_ADMIN against the caller's own namespace.
/// assert_eq!(clone_namespace_verdict(CLONE_NEWNS, true), Ok(()));
/// assert_eq!(clone_namespace_verdict(CLONE_NEWNS, false), Err(mpos_err::EPERM));
/// // Making a user namespace *is* the grant, so it passes unprivileged and
/// // lifts the gate for every other served kind in the same word.
/// assert_eq!(clone_namespace_verdict(CLONE_NEWUSER, false), Ok(()));
/// assert_eq!(
///     clone_namespace_verdict(CLONE_NEWUSER | CLONE_NEWNS, false),
///     Ok(())
/// );
/// // A pid namespace beside a thread is the request being impossible, not a
/// // missing capability - EINVAL even for root.
/// assert_eq!(
///     clone_namespace_verdict(CLONE_THREAD | CLONE_NEWPID, true),
///     Err(mpos_err::EINVAL)
/// );
/// ```
pub fn clone_namespace_verdict(flags: usize, privileged: bool) -> Result<(), isize> {
    const SERVED: usize = CLONE_NEWUTS
        | CLONE_NEWNS
        | CLONE_NEWPID
        | CLONE_NEWNET
        | CLONE_NEWUSER
        | CLONE_NEWIPC
        | CLONE_NEWCGROUP;
    let asked = flags & CLONE_NAMESPACES;
    // The pairs Linux itself calls *invalid*, from `clone(2)`'s ERRORS list:
    // "CLONE_NEWPID and one (or both) of CLONE_THREAD or CLONE_PARENT were
    // specified" is `EINVAL`. A pid namespace's whole content is the number the
    // child is given, and a thread is not given one - it belongs to its
    // process - so the two halves of such a word contradict each other. Decided
    // here, before the privilege question: this is the request being
    // impossible, not the caller lacking a capability. (The rule is *documented*
    // rather than measured here: creating a pid namespace needs `CAP_SYS_ADMIN`,
    // which this sandbox does not have - `docs/notes/probes/probe_pidns.c` gets `EPERM`
    // - so a maintainer with the capability can upgrade this to an observation.)
    if asked & CLONE_NEWPID != 0 && flags & (CLONE_THREAD | CLONE_PARENT) != 0 {
        return Err(mpos_err::EINVAL);
    }
    // `CLONE_NEWUSER` is exempt from the capability gate for the same measured
    // reason it is exempt in `unshare`: making a user namespace needs no
    // capability, because it *is* the grant. And because the child is *born*
    // in that fresh namespace, holding the full set there, the *other* kinds in
    // the same word are checked against the new namespace too: measured,
    // `clone(CLONE_NEWUSER|CLONE_NEWUTS)` succeeds unprivileged while
    // `clone(CLONE_NEWUTS)` alone is `EPERM` (`docs/notes/probes/probe-userns10.c`).
    // So the gate applies only to a word that does *not* carry `CLONE_NEWUSER`.
    let gated = asked & !CLONE_NEWUSER;
    if asked & CLONE_NEWUSER == 0 && gated != 0 && !privileged {
        return Err(mpos_err::EPERM);
    }
    // `CLONE_NEWTIME` is deliberately **not** in `SERVED`, and the two doors
    // reach the refusal by different routes. Through `clone(2)` a caller cannot
    // name it at all: its bit is `0x80`, entirely inside the `CSIGNAL` byte, so
    // the call reads it as an exit signal and this kernel's own signal
    // validation answers `EINVAL` - measured, `docs/notes/probes/probe-clone-timens.c`
    // (`clone(SIGCHLD|CLONE_NEWTIME)` = `0x91` is `EINVAL` while
    // `clone(SIGCHLD|CLONE_NEWNET)` succeeds, and `clone(0x80)` alone is
    // `EINVAL` too, which fixes the explanation as the signal number rather
    // than the namespace). Through `clone3(2)` - which carries the exit signal
    // in a field of its own and so *can* spell the bit - the flag arrives and
    // is refused here: Linux creates a task for it (the probe-clone3-timens.c probe), and this kernel has no way to give the child a clock
    // namespace of its own through `clone`, so it is `EOPNOTSUPP` for a
    // privileged caller and `EPERM` for one without `CAP_SYS_ADMIN` - the
    // unserved-kind and capability rules below, in their own order. `unshare`
    // is the door that serves the clocks (§6.3).
    // A *thread* with a namespace of its own is something Linux serves - its
    // `create_new_namespaces` runs for a thread too - and something this kernel
    // cannot: `sched::spawn_thread` copies the creating process's namespaces by
    // reference, so until now the flag was accepted by this verdict and then
    // dropped by the thread path. That is the shape §4's rule 4 is about (a
    // caller that asked for isolation, got none, and was told nothing), so it
    // is refused by name: `EOPNOTSUPP` - "present, cannot do that" - and *not*
    // `EINVAL`, because Linux does not call the request invalid.
    if flags & CLONE_THREAD != 0 && asked & SERVED != 0 {
        return Err(mpos_err::EOPNOTSUPP);
    }
    if asked & !SERVED != 0 {
        return Err(mpos_err::EOPNOTSUPP);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// A child's death, as the `CLD_*` vocabulary spells it
// ---------------------------------------------------------------------------

/// `si_code` for a child that exited normally, and one a signal ended.
///
/// The two halves of the `_sigchld` union `siginfo_t` carries - which is why
/// they live here rather than in either reader: a child's death is a *fact*
/// about the exit code, not about the door it is read through. The scheduler
/// queues it as the `SIGCHLD` record when the parent wants the signal
/// (`src/sched/runtime/`), and the syscall layer writes it into the
/// `siginfo_t` a collected `waitid(2)` hands over; both ask this.
pub const CLD_EXITED: i32 = 1;
pub const CLD_KILLED: i32 = 2;

/// A death the kernel's coredump path took - `CLD_DUMPED` (3).
///
/// It is a *third* shape beside `CLD_EXITED` and `CLD_KILLED`, and Linux picks
/// it from the signal alone, not from a core file existing: the two below are
/// the same death, told apart by what the signal's default action is.
pub const CLD_DUMPED: i32 = 3;

/// The rest of the vocabulary, for the readers that name an event class:
/// a task that stopped under its tracer, one a `SIGSTOP`-shaped signal stopped
/// for its parent, and one a `SIGCONT` resumed.
pub const CLD_TRAPPED: i32 = 4;
pub const CLD_STOPPED: i32 = 5;
pub const CLD_CONTINUED: i32 = 6;

/// Does a death **by this signal** have a core-dumping default action - the
/// half of `CLD_DUMPED`/`WCOREDUMP` that the *signal* decides?
///
/// The other half is the dying process's own `dumpable` flag, so this predicate
/// alone does not answer the question a death record does; it is one input to
/// [`exit_chld`]'s `dumped`, which the death path computes from this *and* the
/// child's `dumpable` (see `docs/notes/probes/probe_wcore_dumpable.c` beside
/// [`exit_chld`]).
///
/// This is Linux's `sig_kernel_coredump()` set, and the ten signals below are
/// the number measured rather than the man page's summary. Two probes back it
/// (`docs/notes/probes/probe_signalfd_chld.c`, `docs/notes/probes/probe_coredump_signals.c`,
/// Linux 7.2.9), and `docs/notes/probes/probe_coredump_signals.c` walks *every* signal
/// whose default action terminates a task and reads back both the status word's
/// `WCOREDUMP` bit and `waitid`'s `si_code`:
///
///   * `CLD_DUMPED` + `WCOREDUMP` for exactly **`SIGQUIT`, `SIGILL`,
///     `SIGTRAP`, `SIGABRT`, `SIGBUS`, `SIGFPE`, `SIGSEGV`, `SIGXCPU`,
///     `SIGXFSZ`, `SIGSYS`**;
///   * everything else that kills - `SIGHUP`, `SIGINT`, `SIGKILL`, `SIGUSR1`,
///     `SIGUSR2`, `SIGPIPE`, `SIGALRM`, `SIGTERM`, `SIGSTKFLT`, `SIGVTALRM`,
///     `SIGPROF`, `SIGIO`, `SIGPWR` - is `CLD_KILLED` with the bit clear.
///
/// The bit is **not** about a core file being written, which is what this
/// kernel's own comments used to say: the same probe runs the whole set with
/// `RLIMIT_CORE` at 0 (read back as 0) and `SIGSEGV` still answers `CLD_DUMPED`.
/// So it is the signal's default action, and the "no core is written here"
/// reason this tree gave was answering a different question. The stop-class,
/// continue-class and ignore-class signals have no corpse to classify and are
/// deliberately absent from both sets.
pub fn signal_dumps_core(sig: i32) -> bool {
    matches!(
        sig,
        SIGQUIT
            | SIGILL
            | SIGTRAP
            | SIGABRT
            | SIGBUS
            | SIGFPE
            | SIGSEGV
            | SIGXCPU
            | SIGXFSZ
            | SIGSYS
    )
}

/// The `(si_code, si_status)` pair an exit code becomes: `CLD_EXITED` with the
/// code itself for a normal exit, and for a death by signal - the code negated -
/// `CLD_DUMPED` when `dumped` says the kernel's coredump path classified it,
/// `CLD_KILLED` otherwise, both carrying the signal number as `si_status`.
/// Linux's three answers for the shapes a corpse has, and the whole reason
/// `si_status` is not simply the exit code.
///
/// **`dumped` is a parameter rather than a fact read from `code`, because it is
/// not a fact about the signal alone.** Two things make it true, and only the
/// first lives here: the signal's default action must dump core
/// ([`signal_dumps_core`]'s set, measured there), **and** the dying process's own
/// `dumpable` flag must be non-zero. `docs/notes/probes/probe_wcore_dumpable.c`
/// (Linux 7.2.9, `RLIMIT_CORE` 0) measures the second half: the same `SIGSEGV`
/// death is `CLD_DUMPED` at `dumpable` 1 and `CLD_KILLED` at 0 - a
/// `PR_SET_DUMPABLE 0` makes `do_coredump()` bail at its first check, before it
/// can classify anything - and the flag is the *child's*, so a child that sets
/// its own back to 1 reports `CLD_DUMPED` under a non-dumpable parent. (The
/// kernel's own `SUID_DUMP_ROOT` value, 2, is not settable through
/// `PR_SET_DUMPABLE` - Linux answers `EINVAL` - so the gate's only observable
/// pair is 1 versus 0; the predicate reads `!= 0`, which is what `__get_dumpable`
/// is compared against.)
///
/// The death path supplies `dumped`; a `wait4` reader and a `waitid` reader are
/// handed the same value for one death, so they cannot disagree about it.
///
/// ```
/// use mpos_abi::{CLD_DUMPED, CLD_EXITED, CLD_KILLED, exit_chld};
///
/// assert_eq!(exit_chld(7, false), (CLD_EXITED, 7));
/// assert_eq!(exit_chld(-9, false), (CLD_KILLED, 9));
/// // A core-dumping signal, for a dumpable process, is the third shape, not a
/// // fourth: `SIGSEGV` is `CLD_DUMPED` where `SIGKILL` is `CLD_KILLED`.
/// assert_eq!(exit_chld(-11, true), (CLD_DUMPED, 11));
/// // The same signal for a process that turned its dumpable off is not.
/// assert_eq!(exit_chld(-11, false), (CLD_KILLED, 11));
/// // The same number, two meanings: `si_status` is the exit code for an exit
/// // and the signal for a death, so `si_code` is the field to branch on.
/// assert_eq!(exit_chld(9, false).1, exit_chld(-9, false).1);
/// assert_ne!(exit_chld(9, false).0, exit_chld(-9, false).0);
/// ```
pub fn exit_chld(code: isize, dumped: bool) -> (i32, i32) {
    if code < 0 {
        let sig = -code as i32;
        let class = if dumped { CLD_DUMPED } else { CLD_KILLED };
        (class, sig)
    } else {
        (CLD_EXITED, code as i32)
    }
}

/// Encode a death the way `wait(2)`'s `WIFEXITED`/`WTERMSIG` macros decode it.
///
/// This is `/proc/<pid>/stat`'s field 52 (`exit_code`) as well as the word
/// `wait4`/`waitid` write into `*status`: measured on a current host
/// (the q.c probe, Linux 7.2.14), a zombie whose child called
/// `exit(42)` reads `10752` in the file and `waitpid` answers the same `10752`;
/// `SIGTERM` reads `15` in both, `SIGKILL` `9`, and a core-dumping `SIGSEGV`
/// `139` (the `0x80` bit set), again the same word in both places. A live task
/// reads `0`, and so does a leader whose group has not died yet
/// (the r.c probe), so "no death recorded" and "exited 0" are
/// deliberately the same answer.
///
/// The kernel records a death by signal as the **negated** signal number,
/// because that is the shape the rest of the scheduler wants; the word Linux
/// reports is different, so the sign is what carries the distinction here.
/// `dumped` is the death path's classification, not a statement that a core
/// file was written: measured with `RLIMIT_CORE` set to zero
/// (`docs/notes/probes/probe_signalfd_chld.c`, Linux 7.2.9), a child killed by
/// `SIGSEGV` still reports `WCOREDUMP`, and the bit follows the signal *and*
/// the child's `dumpable` flag (`docs/notes/probes/probe_wcore_dumpable.c`).
/// [`exit_chld`] reads the same `dumped` value for `waitid`'s record, so a
/// `wait` reader and a `waitid` reader cannot classify one death two ways.
/// The strip is `& 0x7f` because the signal's number fits under the bit.
///
/// The spelling lives here, in the leaf, because both the `wait` handlers
/// (`src/syscall/linux/abi.rs` re-exports it) and `/proc/<pid>/stat`'s snapshot
/// (`src/sched/runtime/child_exit.rs`) need the same word; a second copy in
/// `vfs` would have been an upward edge into `syscall`, and two copies is how
/// one door starts disagreeing with the other.
/// What a `CLOCK_THREAD_CPUTIME_ID` timer's clock reads, from the three facts
/// that decide it: the creating thread's **live** counter, its final counter
/// latched when it exited, and whether it is still alive at all.
///
/// A pure function because the rule is arithmetic and policy, not a table
/// lookup, and because the case that matters cannot be reached on a machine in
/// a unit test: the creating thread has to die. Measured on Linux 7.3.4
/// (the t3.c/t4.c/disarm.c probes, `docs/notes/` §6.168):
///
/// * while the thread lives the clock is its own CPU counter - a creator that
///   burned ~60 ms fired a 30 ms timer once, and the process's own `RUSAGE_SELF`
///   was irrelevant to it;
/// * once it exits the clock **stops**: 300 ms of another thread's CPU produced
///   **0** further expiries, so it never starts counting somebody else's;
/// * and the timer is **disarmed** rather than deleted - `timer_gettime`
///   answers 0/0, `timer_delete` still succeeds, and `timer_settime` is
///   `ESRCH` because there is no reading left to build a deadline against.
///
/// `live` is `None` when the thread is gone (or its slot has been recycled,
/// which must read as gone); `latched` is the final counter, present once the
/// exit path has recorded it. A thread that is gone with nothing latched cannot
/// answer, and `None` is what the caller turns into "this clock is over" -
/// never a zero that a deadline could silently satisfy.
pub fn thread_clock_reading(live: Option<u64>, latched: Option<u64>) -> Option<u64> {
    match (live, latched) {
        // A latched reading is final: the thread is gone, and its counter can
        // never move again. It wins over a `live` slot because a recycled slot
        // would otherwise report a stranger's CPU as this clock's.
        (_, Some(final_reading)) => Some(final_reading),
        (Some(counter), None) => Some(counter),
        (None, None) => None,
    }
}

/// The longest **symlink target** Linux accepts, in bytes: `PATH_MAX - 1`.
///
/// Measured rather than read off a constant (the t.c probe, Linux
/// 7.3.4): a target of 4095 bytes is created and reads back at 4095, while 4096
/// and 4097 are `ENAMETOOLONG` (36). Two things follow, and both need this one
/// number: the door that *makes* a link may refuse a longer target, and a
/// filesystem reading a link may refuse an inode whose on-disk `size` claims
/// more - because otherwise that `size` is a length the kernel allocates at,
/// chosen by whoever wrote the image (§8.0.2's shape).
///
/// It lives in this leaf because `syscall` and `vfs` both need it and neither
/// may name the other's business; the same reason `wait_status` is here.
pub const MAX_SYMLINK_TARGET_BYTES: usize = 4095;

pub fn wait_status(code: isize, dumped: bool) -> i32 {
    if code < 0 {
        let sig = -code as i32;
        let core = if dumped { 0x80 } else { 0 };
        (sig & 0x7f) | core
    } else {
        ((code & 0xff) << 8) as i32
    }
}

/// The word `/proc/<pid>/stat`'s field 7 (`tty_nr`) carries for a controlling
/// terminal, or `0` for a process that has acquired none.
///
/// This is Linux's `new_encode_dev`, not the raw `st_rdev`. Measured on a
/// current host (the b.c probe, Linux 7.2.14): a child that did
/// `setsid` + `TIOCSCTTY` on `/dev/pts/1` - whose `st_rdev` is `0x8801`, that
/// is major 136 and minor 1 - reads `tty_nr=34817`, and `34817` is exactly
/// `(minor & 0xff) | (major << 8) | ((minor & ~0xff) << 12)`. A process that
/// never acquired a terminal reads `0`, and so does its `tpgid` read `-1`;
/// the two fields are one fact about one terminal, so a file that answers one
/// of them has to answer the other.
///
/// The encoding lives in the leaf because two layers need the same number:
/// `sched` builds the snapshot from the task's stored `ctty` device id, and
/// `vfs` renders it. A second copy would be the way `/proc` and a driver
/// started disagreeing about which terminal a number names.
pub const fn tty_nr(dev: Option<(u32, u32)>) -> u32 {
    match dev {
        Some((major, minor)) => (minor & 0xff) | (major << 8) | ((minor & !0xff) << 12),
        None => 0,
    }
}

/// `PF_FORKNOEXEC`: this task was made by `fork`/`clone` and has not `exec`ed
/// since, so it is still running its creator's image.
///
/// The three bits beside it are Linux's too, and the measurements below confirm
/// each from a different state: `PF_DUMPCORE` only for a signal that dumps,
/// `PF_SIGNALED` only for a death by signal at all, `PF_RANDOMIZE` only when the
/// machine draws layouts.
pub const PF_FORKNOEXEC: u32 = 0x0000_0040;
/// `PF_DUMPCORE`: the signal that ended this task was one that dumps core.
pub const PF_DUMPCORE: u32 = 0x0000_0200;
/// `PF_SIGNALED`: a signal, not a `return`, ended this task.
pub const PF_SIGNALED: u32 = 0x0000_0400;
/// `PF_RANDOMIZE`: this task's layout was drawn at random rather than laid at
/// fixed addresses.
pub const PF_RANDOMIZE: u32 = 0x0040_0000;

/// The bits every corpse carries and no live task does.
///
/// Measured, not looked up: the flags4.c probe under
/// `setarch -R` (which clears `PF_RANDOMIZE` and isolates the rest) read a
/// `fork` child that `_exit(0)`ed as `0x804c` while the same program running
/// read `0x0`, and a child that `execl`ed before dying read `0x800c` - so the
/// dying half, with `PF_FORKNOEXEC` taken out, is `0x800c`, three bits. The
/// same three appear for a death by `SIGTERM` (`0x840c`) and for one by
/// `SIGSEGV` (`0x864c`) and never for a live task, including one held at a
/// `SIGSTOP` (`flags5.c` read `0x0` for that).
///
/// They are reported because they are **measured**, and named for what they
/// mean to a reader of this file rather than for a Linux identifier this
/// repository cannot check: the two the older kernels call `PF_EXITING` and
/// `PF_EXITPIDONE` are the pair that says "dying" and "done dying", and the
/// third (`0x8000`) is one this measurement cannot name at all - it is in
/// every corpse and no live task, and nothing here says what else sets it. A
/// bitmask cannot spell "I do not know", so the third bit rides with the other
/// two under the honest heading: all three are Linux's word for "this task is
/// over", and `docs/notes/` §6.131 records that the third one's name is the
/// part this kernel does not know.
pub const PF_DEAD: u32 = 0x0000_800c;

/// `/proc/<pid>/stat`'s field 9, `flags`: the task-state bits this kernel can
/// answer for.
///
/// The field was a literal `0`, and no live process reads `0` on Linux
/// (the flags2.c probe, 7.2.14): a program the shell `exec`ed
/// reads `0x400000`, a `fork` child that has not `exec`ed reads `0x400040`, and
/// a corpse that died of `SIGSEGV` reads `0x40864c`. Under `setarch -R` -
/// `ADDR_NO_RANDOMIZE`, which this kernel's `personality` refuses - the same
/// three read `0x0`, `0x40` and `0x864c`, so **`PF_RANDOMIZE` is the machine's
/// layout and everything else is state the task carries either way**. That is
/// why the pin's claims are relations between two words rather than one word
/// compared to a constant: the bits a plain process carries depend on the
/// machine's ASLR setting, and the bits that say "forked, not yet `exec`ed",
/// "died of a signal", "that signal dumped core" and "this task is over" do
/// not.
///
/// Every argument is a fact this kernel tracks, and none is inferred:
///
/// - `forked_not_execed` is `Task::user_resume.is_some()`, which is exactly
///   "made by `fork`/`clone` and still holding the creator's register file";
///   `exec` takes that field, so the bit clears at the one moment Linux clears
///   it (`flags5.c`: `0x40800c` for a child that `execl`ed and exited, against
///   `0x40804c` for one that never did).
/// - `dead` is `Task::exited`, which outlives the address space for exactly as
///   long as the `/proc` file does.
/// - `signalled` and `dumped` come from the wait status already computed for
///   field 52 ([`wait_status`]): `WIFSIGNALED` is the low seven bits being
///   non-zero, `WCOREDUMP` bit 7 - so the two fields cannot disagree about how
///   the task died.
/// - `randomized` is true for every task this kernel runs: `new_layout` draws
///   all four landmarks from `crate::rand` at every `exec`.
///
/// The leaf holds it for [`tty_nr`]'s reason: `sched` builds the word and `vfs`
/// renders it, and one definition is what keeps those two agreeing.
pub const fn stat_flags(
    forked_not_execed: bool,
    dead: bool,
    signalled: bool,
    dumped: bool,
    randomized: bool,
) -> u32 {
    let mut word = 0;
    if forked_not_execed {
        word |= PF_FORKNOEXEC;
    }
    if randomized {
        word |= PF_RANDOMIZE;
    }
    if dead {
        word |= PF_DEAD;
        if signalled {
            word |= PF_SIGNALED;
            if dumped {
                word |= PF_DUMPCORE;
            }
        }
    }
    word
}

/// Which `ru_maxrss` a `struct rusage` reports for a process, in KB.
///
/// There are two books and three readers, measured on Linux 7.2.14
/// (the  probe): `RUSAGE_SELF` and `RUSAGE_THREAD` read the
/// process's own resident-set peak (`q.c`: they are equal, because the peak
/// lives on the shared signal struct and a thread has no separate one), while
/// `RUSAGE_CHILDREN` reads the **largest** peak among the children this
/// process has waited for - a MAX, so a later smaller child does not lower it
/// (`u.c`: `8204` stays `8204` after a `0`-peak child). A `wait4`/`waitid`
/// caller's struct is `RUSAGE_BOTH`: the child's own peak **MAX** the peaks of
/// the children it reaped (`r.c`: a child with a ~2060 KB own peak that reaped
/// an 8 MiB grandchild is reported `8204`). `rusage_maxrss(who, own, children)`
/// is the reader's half - `SELF`/`THREAD` take `own`, `CHILDREN` takes
/// `children`; `rusage_both(own, children)` is the wait door's.
pub const fn rusage_maxrss(own: u64, reaped_children: u64, children: bool) -> u64 {
    if children { reaped_children } else { own }
}

/// The `RUSAGE_BOTH` peak a `wait` reports: the greater of a group's own
/// resident high water and the MAX of the children it reaped. A peak is a
/// record of the past, so this is `max`, never a sum and never the current
/// resident set (the t.c probe: `ru_maxrss` stays 7900 after a
/// `munmap` while `/proc`'s `VmHWM` dips).
pub const fn rusage_both(own: u64, reaped_children: u64) -> u64 {
    if own > reaped_children {
        own
    } else {
        reaped_children
    }
}

/// Fold one reaped child's `RUSAGE_BOTH` peak into `RUSAGE_CHILDREN`. It is a
/// MAX: reporting the largest child is Linux's answer, and a later smaller one
/// must not lower it (the u.c probe).
pub const fn fold_child_maxrss(current: u64, child: u64) -> u64 {
    if child > current { child } else { current }
}

// ---------------------------------------------------------------------------
// CPU time, in the unit a caller reads it in
// ---------------------------------------------------------------------------

/// `USER_HZ`: the clock-tick rate the Linux userspace ABI speaks, whatever the
/// kernel's own timer runs at. musl hardcodes `100` and hands it to
/// `sysconf(_SC_CLK_TCK)`, and both machines this kernel serves use the generic
/// `100`, so a caller converting a tick count to seconds divides by exactly
/// this - `times(2)`, a `struct rusage` and a `SIGCHLD` record's
/// `si_utime`/`si_stime` are one unit.
pub const USER_HZ: u64 = 100;

/// Convert this kernel's internal tick count into the `USER_HZ` ticks a caller
/// reads: `ticks * USER_HZ / tick_hz`, **truncated**, one division.
///
/// Linux's own conversion is `nsec_to_clock_t` - `x * USER_HZ / NSEC_PER_SEC`,
/// truncated - and this is the same division one unit up: the machine's timer
/// runs at `tick_hz` (the PIT's `250`, the generic timer's own rate) rather than
/// at nanoseconds, and the answer a caller must get back is the same one. Every
/// field that reports CPU time goes through here, so a `times(2)` total and a
/// `SIGCHLD` record's `si_utime` cannot come to different units.
///
/// The `u128` intermediate is deliberate rather than decorative: a long uptime's
/// tick count times `USER_HZ` would wrap a `u64` for no reason, and the cost is
/// a single wide multiply. `tick_hz` is a caller-supplied machine constant
/// rather than a value read here, because this crate is a leaf and names no
/// machine (`AGENTS.md` §3's downward-only rule) - the kernel passes
/// `crate::hal::TICK_HZ`, which is never zero.
///
/// ```
/// use mpos_abi::{USER_HZ, clock_ticks_to_user_hz};
///
/// // 250 Hz internal ticks: 250 ticks is one second, 100 USER_HZ ticks.
/// assert_eq!(clock_ticks_to_user_hz(250, 250), USER_HZ);
/// // The division truncates, as Linux's does - not rounds.
/// assert_eq!(clock_ticks_to_user_hz(2, 250), 0);
/// assert_eq!(clock_ticks_to_user_hz(3, 250), 1);
/// assert_eq!(clock_ticks_to_user_hz(0, 250), 0);
/// ```
pub fn clock_ticks_to_user_hz(ticks: u64, tick_hz: u64) -> u64 {
    (ticks as u128 * USER_HZ as u128 / tick_hz as u128) as u64
}

/// The tick deadline a **wall-clock instant** names, after the boot epoch was
/// anchored at `anchor_ns` **nanoseconds**: the millisecond-and-nanosecond
/// instant a `CLOCK_REALTIME` POSIX timer asked for, measured against the tick
/// counter every deadline is kept in.
///
/// Rounded **up**, because a timer never fires before the instant it named,
/// and an instant at or before the anchor (a clock set backward past it)
/// saturates to zero - due at once, which is Linux's answer for a past
/// absolute deadline. This is the conversion `timer_settime`'s wall-clock
/// `TIMER_ABSTIME` form and `settimeofday`'s re-derivation share, so the two
/// doors cannot disagree about what an instant means (`§6.97`). The anchor is
/// nanoseconds because a `settimeofday` carries microseconds and a
/// `clock_settime` nanoseconds: a whole-second anchor would drop them.
///
/// ```
/// use mpos_abi::wall_instant_ticks;
///
/// // 250 Hz: one tick is 4 ms, and the anchor is the wall instant of boot.
/// const ANCHOR_NS: u64 = 1_700_000_000_000_000_000;
/// // The anchor itself is tick zero, and 1 ns past it is already the next
/// // tick because the deadline rounds up.
/// assert_eq!(wall_instant_ticks(ANCHOR_NS, ANCHOR_NS, 250), 0);
/// assert_eq!(wall_instant_ticks(ANCHOR_NS + 1, ANCHOR_NS, 250), 1);
/// // A tick boundary maps to itself; 30 ms is 7.5 ticks, so it rounds to 8.
/// assert_eq!(wall_instant_ticks(ANCHOR_NS + 4_000_000, ANCHOR_NS, 250), 1);
/// assert_eq!(wall_instant_ticks(ANCHOR_NS + 30_000_000, ANCHOR_NS, 250), 8);
/// // Before the anchor is a deadline the clock has already passed.
/// assert_eq!(wall_instant_ticks(ANCHOR_NS - 1, ANCHOR_NS, 250), 0);
/// ```
pub fn wall_instant_ticks(wall_ns: u64, anchor_ns: u64, tick_hz: u64) -> u64 {
    let mono_ns = wall_ns.saturating_sub(anchor_ns);
    let nanos_per_tick = (1_000_000_000 / tick_hz.max(1)).max(1);
    mono_ns.div_ceil(nanos_per_tick)
}

/// The signal numbers [`signal_dumps_core`] names, taken from the Linux
/// `signal.h` table. Named here rather than in the predicate so a reader can
/// see the set and a test can hold it to that set.
pub const SIGQUIT: i32 = 3;
pub const SIGILL: i32 = 4;
pub const SIGTRAP: i32 = 5;
pub const SIGABRT: i32 = 6;
pub const SIGBUS: i32 = 7;
pub const SIGFPE: i32 = 8;
pub const SIGSEGV: i32 = 11;
pub const SIGXCPU: i32 = 24;
pub const SIGXFSZ: i32 = 25;
pub const SIGSYS: i32 = 31;

/// `/proc/<pid>/timers`'s `notify:` word for a timer whose `sigev_notify` is
/// `SIGEV_NONE` - it only counts, and signals nobody.
pub const TIMER_NOTIFY_NONE: u8 = 0;
/// ... for `SIGEV_SIGNAL`, whose expiry is process-directed.
pub const TIMER_NOTIFY_SIGNAL: u8 = 1;
/// ... for `SIGEV_THREAD_ID`, whose expiry names one thread - `subject` is it.
pub const TIMER_NOTIFY_THREAD: u8 = 2;

/// One POSIX timer in the shape `/proc/<pid>/timers` reports it.
///
/// The record is plain data on purpose: the scheduler builds it from the timer
/// table it owns, procfs renders it, and the type lives in this leaf crate so
/// both sides - and the host tests of the rendering - name one struct rather
/// than three copies of the same four fields.
#[derive(Clone)]
pub struct TimerLine {
    /// The number `timer_create` answered with - the caller's handle.
    pub id: u32,
    /// The signal an expiry raises.
    pub signo: u8,
    /// The `union sigval` the expiry carries.
    pub value: u64,
    /// One of [`TIMER_NOTIFY_NONE`]/[`TIMER_NOTIFY_SIGNAL`]/[`TIMER_NOTIFY_THREAD`].
    pub kind: u8,
    /// The thread a `SIGEV_THREAD_ID` timer notifies, as a task id; unused by
    /// the other two kinds.
    pub subject: u64,
    /// The clock word Linux prints: the creator's clock id for a wall clock,
    /// the kernel's encoded form for a CPU clock ([`crate::timer_clock_word`]
    /// is that mapping, and §6.137 measures it).
    pub clock_word: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_flag_bits_are_the_asm_generic_values() {
        // The point of these tests is the two mistakes the header records:
        // `CLONE_NEWNS` was once spelled as `CLONE_THREAD` and `CLONE_NEWTIME`
        // as `CLONE_SETTLS`. Both are high-half vs low-half confusions, and the
        // numbers here are what Linux's `include/uapi/linux/sched.h` says,
        // measured against a running kernel's `clone` behaviour rather than the
        // man page (which does not print the values).
        assert_eq!(CLONE_VM, 0x0000_0100);
        assert_eq!(CLONE_FS, 0x0000_0200);
        assert_eq!(CLONE_FILES, 0x0000_0400);
        assert_eq!(CLONE_SIGHAND, 0x0000_0800);
        assert_eq!(CLONE_VFORK, 0x0000_4000);
        assert_eq!(CLONE_PARENT, 0x0000_8000);
        assert_eq!(CLONE_THREAD, 0x0001_0000);
        assert_eq!(CLONE_SYSVSEM, 0x0004_0000);
        assert_eq!(CLONE_SETTLS, 0x0008_0000);
        assert_eq!(CLONE_PARENT_SETTID, 0x0010_0000);
        assert_eq!(CLONE_CHILD_CLEARTID, 0x0020_0000);
        assert_eq!(CLONE_DETACHED, 0x0040_0000);
        assert_eq!(CLONE_UNTRACED, 0x0080_0000);
        assert_eq!(CLONE_CHILD_SETTID, 0x0100_0000);
        // The three `clone3(2)` bits, measured on Linux 7.2.11 by calling
        // `clone3` with each alone (`docs/notes/probes/probe_clone3d.c`).
        assert_eq!(CLONE_PIDFD, 0x0000_1000);
        assert_eq!(CLONE_CLEAR_SIGHAND, 0x0001_0000_0000);
        assert_eq!(CLONE_INTO_CGROUP, 0x0002_0000_0000);
    }

    #[test]
    fn namespace_bits_are_the_high_half_except_newtime() {
        // `CLONE_NEWTIME` sits at 0x80, inside the `CSIGNAL` byte - the one that
        // breaks the "namespaces are the high half" intuition, spelled wrong
        // once and pinned so.
        assert_eq!(CLONE_NEWTIME, 0x0000_0080);
        assert_eq!(CLONE_NEWNS, 0x0002_0000);
        assert_eq!(CLONE_NEWCGROUP, 0x0200_0000);
        assert_eq!(CLONE_NEWUTS, 0x0400_0000);
        assert_eq!(CLONE_NEWIPC, 0x0800_0000);
        assert_eq!(CLONE_NEWUSER, 0x1000_0000);
        assert_eq!(CLONE_NEWPID, 0x2000_0000);
        assert_eq!(CLONE_NEWNET, 0x4000_0000);
        assert_eq!(
            CLONE_NAMESPACES,
            CLONE_NEWTIME
                | CLONE_NEWNS
                | CLONE_NEWCGROUP
                | CLONE_NEWUTS
                | CLONE_NEWIPC
                | CLONE_NEWUSER
                | CLONE_NEWPID
                | CLONE_NEWNET
        );
    }

    #[test]
    fn the_clone_namespace_verdict_serves_its_kinds_and_refuses_whole() {
        // The rule the scheduler asks before it creates anything: the kinds whose
        // copies are wired into a child's construction are served, every other
        // kind is refused *whole* (`EOPNOTSUPP` - "present, cannot do that")
        // rather than half-served with a child that shares what its flags said it
        // got its own of, and a caller without `CAP_SYS_ADMIN` is refused `EPERM`
        // first, for any namespace word that does *not* carry `CLONE_NEWUSER`
        // (Linux's order: privilege, then what can be served).
        //
        // This pin exists because its absence was measured: the verdict landed
        // with no test of its own *and* behind a syscall-layer mask that read
        // every namespace bit as unknown, so it was code no word could reach and
        // nothing could notice (`t-clone`'s served/refused claims ran red).
        assert_eq!(clone_namespace_verdict(CLONE_NEWUTS, true), Ok(()));
        assert_eq!(clone_namespace_verdict(CLONE_NEWNS, true), Ok(()));
        assert_eq!(
            clone_namespace_verdict(CLONE_NEWUTS | CLONE_NEWNS, true),
            Ok(())
        );
        // A word asking for no namespace has nothing to decide, whatever the
        // caller holds - the byte `fork` is built from is not a namespace.
        assert_eq!(clone_namespace_verdict(0, true), Ok(()));
        assert_eq!(clone_namespace_verdict(0, false), Ok(()));
        // PID and NET are served (`sched::clone` gives the child a fresh
        // namespace when the flag is set), so the refused case moved to the
        // kinds this kernel still has no copy for - the drift a hardcoded served
        // set always has, recorded the same way in `t-caps` and `t-posix`.
        // Their unprivileged case is the lift loop below, with every other kind.
        assert_eq!(clone_namespace_verdict(CLONE_NEWPID, true), Ok(()));
        assert_eq!(clone_namespace_verdict(CLONE_NEWNET, true), Ok(()));
        // And the one word whose halves contradict each other: a thread cannot
        // be the init of a namespace its own process is not in, so this is
        // `EINVAL` - the request, not the privilege - even for a caller that
        // holds `CAP_SYS_ADMIN`.
        assert_eq!(
            clone_namespace_verdict(CLONE_THREAD | CLONE_NEWPID, true),
            Err(mpos_err::EINVAL)
        );
        // The other half of the sentence `clone(2)` writes: `CLONE_PARENT` with
        // a pid namespace is the same impossible request, and a thread-shaped
        // word has to carry `SIGHAND|VM` to get past the flag validation at all,
        // so the words below are the ones a caller would actually send.
        assert_eq!(
            clone_namespace_verdict(CLONE_PARENT | CLONE_NEWPID, true),
            Err(mpos_err::EINVAL)
        );
        assert_eq!(
            clone_namespace_verdict(CLONE_THREAD | CLONE_SIGHAND | CLONE_VM | CLONE_NEWPID, true),
            Err(mpos_err::EINVAL)
        );
        // A *thread* with a namespace of its own: Linux serves it, this kernel
        // cannot (`spawn_thread` copies the creating process's namespaces), so
        // the word is refused by name instead of being accepted and dropped -
        // which is what used to happen, silently.
        for kind in [CLONE_NEWNS, CLONE_NEWUTS, CLONE_NEWUSER] {
            assert_eq!(
                clone_namespace_verdict(CLONE_THREAD | CLONE_SIGHAND | CLONE_VM | kind, true),
                Err(mpos_err::EOPNOTSUPP),
                "{kind:#x} was accepted for a thread and then ignored"
            );
        }
        // USER is served now: `sched::clone` gives the child a fresh namespace to
        // be born in, and it needs no capability - the namespace *is* the grant -
        // so an unprivileged caller gets it too (`t-ns-user`'s child-side claims
        // pin the child's view on both machines).
        assert_eq!(clone_namespace_verdict(CLONE_NEWUSER, true), Ok(()));
        assert_eq!(clone_namespace_verdict(CLONE_NEWUSER, false), Ok(()));
        // The measured split the doc comment above describes: a word carrying
        // `CLONE_NEWUSER` has its other kinds checked against the fresh
        // namespace, so they are served to an unprivileged caller; the same kind
        // *alone* is gated on the caller's own `CAP_SYS_ADMIN`.
        // `docs/notes/probes/probe-userns10.c` is the observation.
        for kind in [CLONE_NEWUTS, CLONE_NEWNS, CLONE_NEWPID, CLONE_NEWNET] {
            assert_eq!(
                clone_namespace_verdict(CLONE_NEWUSER | kind, false),
                Ok(()),
                "CLONE_NEWUSER should lift the gate for {kind:#x}"
            );
            assert_eq!(
                clone_namespace_verdict(kind, false),
                Err(mpos_err::EPERM),
                "{kind:#x} alone should still be gated"
            );
        }
        // IPC is served too now: `clone(CLONE_NEWIPC)` moves the *child* into a
        // fresh namespace and leaves the parent's alone (measured,
        // `docs/notes/probes/probe_clone_ipc.c`, and `t-ns-ipc` pins it), so the word
        // that used to be the unserved witness here is a legal pair.
        assert_eq!(
            clone_namespace_verdict(CLONE_NEWUTS | CLONE_NEWIPC, true),
            Ok(())
        );
        assert_eq!(
            clone_namespace_verdict(CLONE_NEWUSER | CLONE_NEWIPC, false),
            Ok(()),
            "an unprivileged word carrying CLONE_NEWUSER lifts the gate for IPC too"
        );
        // The mixing story ended where the ladder did: CGROUP was the last
        // unserved witness these pins had, and it landed with the tree it
        // views (2026-10-25) - the pair that used to be refused whole is a
        // legal word now, and the unprivileged USER pair rides the same
        // lift it always did.
        assert_eq!(
            clone_namespace_verdict(CLONE_NEWIPC | CLONE_NEWCGROUP, true),
            Ok(())
        );
        assert_eq!(
            clone_namespace_verdict(CLONE_NEWUSER | CLONE_NEWCGROUP, false),
            Ok(()),
            "an unprivileged word carrying CLONE_NEWUSER lifts the gate for CGROUP too"
        );
        assert_eq!(
            clone_namespace_verdict(CLONE_NEWNS, false),
            Err(mpos_err::EPERM)
        );
    }

    #[test]
    fn ptrace_protocol_words_are_the_generic_values() {
        // Same reason as the clone bits above: the numbers are what a tracer's
        // `switch` is written against, and a wrong one is a stop read as the
        // wrong kind. They are here rather than in the x86_64 column because
        // `linux/ptrace.h` is architecture-independent.
        assert_eq!(PTRACE_O_TRACESYSGOOD, 1);
        assert_eq!(PTRACE_O_TRACEEXEC, 0x10);
        assert_eq!(PTRACE_O_EXITKILL, 0x0010_0000);
        assert_eq!(PTRACE_EVENT_NONE, 0);
        assert_eq!(PTRACE_EVENT_FORK, 1);
        assert_eq!(PTRACE_EVENT_VFORK, 2);
        assert_eq!(PTRACE_EVENT_CLONE, 3);
        assert_eq!(PTRACE_EVENT_EXEC, 4);
        assert_eq!(unwatched_events::VFORK_DONE, 5);
        assert_eq!(unwatched_events::EXIT, 6);
        assert_eq!(PTRACE_EVENT_STOP, 128);
        assert_eq!(SYSCALL_TRAP, 0x80);
    }

    #[test]
    fn default_rlimits_budgets_stack_nofile_nproc_and_sigpending() {
        let t = default_rlimits();
        assert_eq!(t.len(), RLIM_NLIMITS);
        // The finite rows are the ones a static musl binary needs to start,
        // plus the queued-signal bound, the queue budget, and the two rows
        // Linux answers `0/0` for on every ordinary process; everything else
        // reads infinity. Which rows they are is the point:
        // `asm-generic/resource.h`'s numbers, so that a caller asking for
        // RLIMIT_NOFILE gets the descriptor ceiling.
        assert_eq!(
            t[3],
            Rlimit {
                cur: 8 * 1024 * 1024,
                max: 8 * 1024 * 1024
            }
        );
        assert_eq!(
            t[6],
            Rlimit {
                cur: 4096,
                max: 4096
            }
        );
        assert_eq!(
            t[7],
            Rlimit {
                cur: 1024,
                max: MAX_NOFILE
            }
        );
        // `RLIMIT_SIGPENDING` (11) is finite on purpose: it is where the queued
        // real-time records are actually held, so a caller that reads it and
        // queues that many is told the truth. The kernel's host test
        // `rlimits_report_the_startup_defaults_and_refuse_unknown_rows` pins
        // the number to `sched::signal::RT_QUEUE_LEN`, which this leaf cannot
        // name.
        assert_eq!(t[RLIMIT_SIGPENDING], Rlimit { cur: 16, max: 16 });
        // `RLIMIT_MEMLOCK` (8) is finite for the same reason: `mlockall`'s
        // `MCL_FUTURE` and a `MAP_LOCKED` map both pin pages, so the row is
        // what bounds the family. Linux's own default is 8 MiB, measured on a
        // current host (`docs/notes/` §6.119).
        assert_eq!(
            t[RLIMIT_MEMLOCK],
            Rlimit {
                cur: 8_388_608,
                max: 8_388_608
            }
        );
        // `RLIMIT_NICE` (13) and `RLIMIT_RTPRIO` (14) read `0/0` on Linux, not
        // infinity, and the zero is the rule rather than a leftover: it is the
        // row `can_nice` reads to decide whether a caller without
        // `CAP_SYS_NICE` may raise a priority, and the row that says "no
        // realtime priority above zero without the capability". Measured on a
        // current host: `getrlimit` answers `0/0` and `setrlimit` refuses to
        // lift `RLIMIT_NICE` above it with `EPERM` (`docs/notes/` §6.94).
        assert_eq!(t[13], Rlimit { cur: 0, max: 0 });
        assert_eq!(t[14], Rlimit { cur: 0, max: 0 });
        // `RLIMIT_RSS` (5) is the row the descriptor ceiling used to sit on, and
        // nothing budgets it - the assertion that keeps the two from swapping
        // back.
        assert_eq!(
            t[5],
            Rlimit {
                cur: RLIM_INFINITY,
                max: RLIM_INFINITY
            }
        );
        assert_eq!(
            t[0],
            Rlimit {
                cur: RLIM_INFINITY,
                max: RLIM_INFINITY
            }
        );
    }

    #[test]
    fn a_childs_death_is_the_cld_pair_linux_reports() {
        // Measured with `docs/notes/probes/probe_signalfd_chld.c` on a current host:
        // a child that exits 7 is `CLD_EXITED` with `si_status` 7 through the
        // signalfd, through a handler's `siginfo_t` and through `sigtimedwait`
        // alike, and a child killed by `SIGKILL` is `CLD_KILLED` with
        // `si_status` 9.
        assert_eq!(exit_chld(7, false), (CLD_EXITED, 7));
        assert_eq!(exit_chld(-9, false), (CLD_KILLED, 9));
        // The same number, two meanings: `si_status` is the exit code for an
        // exit and the *signal* for a death, so a caller that reads the status
        // alone cannot tell "exited 9" from "killed by 9" - which is the whole
        // reason `si_code` is the field to branch on.
        assert_eq!(exit_chld(9, false).1, exit_chld(-9, false).1);
        assert_ne!(exit_chld(9, false).0, exit_chld(-9, false).0);
        assert_eq!((CLD_EXITED, CLD_KILLED), (1, 2));
    }

    #[test]
    fn a_core_dumping_signal_is_cld_dumped_not_cld_killed() {
        // The exact set, measured with `docs/notes/probes/probe_coredump_signals.c` on
        // a current host (Linux 7.2.9) - every signal whose default action ends
        // a task, walked one at a time through both `wait4`'s `WCOREDUMP` bit
        // and `waitid`'s `si_code`, RLIMIT_CORE at 0 throughout. The table below
        // is the whole standard set, so a signal wrongly added to (or dropped
        // from) `signal_dumps_core` fails here rather than in the sweep.
        let core = [
            SIGQUIT, SIGILL, SIGTRAP, SIGABRT, SIGBUS, SIGFPE, SIGSEGV, SIGXCPU, SIGXFSZ, SIGSYS,
        ];
        for sig in 1i32..=31 {
            let dumps = core.contains(&sig);
            assert_eq!(signal_dumps_core(sig), dumps, "signal {sig}");
            // The signal half alone classifies the death *when the process is
            // dumpable*; the dumpable half is the scheduler's to add, and is
            // pinned by `t-wait4`'s `PR_SET_DUMPABLE 0` case.
            assert_eq!(
                exit_chld(-(sig as isize), dumps),
                (if dumps { CLD_DUMPED } else { CLD_KILLED }, sig),
                "signal {sig}'s death record"
            );
        }
        // The dumpable gate: the *same* signal is `CLD_KILLED`, not
        // `CLD_DUMPED`, when the death path says the process was not dumpable.
        assert_eq!(exit_chld(-SIGSEGV as isize, false), (CLD_KILLED, SIGSEGV));
        assert_eq!(exit_chld(-SIGSEGV as isize, true), (CLD_DUMPED, SIGSEGV));
        // A real-time signal has no dump class of its own.
        assert!(!signal_dumps_core(34));
        // An exit never becomes a dump, whatever its code - and `dumped` is
        // ignored for one.
        assert_eq!(exit_chld(3, false), (CLD_EXITED, 3));
        assert_eq!(exit_chld(3, true), (CLD_EXITED, 3));
        assert_ne!(exit_chld(3, false).0, CLD_DUMPED);
        assert_eq!(CLD_DUMPED, 3);
    }

    #[test]
    fn wait_status_is_the_word_stat_and_waitpid_agree_on() {
        // §6.112: field 52 and `waitpid`'s status are one word. Every pair
        // below is a Linux 7.2.14 reading from the q.c probe.
        assert_eq!(wait_status(42, false), 10752); // exit(42): WEXITSTATUS 42
        assert_eq!(wait_status(-15, false), 15); // SIGTERM: WTERMSIG 15
        assert_eq!(wait_status(-9, false), 9); // SIGKILL
        assert_eq!(wait_status(-11, true), 139); // SIGSEGV + WCOREDUMP (0x80)
        assert_eq!(wait_status(-6, true), 134); // SIGABRT + WCOREDUMP
        // The core bit follows `dumped`, and a normal exit ignores it.
        assert_eq!(wait_status(-11, false), 11);
        assert_eq!(wait_status(3, true), 3 << 8);
        // A live task / a leader whose group still lives has no record and is
        // encoded as an exited-0 status, which is the `0` in the file.
        assert_eq!(wait_status(0, false), 0);
        // `WEXITSTATUS` keeps only the low byte, as Linux does.
        assert_eq!(wait_status(256, false), 0);
        assert_eq!(wait_status(257, false), 1 << 8);
    }

    #[test]
    fn tty_nr_is_the_encoded_dev_and_zero_without_a_terminal() {
        // §6.129: field 7 is Linux's `new_encode_dev`, and every number below
        // is a Linux 7.2.14 reading from the b.c probe.
        assert_eq!(tty_nr(None), 0); // no controlling terminal
        assert_eq!(tty_nr(Some((136, 1))), 34817); // /dev/pts/1, st_rdev 0x8801
        // The console both machines boot with, `(4, 64)`: major 4, minor 64
        // fits in the low byte, so the third term contributes nothing.
        assert_eq!(tty_nr(Some((4, 64))), (64) | (4 << 8));
        // A minor past 0xff splits: the low byte stays in place and the rest
        // shifts up by 12, which is the half a naive `major << 8 | minor`
        // gets wrong.
        assert_eq!(tty_nr(Some((136, 0x101))), 1 | (136 << 8) | (0x100 << 12));
        assert_eq!(tty_nr(Some((0, 0))), 0);
    }

    #[test]
    fn stat_flags_reproduces_every_word_the_host_printed() {
        // §6.131: each constant below is a Linux 7.2.14 reading from
        // the flags2.c probe and `flags3.c`, ASLR on and off.
        // A live, exec'd, single-threaded process: `0x400000` with ASLR,
        // `0x0` without, because the only bit is PF_RANDOMIZE.
        assert_eq!(stat_flags(false, false, false, false, true), 0x40_0000);
        assert_eq!(stat_flags(false, false, false, false, false), 0);
        // Forked and not yet exec'd: PF_FORKNOEXEC on top, nothing else moves.
        assert_eq!(stat_flags(true, false, false, false, true), 0x40_0040);
        assert_eq!(stat_flags(true, false, false, false, false), 0x40);
        // `fork` + `_exit(0)` under ASLR off: `0x804c` - the death bits and
        // PF_FORKNOEXEC, and no PF_SIGNALED because nothing signalled it.
        assert_eq!(stat_flags(true, true, false, false, false), 0x804c);
        // The same child after an `execl` and an exit: `0x800c`. This is the
        // pair that proves the fork bit is `user_resume` and not "is a child".
        assert_eq!(stat_flags(false, true, false, false, false), 0x800c);
        // A `fork` child killed by SIGTERM before it ever execed: `0x844c`,
        // which is the death bits, PF_SIGNALED and **also** PF_FORKNOEXEC -
        // the corpse was made by `fork` and never got to `exec`, so all three
        // facts are true of it at once.
        assert_eq!(stat_flags(true, true, true, false, false), 0x844c);
        // The same child killed by SIGSEGV: `0x864c`, PF_DUMPCORE on top of
        // PF_SIGNALED, because SIGSEGV is a signal that dumps.
        assert_eq!(stat_flags(true, true, true, true, false), 0x864c);
        // And the pair that proves the dump bit is the signal and not the
        // death: same corpse, no dump (SIGTERM), is exactly `0x200` short.
        assert_eq!(
            stat_flags(true, true, true, true, false) - stat_flags(true, true, true, false, false),
            PF_DUMPCORE
        );
        // A `SIGSTOP`ped live task reads `0x0` under ASLR off: a stop is not a
        // death, and a word that called it one would fail here.
        assert_eq!(stat_flags(false, false, false, false, false), 0);
        // The ASLR halves are the same word modulo PF_RANDOMIZE, which is what
        // makes a pin able to assert relations rather than magic constants.
        for (forked, dead, signalled, dumped) in [
            (false, false, false, false),
            (true, false, false, false),
            (false, true, false, false),
            (false, true, true, false),
            (false, true, true, true),
        ] {
            assert_eq!(
                stat_flags(forked, dead, signalled, dumped, true),
                stat_flags(forked, dead, signalled, dumped, false) | PF_RANDOMIZE
            );
        }
        // "Dumped" without "signalled" is not a state; it must not invent
        // PF_DUMPCORE on a task that returned from main.
        assert_eq!(stat_flags(false, true, false, true, false), 0x800c);
    }

    #[test]
    fn rusage_maxrss_keeps_three_readers_and_two_books_apart() {
        // The Linux readings this encodes (the q.c probe, `u.c`):
        // a fresh 8 MiB child's own peak is 8204 KB; a later 0-peak child does
        // not lower `RUSAGE_CHILDREN`; a reaper with a 1 MiB own peak and an
        // 8 MiB grandchild is reported 8204 by its parent's `wait4`.
        const OWN: u64 = 8204;
        const SMALL: u64 = 0;
        const GRANDCHILD: u64 = 8204;
        // SELF and THREAD read the group's own peak, never the children's.
        assert_eq!(rusage_maxrss(OWN, SMALL, false), OWN);
        // CHILDREN reads the children's book, even when it is smaller.
        assert_eq!(rusage_maxrss(OWN, SMALL, true), SMALL);
        // A constant zero (what this field was until §6.113) fails both.
        assert_ne!(rusage_maxrss(OWN, SMALL, false), 0);
        // The wait door is the two books' MAX, not their sum and not `own`.
        assert_eq!(rusage_both(2060, GRANDCHILD), GRANDCHILD);
        assert_eq!(rusage_both(OWN, SMALL), OWN);
        assert_ne!(rusage_both(2060, GRANDCHILD), 2060 + GRANDCHILD);
        // Folding is a MAX: a big child raises it, a later small one does not
        // lower it, so the order of reaps cannot change the answer.
        assert_eq!(fold_child_maxrss(0, OWN), OWN);
        assert_eq!(fold_child_maxrss(OWN, SMALL), OWN);
        assert_eq!(fold_child_maxrss(SMALL, OWN), OWN);
    }

    #[test]
    fn setrlimit_admits_by_the_soft_hard_and_root_rule() {
        let hard_infinity = Rlimit {
            cur: 100,
            max: RLIM_INFINITY,
        };
        // A soft above the hard is refused, whatever the caller's privilege.
        assert_eq!(
            rlimit_admit(hard_infinity, Rlimit { cur: 200, max: 100 }, true),
            Err(mpos_err::EINVAL)
        );
        // Lowering both within the standing hard is accepted.
        assert_eq!(
            rlimit_admit(hard_infinity, Rlimit { cur: 50, max: 60 }, false),
            Ok(Rlimit { cur: 50, max: 60 })
        );
        // Raising the hard ceiling past where it stands is root's alone.
        let low = Rlimit { cur: 10, max: 20 };
        assert_eq!(
            rlimit_admit(low, Rlimit { cur: 10, max: 30 }, false),
            Err(mpos_err::EPERM)
        );
        assert_eq!(
            rlimit_admit(low, Rlimit { cur: 10, max: 30 }, true),
            Ok(Rlimit { cur: 10, max: 30 })
        );
    }

    #[test]
    fn a_tick_count_converts_to_the_unit_a_caller_reads() {
        // The one conversion every CPU-time field goes through, held to Linux's
        // `nsec_to_clock_t` shape one unit up: the machine's timer rate in,
        // `USER_HZ` out, truncated. `100` is what musl hardcodes and what both
        // machines' `sysconf(_SC_CLK_TCK)` answers, so a caller dividing by it
        // must get the same unit back.
        assert_eq!(USER_HZ, 100);
        assert_eq!(clock_ticks_to_user_hz(250, 250), 100); // 250 Hz: 1 s = 100
        assert_eq!(clock_ticks_to_user_hz(500, 250), 200);
        assert_eq!(clock_ticks_to_user_hz(0, 250), 0);
        // Truncation, not rounding: 3/250 s is 1.2 USER_HZ ticks -> 1, and
        // 2/250 s is 0.8 -> 0. A `round` here is the bug this pins.
        assert_eq!(clock_ticks_to_user_hz(3, 250), 1);
        assert_eq!(clock_ticks_to_user_hz(2, 250), 0);
        // The conversion is the *machine's* rate, not a fixed multiply: a
        // 1000 Hz timer answers the same seconds from a different count.
        assert_eq!(clock_ticks_to_user_hz(1000, 1000), 100);
        assert_eq!(clock_ticks_to_user_hz(1, 1000), 0);
        // No wrap on a long uptime: a tick count whose `* USER_HZ` overflows a
        // `u64` still converts, which is the `u128` intermediate's whole job.
        assert_eq!(
            clock_ticks_to_user_hz(u64::MAX, 250),
            (u64::MAX as u128 * 100 / 250) as u64
        );
    }

    /// The symlink-target bound is Linux's measured `PATH_MAX - 1`, and the one
    /// number two layers need.
    ///
    /// A target of exactly the bound is accepted and one past it refused; the
    /// 4096 case is the one a "just use `PATH_MAX`" version gets wrong, and the
    /// 4095 case is the one this kernel refused for years by applying the
    /// 255-byte *component* cap to a whole path.
    #[test]
    fn a_symlink_target_is_bounded_by_path_max_minus_one() {
        assert_eq!(MAX_SYMLINK_TARGET_BYTES, 4095);
        assert_eq!(MAX_SYMLINK_TARGET_BYTES + 1, 4096); // PATH_MAX, refused
        // The two questions the bound answers are "may this be created" and
        // "may an inode's size be trusted", and they take the same number: a
        // filesystem cannot hold a target the door never lets in.
        let accepts = |len: usize| len <= MAX_SYMLINK_TARGET_BYTES;
        assert!(accepts(0));
        assert!(accepts(1));
        assert!(accepts(4095));
        assert!(!accepts(4096));
        assert!(!accepts(4097));
    }

    /// The thread clock's reading: live while the thread lives, final once it
    /// has exited, and **absent** - not zero - when it is gone with nothing
    /// latched.
    ///
    /// The absent case is the one that matters. A zero would be a reading a
    /// deadline can satisfy, so a timer whose clock has ended would fire; Linux
    /// disarms such a timer instead (the disarm.c probe: value and
    /// interval both 0, `timer_settime` answering `ESRCH`), and the caller needs
    /// `None` to know that is what it is looking at.
    #[test]
    fn a_thread_clock_reads_live_then_final_then_nothing() {
        // Alive: its own counter.
        assert_eq!(thread_clock_reading(Some(1_234), None), Some(1_234));
        // Gone, with the exit path's latch: the final counter, and no later
        // value can displace it.
        assert_eq!(thread_clock_reading(None, Some(9_000)), Some(9_000));
        // A **recycled slot** must not report the newcomer: the latch wins over
        // a live reading, because the live one belongs to a different thread.
        assert_eq!(thread_clock_reading(Some(55), Some(9_000)), Some(9_000));
        // Gone with nothing latched: no reading at all. Not `Some(0)`, which is
        // the answer that would arm a deadline against a dead clock.
        assert_eq!(thread_clock_reading(None, None), None);
        // And zero is a legal *live* reading - a thread that has not run yet -
        // which is why the two cases cannot share a representation.
        assert_eq!(thread_clock_reading(Some(0), None), Some(0));
        assert_ne!(thread_clock_reading(Some(0), None), None);
    }
}
