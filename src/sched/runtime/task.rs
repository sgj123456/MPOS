use super::super::SyscallFrame;
use super::ASLR_REGION_PAGES;
use super::ASLR_STACK_PAGES;
use super::CPU_SLEEPERS;
use super::FIRST_ALLOC_SLOT;
use super::ITIMER_ARMED;
use super::POSIX_TIMERS_ARMED;
use super::STACK_CANARY;
use super::STACK_ORDER;
use super::STACK_SIZE;
use super::STARTED;
use super::USER_STACK_TOP;
use super::WALL_SLEEPERS;
use super::table_mut;
/// The interrupt stack `id` will run on, for a pin that compares it with the
/// top of `id`'s stack. See [`Table::irq_stack_top_for`].
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) fn irq_top_for(id: TaskId) -> Option<usize> {
    with_table(|t| t.irq_stack_top_for(id))
}

/// The top of `id`'s kernel stack, if it has one.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) fn stack_top_of(id: TaskId) -> Option<usize> {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(Option::as_ref)?
            .stack
            .as_ref()
            .map(|s| s.top())
    })
}

/// Room left under a scheduler task's trampoline for an interrupt frame.
///
/// The frame a trap pushes is about 168 bytes on x86-64 and 336 on aarch64; the
/// reserve is well past both so the trampoline a core's scheduler resumes from
/// is never written over by an interrupt taken before its first switch.
const IRQ_FRAME_RESERVE: usize = 1024;
use super::child_exit::{drop_retired, exit_code_pending, task_entry};
use super::{SCHED_ID, is_scheduler, sched_slot};

use super::child_exit::{die_of_fatal_signal, exit_code};
use super::child_mm::{Mm, populate_in, split_cow};
use super::child_signal::{queue_signal, table_has_deliverable, take_fatal_signal};

/// How many tasks can exist at once. A hard limit rather than a grown
/// collection, for the reason given in the module docs.
///
/// **The number is a workload's, not a round number's.** It was 64, and 64 was
/// too small for the machine's own test runner: the sweep starts every program
/// as `busybox timeout -s KILL <budget> <program>`, and busybox's `timeout`
/// forks a *watchdog* child that sleeps until the budget expires and then kills
/// the program's group - so it outlives the program, by design, whenever the
/// program finishes early. Measured on the first machine with 12 wrappers and a
/// 5 s budget (the watchdog-init.sh probe): every wrapper returned 0, and
/// a `busybox timeout` child sat as its own session leader, reparented to init,
/// for the whole budget - still there 3 s after the program ended and gone 8 s
/// after a 5 s deadline. With the shipped 120 s budgets that is one held slot
/// per program for two minutes, so a lane of ~50 programs filled every slot,
/// and the sweep then answered `timeout: fork: Resource temporarily
/// unavailable` on every program after it - the honest `EAGAIN` of §6.81 rather
/// than the panic of §6.80, which is how the shape finally became visible.
///
/// 256 leaves room for that (a lane's worth of watchdogs, a program's own
/// threads, and a hand run's shells) without a grown collection: the cost is the
/// stacks, `256 × 32 KiB = 8 MiB` of the machines' 2 GiB, and the table's own
/// statics. Linux's limit is its memory; a machine whose limit is its table
/// should at least be bigger than a normal runner's playground.
pub const MAX_TASKS: usize = 256;
// The policy tracks a preferred core per slot; the two tables must not drift.
const _: () = assert!(crate::sched::policy::TRACKED_TASKS == MAX_TASKS);

/// Where each task last went to sleep, for `/proc/<pid>/stat`'s `wchan` word.
///
/// `0` is "never parked"; the rest name the primitive the task last slept in,
/// so a stuck task can say *which wait* it is in without a debugger - the one
/// question this kernel could not answer while chasing the concurrent-`exec`
/// deadlock (`docs/notes/` §7 R.9), where every candidate had to be ruled out
/// by a boot instead of by one `ps`. The ids are a closed vocabulary because
/// this is instrumentation with a shape, not a log line: see [`PARK_SITES`].
///
/// A task that parked once and is now running keeps its last site. That is
/// enough for the question (`ps` asks about tasks that are *asleep*) and it is
/// one store per park, not one per wake.
pub static PARK_SITE: [AtomicU8; MAX_TASKS] = [const { AtomicU8::new(0) }; MAX_TASKS];

/// The names behind [`PARK_SITE`]'s ids live in [`crate::sched::wchan`], which
/// is host-compiled: the table is a name table, `/proc/<pid>/wchan` serves it
/// from a machine and a host unit test checks it, and a second copy here would
/// be the drift that module exists to prevent. `/proc/<pid>/stat`'s field 35
/// still carries the *number*, because Linux's field is one.
///
/// The park site a slot last slept in, `0` for never - `wchan`'s answer.
pub fn park_site(slot: usize) -> u8 {
    PARK_SITE
        .get(slot)
        .map(|site| site.load(Ordering::Relaxed))
        .unwrap_or(0)
}

/// The last syscall each task took, by number: what a spinning task's loop is
/// calling. Written on the syscall entry path (one store), read by the
/// heartbeat - the boot's stall is a *spin* before `exec` with no image to name
/// it by (`docs/notes/` §7 R.9), and the number names the loop.
pub static LAST_SYSCALL: [AtomicU32; MAX_TASKS] = [const { AtomicU32::new(0) }; MAX_TASKS];

/// One word per slot: its tenant's generation, and whether that tenant is
/// still alive - published so that "which task is this, and is it still there?"
/// is answered **without the task table's lock**.
///
/// The lock it replaces was a genuine inversion, measured with a symbolised
/// `gdb` attach on the four-core aarch64 sweep (`t-exec-concurrent`, two cores
/// parked for ever): the ext4 block cache's `RefLock` is taken *outside* the
/// table lock by every claim, and three of the questions a claim asks about its
/// owner (`crate::sched::current`, `current_generation`, `slot_tenant`) went
/// back *into* the table lock from inside that borrow. One core therefore held
/// the cache lock and wanted the table, another held the table and wanted the
/// cache, and neither could be broken by a retry because neither side was
/// wrong about anything. Both directions are load-bearing - a waker sets its
/// condition and then needs the table lock to queue the waiter, so the
/// table-then-cache side cannot go - which leaves the identity reads to stop
/// asking the table at all.
///
/// The layout is `generation << 1 | dead`, with `0` meaning "no tenant": a
/// generation is never zero for an occupied slot (the table starts at 1), so
/// zero is free to mean empty. Bit 0 is the liveness half because the one
/// writer that does not know the generation - a task marking itself `exited`
/// from inside a `&mut` borrow of the table - can then set it with `fetch_or`
/// and leave the number alone.
///
/// Written wherever the table's own answer changes (an install, a death, a
/// release), always under the table lock, so it is a *publication* of that
/// answer rather than a second book that could disagree with it.
pub static TENANTS: [AtomicU64; MAX_TASKS] = [const { AtomicU64::new(0) }; MAX_TASKS];

/// The liveness bit of a [`TENANTS`] word: set once the tenant has exited.
const TENANT_DEAD: u64 = 1;

/// The word [`TENANTS`] holds for a tenant, from the two facts the table keeps.
const fn tenant_word(generation: u64, alive: bool) -> u64 {
    (generation << 1) | if alive { 0 } else { TENANT_DEAD }
}

/// Publish that the tenant in `slot` has exited, for a caller already holding
/// the table's own answer.
///
/// A read-modify-write rather than a store because the generation is not
/// carried here: the death sites are inside `&mut` borrows of the table that
/// cannot reach it, and the number does not change at a death anyway.
pub(crate) fn note_tenant_exited(slot: usize) {
    if let Some(word) = TENANTS.get(slot) {
        word.fetch_or(TENANT_DEAD, Ordering::Release);
    }
}

/// Publish that `slot` holds nobody, for the release pass - which walks
/// `tasks` through `iter_mut` and so cannot borrow the table again to ask.
pub(crate) fn note_tenant_released(slot: usize) {
    if let Some(word) = TENANTS.get(slot) {
        word.store(0, Ordering::Release);
    }
}

/// Record `nr` as the running task's last syscall.
pub fn note_syscall(nr: u32) {
    with_table(|t| {
        if let Some(slot) = LAST_SYSCALL.get(t.cur().0) {
            let previous = slot.swap(nr, Ordering::Relaxed);
            if let Some(prev) = PREV_SYSCALL.get(t.cur().0) {
                prev.store(previous, Ordering::Relaxed);
            }
        }
    });
}

/// The syscall a task took *before* its last one: the pair is what a spin report
/// needs to say whether a re-poll follows a read, a close or nothing at all
/// (`docs/notes/` §7 R.9).
pub static PREV_SYSCALL: [AtomicU32; MAX_TASKS] = [const { AtomicU32::new(0) }; MAX_TASKS];

/// The bare number of `slot`'s second-to-last syscall.
pub fn prev_syscall(slot: usize) -> u32 {
    PREV_SYSCALL
        .get(slot)
        .map(|cell| cell.load(Ordering::Relaxed))
        .unwrap_or(0)
}

/// The bare number of `slot`'s last syscall, `0` for none yet.
/// Record the call the running task has just entered.
pub fn enter_syscall(nr: u64, args: [usize; 6], sp: u64, pc: u64) {
    with_table(|t| {
        let slot = t.cur();
        if let Some(task) = t.tasks.get_mut(slot.0).and_then(Option::as_mut) {
            let mut words = [0u64; 6];
            for (word, arg) in words.iter_mut().zip(args) {
                *word = arg as u64;
            }
            task.syscall = Some(SyscallFrame {
                nr,
                args: words,
                sp,
                pc,
            });
        }
    });
}

/// Forget it: the call returned (or the image it ran in was replaced).
pub fn leave_syscall() {
    with_table(|t| {
        let slot = t.cur();
        if let Some(task) = t.tasks.get_mut(slot.0).and_then(Option::as_mut) {
            task.syscall = None;
        }
    });
}

/// The call `pid` is inside, or `None` for a task in ring 3.
pub fn syscall_frame_of(pid: usize) -> Option<SyscallFrame> {
    with_table(|t| {
        t.tasks
            .get(pid)
            .and_then(Option::as_ref)
            .and_then(|task| task.syscall)
    })
}

pub fn last_syscall(slot: usize) -> u32 {
    LAST_SYSCALL
        .get(slot)
        .map(|slot| slot.load(Ordering::Relaxed))
        .unwrap_or(0)
}

/// The task that holds the ext4 cache's fill scratch, and the one that holds
/// its run scratch, as slots (`usize::MAX` for "out with nobody").
///
/// The scratch is one flag cleared only by the holder's own `end_fill`/
/// `end_run`; when a boot stalls with waiters parked on it and no live task in a
/// transfer, the missing question is *whose claim outlived its return*
/// (`docs/notes/` §7 R.9). These two statics are that answer: the cache records
/// the holder where it takes the scratch and clears it where it gives it back,
/// and the heartbeat prints both beside the slot table.
pub static FILL_OWNER: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(usize::MAX);
pub static RUN_OWNER: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(usize::MAX);

/// The block mailbox's claim, mirrored for the heartbeat: whether a transfer is
/// in flight and which slot holds it. A stall where a reader waits for the
/// device while another task holds it is a cycle, and the cycle is only visible
/// if both halves are printed together (`docs/notes/` §7 R.9).
pub static BLK_BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub static BLK_WAITER: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(usize::MAX);

/// The block layer's submit/retire pair, mirrored for the heartbeat.
///
/// A transfer "submitted and never retired" is R.9's remaining shape, and the
/// pair is the reading that separates it from a submit that never happened:
/// a stall with `submits` one ahead of `retires` for a boot's worth of beats is
/// a transfer the device accepted and nobody finished (`docs/notes/` §7.9a).
pub static BLK_SUBMITS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static BLK_RETIRES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The longest a parked transfer has waited, and how many waited a long time.
///
/// `docs/notes/` §7.9f read a boot's park table and found a `udevadm` parked
/// *uninterruptibly* on `mmap` 619 times: the shape the interactive-session
/// stall was reported in. The pair below answers whether those parks are many
/// short waits or one long one - a submit and a retire can be one apart at a
/// heartbeat because one transfer is in flight, which says nothing about the
/// wait's duration. A transfer that takes a poll period is a wire that lost its
/// wake, recovered; a transfer that takes seconds is the stall.
pub static BLK_MAX_WAIT_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static BLK_SLOW_WAITS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// How long a transfer may wait before it is worth counting as slow, in ns.
const SLOW_WAIT_NS: u64 = 100_000_000;

/// Note one transfer's wait, measured from the moment it was submitted to the
/// moment it retired.
pub fn note_blk_wait(ns: u64) {
    if ns > BLK_MAX_WAIT_NS.load(Ordering::Relaxed) {
        BLK_MAX_WAIT_NS.store(ns, Ordering::Relaxed);
    }
    if ns > SLOW_WAIT_NS {
        BLK_SLOW_WAITS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Mirror the block layer's counters, each time one of them moves.
pub fn note_blk_counts(submits: u64, retires: u64) {
    BLK_SUBMITS.store(submits, Ordering::Relaxed);
    BLK_RETIRES.store(retires, Ordering::Relaxed);
}

/// Mirror the block mailbox's claim.
pub fn note_blk_mailbox(busy: bool, waiter: Option<usize>) {
    BLK_BUSY.store(busy, Ordering::Relaxed);
    BLK_WAITER.store(waiter.unwrap_or(usize::MAX), Ordering::Relaxed);
}

/// The ext4 cache's two scratch flags, mirrored here for the heartbeat: the
/// cache owns them, and a boot that stalls on one has to be readable from the
/// wire without the scheduler reaching into the filesystem (`docs/notes/` §7 R.9
/// The reading that made this necessary was a waiter asleep at
/// `ext4_scratch_wait` while the owners said none, which only a *flag* answer can
/// settle).
pub static EXT4_FILL_BUSY: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
pub static EXT4_RUN_BUSY: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Mirror the ext4 cache's scratch flags.
pub fn note_ext4_scratch(fill: bool, run: bool) {
    EXT4_FILL_BUSY.store(fill, Ordering::Relaxed);
    EXT4_RUN_BUSY.store(run, Ordering::Relaxed);
}

/// How many tasks registered on the ext4 cache's claim-waiter list, and how
/// many the list's drainer handed back. Unequal counts, with a task asleep in
/// the scratch wait and both scratch flags false, name which side of the lost
/// wake is broken: a registration the drainer never saw, or a wake handed to a
/// task that then slept anyway (`docs/notes/` §7 R.9).
pub static CLAIM_REGISTRATIONS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);
pub static CLAIM_WOKEN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Count one registration on the claim-waiter list.
pub fn note_claim_registration() {
    CLAIM_REGISTRATIONS.fetch_add(1, Ordering::Relaxed);
}

/// Count `n` waiters handed back by a claim's end.
pub fn note_claim_wake(n: usize) {
    CLAIM_WOKEN.fetch_add(n as u64, Ordering::Relaxed);
}

/// How many ext4 fill/run claims were taken and how many were given back. A pair
/// that differs by one while the claim is out is the proof that a claim was taken
/// and never ended - the fact the stall after udev-trigger needs, now that the
/// exit path says the holder did not die (`docs/notes/` §7 R.9).
pub static FILL_BEGINS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static FILL_ENDS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static RUN_BEGINS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static RUN_ENDS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Count a fill claim taken, recording when, by whom and in which syscall: the
/// heartbeat prints the outstanding claim's age, slot and syscall, so a leaked
/// claim is dated and named instead of inferred afterwards
/// (`docs/notes/` §7 R.9's intermittent leak).
pub fn note_fill_begin(slot: usize, syscall: u32) {
    FILL_BEGINS.fetch_add(1, Ordering::Relaxed);
    FILL_OUT_AT_NS.store(hal::since_boot_nanos(), Ordering::Relaxed);
    FILL_OUT_SLOT.store(slot, Ordering::Relaxed);
    FILL_OUT_SYSCALL.store(syscall, Ordering::Relaxed);
}

/// When the outstanding fill claim was taken, 0 for none.
static FILL_OUT_AT_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// The slot that took the outstanding fill claim.
static FILL_OUT_SLOT: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(usize::MAX);
/// The syscall the outstanding fill claim was taken in.
static FILL_OUT_SYSCALL: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Count a fill claim given back.
pub fn note_fill_end() {
    FILL_ENDS.fetch_add(1, Ordering::Relaxed);
    FILL_OUT_AT_NS.store(0, Ordering::Relaxed);
}

/// Count a run claim taken.
pub fn note_run_begin() {
    RUN_BEGINS.fetch_add(1, Ordering::Relaxed);
}

/// Count a run claim given back.
pub fn note_run_end() {
    RUN_ENDS.fetch_add(1, Ordering::Relaxed);
}

/// Record (or clear, with `None`) the fill scratch's holder.
pub fn note_fill_owner(slot: Option<usize>) {
    FILL_OWNER.store(slot.unwrap_or(usize::MAX), Ordering::Relaxed);
}

/// Record (or clear, with `None`) the run scratch's holder.
pub fn note_run_owner(slot: Option<usize>) {
    RUN_OWNER.store(slot.unwrap_or(usize::MAX), Ordering::Relaxed);
}

/// The fill scratch's holder, if one is recorded.
pub fn fill_owner() -> Option<usize> {
    let slot = FILL_OWNER.load(Ordering::Relaxed);
    (slot != usize::MAX).then_some(slot)
}

/// The run scratch's holder, if one is recorded.
pub fn run_owner() -> Option<usize> {
    let slot = RUN_OWNER.load(Ordering::Relaxed);
    (slot != usize::MAX).then_some(slot)
}

/// How many times each slot has parked at all: a slot parked at a claim site
/// with one registration behind it is a slot that slept **twice** - and a second
/// sleep with no re-registration is stranded (`docs/notes/` §7 R.9's last two
/// candidates).
pub static PARKS: [AtomicU32; MAX_TASKS] = [const { AtomicU32::new(0) }; MAX_TASKS];

/// How many parks `slot` has taken, in total.
pub fn parks_of(slot: usize) -> u32 {
    PARKS
        .get(slot)
        .map(|count| count.load(Ordering::Relaxed))
        .unwrap_or(0)
}

/// Record that `t`'s running task is about to sleep at `site`.
fn note_park(t: &Table, site: u8) {
    if let Some(slot) = PARK_SITE.get(t.cur().0) {
        slot.store(site, Ordering::Relaxed);
    }
}

/// [`note_park`] for a primitive entering its wait, this task's own slot.
fn note_park_current(site: u8) {
    with_table(|t| {
        note_park(t, site);
        if let Some(count) = PARKS.get(t.cur().0) {
            count.fetch_add(1, Ordering::Relaxed);
        }
    });
}

/// How often a claim's wake found its waiter asleep (`true`) or not (`false`):
/// the one pair that separates "the wake landed and the waiter slept again" from
/// "the wake found it running and its own re-check failed" (`docs/notes/` §7 R.9).
pub static CLAIM_WAKE_HITS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static CLAIM_WAKE_MISSES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Count one claim wake's result.
pub fn note_claim_wake_result(hit: bool) {
    if hit {
        CLAIM_WAKE_HITS.fetch_add(1, Ordering::Relaxed);
    } else {
        CLAIM_WAKE_MISSES.fetch_add(1, Ordering::Relaxed);
    }
}

use crate::abi::{MAX_NOFILE, RLIM_NLIMITS, Rlimit, default_rlimits, rlimit_admit};
use crate::hal;
use crate::hal::{AbiRegs, AddressSpace, Context, ContextOps, UserFrame};
use crate::mm::elf::Image;
use crate::mm::{self, PAGE_SIZE, pframe};
use crate::sched::policy::{Priority, Scheduler, TaskId};
use crate::sched::signal;
use crate::sync::spin::RefLock;
use crate::vfs::RawFd;
use crate::vfs::file::FdTable;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
/// A process's user and group identity: the real, effective and saved id of
/// each, which is the whole of what `setuid(2)`'s family manipulates, plus
/// the supplementary groups `setgroups(2)` names - what a `doas` rule for
/// `:wheel` checks membership in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    /// The real user id: who the process was started as.
    pub ruid: u32,
    /// The effective user id: who privilege checks act as. Zero is this
    /// kernel's approximation of "may set any id".
    pub euid: u32,
    /// The saved user id: who the process may raise its effective id back to.
    pub suid: u32,
    /// The filesystem user id: who a **file operation** acts as. Usually equal
    /// to [`Identity::euid`] - `setresuid`/`setuid`/`setreuid` reset it to the
    /// new effective id unconditionally, measured on a current host
    /// (the probe_fsuid.c probe, Linux 7.2.11: `setresuid(0,0,0)` with an
    /// unchanged euid still moved a `65534` fsuid back to `0`) - and moved on
    /// its own only by `setfsuid(2)`, which is the one door a program uses to
    /// look at a file as somebody else without changing its privileges.
    pub fsuid: u32,
    /// The real group id.
    pub rgid: u32,
    /// The effective group id.
    pub egid: u32,
    /// The saved group id.
    pub sgid: u32,
    /// The filesystem group id: the group half of [`Identity::fsuid`].
    pub fsgid: u32,
    /// The supplementary groups, in the order `setgroups(2)` was given them.
    /// Empty until a privileged caller names some; `getgroups(2)` reports
    /// this list and a `:group` rule in `doas.conf` matches against it.
    pub groups: Vec<u32>,
}
fn random_pages(count: usize) -> usize {
    let mut bytes = [0u8; 8];
    crate::rand::fill(&mut bytes);
    let drawn = u64::from_le_bytes(bytes) as usize;
    (drawn % count) * PAGE_SIZE
}

/// Where one program's pieces are going to go, drawn fresh at every `exec`.
///
/// Four landmarks move, and they are the ones Linux moves: where a
/// position-independent image is loaded, where its interpreter is loaded, where
/// its stack starts, and where its anonymous `mmap` region begins. What does not
/// move is a fixed-address (`ET_EXEC`) image's own address - see
/// [`ASLR_REGION_PAGES`] - and a `fork` copies every landmark rather than drawing
/// new ones, because a child that inherited its parent's memory at addresses of
/// its own had would not have inherited its parent's memory.
///
/// The interpreter is the one worth the most care. On this userland `libc` and
/// the program interpreter are the same image, so a fixed interpreter base leaves
/// every process on the machine with the same stock of return addresses and the
/// same table of function pointers - which is exactly what a write-anywhere
/// primitive reaches for. Randomising the program alone would move the thing an
/// attacker least needs to find.
///
/// The reason for all of it: anything that overwrites a pointer with a value it
/// chose needs to know where the thing it points at *is*. A layout that is the
/// same in every process on every boot answers that question once, for
/// everybody, which is why a kernel without this is a kernel where one leaked
/// pointer is a working exploit rather than one guess among thousands.
pub(crate) struct Layout {
    /// The address the image's own `vaddr`s are offsets from. Zero for an
    /// image that named where it wanted to be.
    pub(crate) bias: usize,
    /// The same, for the interpreter. Zero when the program is static.
    pub(crate) interp_bias: usize,
    /// The highest stack address the program may use, one past the top.
    pub(crate) stack_top: usize,
    /// The address the `mmap` region grows down from.
    pub(crate) mmap_top: usize,
}

/// How far a placed image reaches above the addresses it was linked with.
fn span_of(image: &Image<'_>) -> usize {
    let end = image
        .segments
        .iter()
        .map(|segment| segment.vaddr + segment.memsz)
        .max()
        .unwrap_or(0);
    pframe::align_up(end, PAGE_SIZE)
}

/// Draw a program's layout. See [`Layout`].
///
/// The order is not free: the three regions that come out of the `mmap` band are
/// stacked against each other - the `mmap` region's start, then the interpreter
/// below it, then the program below that - with an independent draw between each
/// pair. Two programs of the same size therefore start at addresses that differ
/// by a random amount, and no draw can put one region on top of another. Placing
/// them that way also means the top of a placed image is always below
/// `MMAP_BASE`, so no amount of bias can walk a program's pages up into the
/// kernel half of the address space.
pub(crate) fn new_layout(image: &Image<'_>, interp: Option<&Image<'_>>) -> Layout {
    let mmap_top = crate::mm::elf::MMAP_BASE - random_pages(ASLR_REGION_PAGES);
    let mut ceiling = mmap_top;
    let interp_bias = match interp {
        Some(interp) => {
            ceiling -= random_pages(ASLR_REGION_PAGES);
            let base = ceiling.checked_sub(span_of(interp));
            if let Some(base) = base {
                ceiling = base;
            }
            base.unwrap_or(INTERP_BASE)
        }
        None => 0,
    };
    // An image too large to fit below the interpreter is left at the addresses
    // it names. That is not a weakness in the randomisation but a property of the
    // file: no placement can fit an image whose own span exceeds the band, and
    // `elf::parse` has already refused the ones that reach into the kernel half.
    let bias = if image.pie {
        ceiling -= random_pages(ASLR_REGION_PAGES);
        ceiling.saturating_sub(span_of(image))
    } else {
        0
    };
    Layout {
        bias,
        interp_bias,
        stack_top: USER_STACK_TOP - random_pages(ASLR_STACK_PAGES),
        mmap_top,
    }
}

// The resource-limit table's type and startup values live with the syscall
// layer (which is host-compiled and tests them); the scheduler only carries a
// per-task copy and reads/writes it through the accessors below.

/// The current process's limit for `resource`.
#[cfg(target_os = "none")]
pub fn current_rlimit(resource: usize) -> Option<Rlimit> {
    with_table(|t| t.task(t.cur()).rlimits.get(resource).copied())
}

/// Set the current process's limit for `resource`, applying `setrlimit`'s rule
/// against the caller's root-ness. `Err(errno)` on a refused change.
#[cfg(target_os = "none")]
pub fn set_current_rlimit(resource: usize, new: Rlimit, is_root: bool) -> Result<(), isize> {
    with_table(|t| {
        let cur = t.cur();
        let old = t.task(cur).rlimits[resource];
        match rlimit_admit(old, new, is_root) {
            Ok(v) => {
                // Linux's `do_prlimit` refuses a hard `RLIMIT_NOFILE` past
                // `fs.nr_open` with `EPERM`, before the row is written. Here
                // `MAX_NOFILE` is that door: the descriptor table is a
                // per-process store whose high-water mark one `dup2` can
                // steer, so the hard row is not allowed past its ceiling even
                // for root.
                if resource == 7 && v.max > MAX_NOFILE {
                    return Err(crate::err::EPERM);
                }
                t.task_mut(cur).rlimits[resource] = v;
                // RLIMIT_NOFILE (7 in `asm-generic/resource.h`, which is the
                // numbering a caller's `setrlimit` speaks) also caps the
                // descriptor table: keep the two in step so an fd allocation
                // refuses at the new ceiling.
                if resource == 7 {
                    let fds = t.task(cur).fds.clone();
                    fds.set_nofile(v.cur);
                }
                Ok(())
            }
            Err(e) => Err(e),
        }
    })
}

/// Whether the current task is in `SECCOMP_MODE_STRICT`, read at the syscall
/// dispatch to decide whether a non-whitelisted call is fatal.
#[cfg(target_os = "none")]
pub fn current_is_seccomp_strict() -> bool {
    with_table(|t| t.task(t.cur()).seccomp_strict)
}

/// Latch the current task into `SECCOMP_MODE_STRICT`: irreversible for its
/// life, inherited across `fork`, kept across `exec`.
#[cfg(target_os = "none")]
pub fn set_seccomp_strict() {
    with_table(|t| t.task_mut(t.cur()).seccomp_strict = true);
}

/// Whether the current task has any `SECCOMP_MODE_FILTER` program - what
/// `PR_GET_SECCOMP` reports as mode 2, and what a caller must be told if it
/// asks whether it is confined.
#[cfg(target_os = "none")]
pub fn has_seccomp_filter() -> bool {
    with_table(|t| !t.task(t.cur()).seccomp_filters.is_empty())
}

/// Install one filter on the current task.
///
/// Cumulative and irreversible, both of them Linux's rules: a thread ends up
/// running every program it has ever installed, and the *most restrictive*
/// answer among them is the one that counts. That is why this appends rather
/// than replaces - a sandboxed program installing a second, narrower filter
/// must not thereby lose the first.
#[cfg(target_os = "none")]
pub fn set_seccomp_filter(program: crate::seccomp::Program) {
    // Armed before the filter is stored, so the gate can never see the list
    // without knowing to look at it - the same ordering, and the same reason,
    // as `itimer_swap` setting `ITIMER_ARMED` before it stores the timer.
    crate::seccomp::arm();
    with_table(|t| t.task_mut(t.cur()).seccomp_filters.push(program));
}

/// Run the current task's filters over one call and answer the action to take,
/// or `None` when it has none - which is the case the gate must be able to skip
/// without touching the table at all.
///
/// The programs run under the task table's own critical section, with
/// interrupts off, because that is where the task's state is. The work is
/// bounded and it has to be: at most `MAX_INSNS` straight-line instructions over
/// a 64-byte block, no allocation, no I/O and no nested lock. A seccomp filter
/// gets no second thread to run on, on this kernel or on Linux.
#[cfg(target_os = "none")]
pub fn run_seccomp_filters(data: &[u8; crate::seccomp::DATA_BYTES]) -> Option<u32> {
    with_table(|t| {
        let filters = &t.task(t.cur()).seccomp_filters;
        if filters.is_empty() {
            return None;
        }
        // Allowed until a filter says otherwise, and the strictest answer is
        // the one taken - so a program can only ever be narrowed by adding one.
        let mut answer = crate::seccomp::RET_ALLOW;
        for program in filters {
            answer = crate::seccomp::more_restrictive(answer, program.run(data));
        }
        Some(answer)
    })
}

/// The whole limit table of `pid` (`0` = the current process), for
/// `/proc/<pid>/limits`. `None` if no such task exists.
#[cfg(target_os = "none")]
pub fn rlimits_of(pid: usize) -> Option<[Rlimit; RLIM_NLIMITS]> {
    with_table(|t| {
        let id = if pid == 0 { t.cur() } else { TaskId(pid) };
        t.tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .map(|tk| tk.rlimits)
    })
}
/// How far below the stack pointer a faulting address may be and still be a
/// push. Linux uses the same figure for the same reason: a stack frame is next
/// to `rsp`, and an address a long way below it is a wild pointer that has to
/// stay a fault rather than quietly claim pages.
pub(crate) const STACK_GROWTH_SLACK: usize = 64 * 1024;

// `ARGV_MAX` / `ARGS_BYTES_MAX` live in `policy`: the syscall layer checks
/// Where a dynamically linked program's interpreter is loaded when the layout
/// could not find it room anywhere else.
///
/// The normal answer is a drawn address, in [`Layout::interp_bias`]: this image
/// is `libc` as much as it is the loader on this userland, so an address it
/// shares with every other process is a supply of return addresses and function
/// pointers available to anything that can write a pointer anywhere. The fixed
/// one stays as the fallback for the case the draw cannot serve - an interpreter
/// too large to fit below the region the process `mmap`s from - which is a
/// property of the file rather than of the randomiser.
///
/// It cannot go at zero with the program either way: an interpreter is position
/// independent, its segments count from zero, and mapping it there would land it
/// on top of the program's own first pages.
pub(crate) const INTERP_BASE: usize = 0x0000_0000_7000_0000;

/// Why a user image refused to spawn. The syscall layer maps these onto
/// errnos; nothing here panics, because a bad path from ring 3 is not a
/// kernel bug.
#[derive(Debug, PartialEq, Eq)]
pub enum SpawnError {
    /// The bytes are not an ELF64 image this kernel can load.
    NotExecutable,
    /// The argument strings do not fit the initial stack.
    ArgsTooBig,
    /// A `#!` chain that leads back into itself.
    Loop,
    /// A descriptor the starter asked the child to be born with names nothing
    /// in the starter's own table.
    BadFd,
    /// The image asked for a program interpreter - a dynamically linked
    /// binary - and the path it named is not on the filesystem, or is not an
    /// image that can be loaded.
    NoInterpreter,
    /// The task table is full. Linux answers its own task limit the same way -
    /// `EAGAIN`, measured on a current host: a process forked 196 children
    /// before it was refused with errno 11, and after reaping them a fork
    /// answered again (the forklimit probe), because the limit is a
    /// live count rather than a permanent exhaustion.
    NoSlot,
    /// The machine has no frame left to place a page of the image in.
    ///
    /// `ENOMEM`, which is Linux's answer when an `execve` cannot allocate - and
    /// the *only* refusal here that is about the machine rather than about the
    /// image, which is why it is a variant of its own: merging it into
    /// [`Self::NotExecutable`] would tell a perfectly good program `ENOEXEC`
    /// because another one had used the memory up (`docs/notes/` §8.0.3).
    OutOfMemory,
}

/// Where a descriptor taken from the starter's table goes in the child's:
/// read `from` in the parent, install at `to` in the child. One pair is one
/// redirection, which is how a shell hands a pipe end to the program it runs.
pub type Redirect = (RawFd, RawFd);

/// One collected-death record.
#[derive(Clone)]
pub(crate) struct Retired {
    pub(crate) id: TaskId,
    pub(crate) code: isize,
    /// The pid numbers the dead process had at every level of its namespace
    /// chain, each with the identity of the namespace that gave it
    /// (`crate::sched::pid_chain_of`), outermost first.
    ///
    /// Carried for `pgid`'s reason and one more: the slot is free by the time a
    /// `wait` reads the record, so `pid_number_of` has nothing left to ask, and
    /// a `wait` must answer the number **the reader's** namespace gives - a
    /// parent one level out and a parent at the root read two different
    /// numbers for the same child. Measured on a current host inside a fresh
    /// pid namespace (`docs/notes/probes/probe_pid_numbers.c`): `fork` answers `2`,
    /// `wait4(-1)` reports `2`, and a `CLONE_NEWPID` child reads `1` to itself
    /// while its parent's `wait` reports the parent's number.
    pub(crate) numbers: alloc::vec::Vec<(u64, u32)>,
    /// The process group this task was in when it exited.
    ///
    /// Carried here rather than looked up because the slot is free by the time
    /// a `waitid(P_PGID, ...)` asks: the task is gone, and a group selector has
    /// nothing left in the table to read the answer from. Linux's zombie keeps
    /// its whole task; this kernel's record keeps the one field a selector
    /// needs.
    pub(crate) pgid: TaskId,
    /// The signal this task was born to report: the byte its `clone` carried,
    /// carried on the record for `pgid`'s reason - a `waitid` with `__WCLONE`
    /// or `__WALL` asks a *record* which kind of child died, and the task that
    /// held the answer is gone by the time it asks. See [`Task::exit_signal`].
    pub(crate) exit_signal: u8,
    /// The real user id this task ran as when it exited.
    ///
    /// Carried for the same reason `pgid` is: the slot is free by the time a
    /// record is read, and `waitid` owes the child's uid in the record it
    /// writes. Linux reports `task_uid(tsk)` - `cred->uid`, the *real* id, not
    /// the effective one - for every event class (measured on a current host:
    /// `CLD_EXITED`, `CLD_STOPPED`, `CLD_TRACED` and `CLD_CONTINUED` all carry
    /// it, while a call that faces no event at all is a cleared record
    /// instead). This kernel answered a zero here until `docs/uapi/` §5.1
    /// item 23, which is why the field is on the record rather than read from
    /// the task.
    pub(crate) uid: u32,
    /// Whether the death was one the kernel's coredump path classified -
    /// `CLD_DUMPED` in `waitid`'s record and the `WCOREDUMP` bit in `wait4`'s
    /// status word.
    ///
    /// Computed at the death and carried rather than re-derived, because it is
    /// not a fact about the exit code alone: it is the signal's default action
    /// **and** the dying process's own `dumpable` flag, and the flag is gone by
    /// the time a `wait` reads the record (the task is). See
    /// `crate::abi::exit_chld`, and `docs/notes/probes/probe_wcore_dumpable.c` beside
    /// it for the second half.
    pub(crate) dumped: bool,
    /// The CPU the dying group had used by the time it died, in internal clock
    /// ticks: its own `utime`/`stime` **plus the CPU its own reaped children
    /// folded in**.
    ///
    /// That sum is what Linux's `getrusage(p, RUSAGE_BOTH, ...)` reports for a
    /// child, which is what a `wait4`/`waitid` caller's `struct rusage` carries
    /// (measured, `docs/notes/probes/probe_wait4_rusage.c` scenario D, Linux 7.2.9: a
    /// grandchild's 200 ms lands in the reaping child's `ru_utime`, not only in
    /// the grandchild's own). Carried on the record for `uid`'s reason: the
    /// slot is free by the time a `wait` reads it, and the group's counters go
    /// with it.
    pub(crate) utime: u64,
    pub(crate) stime: u64,
    /// The context switches the dying group had taken, `(voluntary,
    /// involuntary)` - its own **plus its reaped children's**.
    ///
    /// The same sum and the same reason as `utime`/`stime`: a `wait4`/`waitid`
    /// caller's `struct rusage` carries the child's `ru_nvcsw`/`ru_nivcsw`, and
    /// the counters live on the group's `mm`, which the slot takes with it when
    /// the corpse is reaped. Read at the death beside the CPU pair, off the
    /// record when the wait answers.
    pub(crate) nvcsw: u64,
    pub(crate) nivcsw: u64,
    /// The dying group's `ru_maxrss` in KB, its own peak **plus** its reaped
    /// children's - Linux's `RUSAGE_BOTH`, what a `wait4`/`waitid` caller's
    /// `struct rusage` carries. Read off the `mm` at the death for `utime`'s
    /// reason: the slot is free by the time a `wait` reads the record, and the
    /// high-water book lives on the group's `Mm` which goes with the slot.
    /// Measured on Linux 7.2.14 (the r.c probe): a child with a
    /// ~2060 KB own peak that reaped an 8 MiB grandchild is reported `8204`.
    pub(crate) maxrss: u64,
    /// The dying group's minor faults, its own **plus** its reaped children's -
    /// what a `wait4`/`waitid` caller's `struct rusage` carries in `ru_minflt`.
    /// Off the `mm` at the death for `utime`'s reason: the counters go with the
    /// slot, and the wait reads the record afterwards
    /// (the l.c probe: a child reporting `minflt=99` moved the
    /// parent's `cminflt` by 99 and `RUSAGE_CHILDREN.ru_minflt` read the same).
    pub(crate) minflt: u64,
    /// The tracer this task died under, if any. A traced task's death is the
    /// tracer's to collect: the tracer reaps the corpse first, and only its
    /// taking releases the record to the real parent - the same
    /// release-on-reap order Linux uses. Without it, a `strace -f timeout ...
    /// fish` run reports the fish exit to `timeout` while strace still owns
    /// the body, and the two wait loops race for one record.
    pub(crate) tracer: Option<TaskId>,
    /// Whose death this was, as a **group** - the parent the dying task had at
    /// the moment it died, or `None` for a task that never had one (init, and
    /// the boot task).
    ///
    /// Carried for `uid`'s reason, and it is the one field a reader cannot
    /// reconstruct: the slot may already belong to somebody else when a `wait`
    /// reads the record, so "is this mine" asked of the *table* answers about a
    /// different task. The fault that made this field exist is a stranger's
    /// `waitpid(stale_number, WNOHANG)` collecting a death it had nothing to do
    /// with - and the real parent then answering `ECHILD` for its own child
    /// (`docs/notes/` §6.90). Linux's record lives on the task, which keeps its
    /// `parent`, so the ownership is a fact about the death rather than about
    /// the slot's current tenant.
    ///
    /// Stored as the **group** because that is the answer a wait asks: a child
    /// forked on a worker thread is the leader's to collect (`waitable`), and
    /// `parent` on a `CLONE_THREAD` task is already the group's parent
    /// (`CLONE_THREAD` implies `CLONE_PARENT`). The reparenting walk in
    /// `child_exit::exit` rewrites every live child's `parent`, so this is read
    /// after adoption and names the adopter - which is who may collect.
    pub(crate) parent: Option<TaskId>,
}

/// Exit codes, kept after the task is gone. The slot a task occupied is free
/// for reuse the moment it is reaped, but the code it exited with can still be
/// wanted - a milestone check reads it one tick later, and `wait` reads it
/// once. Reading it takes it: a code belongs to the one caller that collects
/// it.
///
/// The cap is the table's own width, not a smaller number, and the difference
/// is a lost death rather than a tidier store. A record is removed the moment
/// its slot is handed to a new tenant ([`drop_retired`] runs on every allocation
/// path), so at most one record per slot can be waiting - `MAX_TASKS` entries is
/// every death this machine can owe at once, and a record dropped before that
/// point is a death nobody can collect: `wait` for it answers `ECHILD` for ever,
/// and a caller already parked on it sleeps for ever. Measured before the cap
/// was raised (the retired probe: 40 children exited while
/// the parent slept, then one `waitpid` each): this kernel heard `32 of 40
/// deaths`, Linux `40 of 40`, and the eight it had forgotten were exactly the
/// ones evicted (`docs/notes/` §6.81).
static RETIRED: RefLock<Vec<Retired>> = RefLock::new(Vec::new());

/// Run `f` against the deaths nobody has collected yet, exclusive across cores.
///
/// The vector is private and this is the only door to it: the closure cannot
/// return a borrow, so no caller can carry a record past the call.
pub(crate) fn with_retired<R>(f: impl FnOnce(&mut Vec<Retired>) -> R) -> R {
    crate::sync::irq::with(|cs| f(&mut RETIRED.borrow(cs).borrow_mut()))
}

/// Look at the uncollected deaths without the right to change them.
pub(crate) fn read_retired<R>(f: impl FnOnce(&Vec<Retired>) -> R) -> R {
    crate::sync::irq::with(|cs| f(&RETIRED.borrow(cs).borrow()))
}
pub(crate) const RETIRED_CAP: usize = MAX_TASKS;

/// Resources an exited process held, waiting to be dropped outside the task
/// table's borrow.
///
/// [`Table::release_exited`] runs with the task table borrowed, and dropping a
/// description can wake whoever was blocked on it - which needs the table. So
/// the files are parked here and dropped by the scheduler, which is the one
/// place that holds no borrow while still running often enough that a released
/// pipe reaches its reader promptly. The namespace objects an exiting task held
/// ride the same queue for the same reason: a mount table owns
/// `Arc<dyn Inode>`s and `Arc<dyn FileSystem>`s, whose drops are filesystem
/// code and may take locks of their own.
enum Deferred {
    Files(crate::vfs::file::FileBatch),
    Namespaces(NamespaceBatch),
    /// Addresses whose robust-death wake was owed while the table was borrowed.
    ///
    /// `futex::wake` reaches the task table (`sched::wake` → `with_table`), and
    /// `release_exited` runs holding it: a second borrow inside that frame is
    /// two `&mut Table`s made from one `UnsafeCell` (`table_mut`'s door derefs
    /// on every call), which is undefined behaviour rather than a nested take
    /// the owner word can arbitrate - `t-exec-de-thread` went red alone on
    /// aarch64 with a bare `trap sig=4` before its first claim when the wake
    /// ran there. The `clear_tid` wake below predates this queue and is the
    /// same latent shape; a robust lock's waiter is what made it fire.
    RobustWake(alloc::vec::Vec<usize>),
}

/// The `nsproxy`-kind objects a task held - Linux's `exit_task_namespaces`,
/// taken at exit and dropped outside the table's borrow.
///
/// Only the kinds this kernel keeps as objects it can hand over: the mount
/// namespace (the machine's live ceiling and its mount store), the IPC
/// namespace (the other live ceiling, with its four tables), and the cgroup
/// namespace (a root path). A user namespace lives on the credentials and a pid
/// namespace on the pid, which is why Linux still resolves `ns/user` and
/// `ns/pid` for a zombie; UTS and time are small objects this kernel's doors
/// gate on the task being exited, so they are not carried here.
struct NamespaceBatch {
    mount: Option<alloc::sync::Arc<crate::vfs::mount::MountTable>>,
    ipc: Option<alloc::sync::Arc<crate::vfs::ns::IpcNs>>,
    cgroup: Option<alloc::sync::Arc<crate::vfs::ns::CgroupNs>>,
}

impl NamespaceBatch {
    fn is_empty(&self) -> bool {
        self.mount.is_none() && self.ipc.is_none() && self.cgroup.is_none()
    }
}

static RELEASE: RefLock<Vec<Deferred>> = RefLock::new(Vec::new());

/// The cross-core half of `RELEASE`'s exclusion.
///
/// `critical_section::Mutex` excludes one core: two cores in `queue_release` at
/// once both get the section and the second `borrow_mut` panics ("RefCell already
/// borrowed", measured on the second machine the moment its application
/// processors took timer interrupts). This guard is the machine-wide half. It is
/// held across `Vec::push`/`pop` only, and the allocator never takes `RELEASE`,
/// so the two locks cannot form a cycle.
static RELEASE_CROSS: mpos_spin::SpinLock<()> = mpos_spin::SpinLock::new(());

/// Park a process's descriptors for dropping outside the table's borrow.
///
/// The batch is what `FdTable::take_all` answered - blocks, not one vector - so
/// parking it costs a pointer per block and nothing that grows with how many
/// descriptors the process had open (`docs/notes/` §8.0.6).
fn queue_release(files: crate::vfs::file::FileBatch) {
    crate::sync::irq::with(|cs| {
        let _cross = RELEASE_CROSS.lock();
        RELEASE.borrow(cs).borrow_mut().push(Deferred::Files(files));
    });
}

/// Park the addresses whose robust-death wake is owed, for the reason
/// [`Deferred::RobustWake`] states: the wake needs the task table this exit
/// already holds.
fn queue_robust_wake(addresses: alloc::vec::Vec<usize>) {
    crate::sync::irq::with(|cs| {
        let _cross = RELEASE_CROSS.lock();
        RELEASE
            .borrow(cs)
            .borrow_mut()
            .push(Deferred::RobustWake(addresses));
    });
}

/// Park the namespace objects an exiting task held, for the reason
/// [`queue_release`] gives: their drops are filesystem code and must not run
/// under the task table's borrow.
fn queue_namespaces(batch: NamespaceBatch) {
    crate::sync::irq::with(|cs| {
        let _cross = RELEASE_CROSS.lock();
        RELEASE
            .borrow(cs)
            .borrow_mut()
            .push(Deferred::Namespaces(batch));
    });
}

/// Drop whatever exited processes have handed over. Called by the scheduler
/// outside its borrow of the task table.
pub(crate) fn drain_release() {
    loop {
        let next = crate::sync::irq::with(|cs| {
            let _cross = RELEASE_CROSS.lock();
            RELEASE.borrow(cs).borrow_mut().pop()
        });
        match next {
            Some(Deferred::Files(files)) => drop(files),
            Some(Deferred::Namespaces(namespaces)) => drop(namespaces),
            // Outside the borrow by construction, which is the whole reason
            // this is a queue entry: `wake` takes the table.
            Some(Deferred::RobustWake(addresses)) => {
                for address in addresses {
                    crate::sched::futex::wake_all(address);
                }
            }
            None => break,
        }
    }
}

/// `critical_section::Mutex` requires its contents to be `Send`, and the table
/// holds task bodies - `Box<dyn FnOnce()>`, which is not. On one core there is
/// nowhere to send them to, and the critical section is the only way in, so the
/// bound is met here rather than by infecting every task body with `Send`.
pub(crate) struct Shared(UnsafeCell<Table>);

unsafe impl Send for Shared {}

impl Shared {
    // Clippy sees a by-value `Table` parameter and warns that the frame is
    // ~4.5 MB. There is no frame: the only caller is the `TABLE` static's own
    // initializer (`src/sched/runtime/mod.rs`), so this is const-evaluated at
    // compile time and never entered at runtime. Allowing it here rather than
    // lowering the threshold, because the lint is right about every other
    // caller and wrong about this one (`docs/notes/` §6.204).
    #[allow(clippy::large_unopt_stack_frames)]
    pub(crate) const fn new(table: Table) -> Shared {
        Shared(UnsafeCell::new(table))
    }

    /// Dereferencing the result is sound only inside a critical section, and the
    /// `&mut` must not outlive a context switch. See the module docs.
    pub(crate) fn get(&self) -> *mut Table {
        self.0.get()
    }
}

/// A task's stack, and where it came from.
pub(crate) struct Stack {
    pub(crate) base: usize,
    pub(crate) order: usize,
}

impl Stack {
    pub(crate) fn new() -> Stack {
        let base = mm::alloc_pages(STACK_ORDER).expect("out of memory for a task stack");
        // A stack's block is its own: a base that is not a multiple of the block
        // size means the top the stack installs is not the top of a physical
        // block. The x86_64 `t-ptrace-attach` timer frame that was zeroed under
        // the tracer sat on such a stack (`docs/notes/` §8.0.25).
        assert!(
            base.is_multiple_of(PAGE_SIZE << STACK_ORDER),
            "a task stack at {base:#x} is not aligned to its own {:#x} block",
            PAGE_SIZE << STACK_ORDER
        );
        unsafe { (base as *mut u64).write_volatile(STACK_CANARY) };
        Stack {
            base,
            order: STACK_ORDER,
        }
    }

    pub(crate) fn top(&self) -> usize {
        self.base + (PAGE_SIZE << self.order)
    }
}

/// Which of the three interval timers a `setitimer` call names. The numbers
/// are the ABI's own: `ITIMER_REAL`, `ITIMER_VIRTUAL`, `ITIMER_PROF`, in
/// that order.
pub const ITIMER_REAL: usize = 0;
pub const ITIMER_VIRTUAL: usize = 1;
pub const ITIMER_PROF: usize = 2;

/// One armed interval timer: when it fires and what it reloads to.
#[derive(Clone, Copy)]
pub struct ItimerState {
    /// The reload value in ticks. A one-shot timer has none; a periodic one
    /// reloads from where it was due, so a late check skips rather than
    /// queues the periods it missed.
    pub interval_ticks: u64,
    /// The absolute tick the timer fires at, **in the clock the timer's
    /// `which` names**: the machine's wall-clock tick for `ITIMER_REAL`, the
    /// arming task's own CPU ticks for `ITIMER_VIRTUAL`/`ITIMER_PROF`.
    ///
    /// The two are different counters and a timer is only meaningful against
    /// the one it was armed on, so the choice is a field of the state rather
    /// than a rule a scan has to remember: [`Table::check_itimers`] compares
    /// this number against exactly the counter its `which` names, and the
    /// `match` on [`ItimerClock`] leaves no third arm to forget.
    pub deadline: u64,
    /// Which clock `deadline` is a tick of.
    pub clock: ItimerClock,
}

/// The counter an interval timer's deadline is measured in.
///
/// `ITIMER_REAL` is the machine's wall clock ([`crate::hal::ticks`]);
/// `ITIMER_VIRTUAL` counts the task's own user time and `ITIMER_PROF` its
/// user plus system time, both in the same tick unit the CPU accounting
/// charges (`Task::cpu_user`/`cpu_system`). Measured on Linux 7.2.14: a 100 ms
/// CPU timer fires only while the process is *spinning* - a process that
/// sleeps 300 ms with the same timer armed gets nothing, and the expiry's
/// `si_code` is `SI_KERNEL` (128) with both `_timer` words zero, exactly as
/// `ITIMER_REAL`'s is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ItimerClock {
    /// The machine's wall clock.
    Wall,
    /// The arming task's user ticks.
    TaskCpu,
    /// The arming task's user + system ticks.
    ProcessCpu,
}

impl ItimerClock {
    /// The counter this clock's deadlines are ticks of, as a snapshot.
    ///
    /// Every read of "what time is it on this timer's clock" goes through
    /// here, so the scan, `getitimer` and `setitimer` cannot disagree about
    /// which counter a deadline is.
    fn now(self, task: &Task) -> u64 {
        match self {
            Self::Wall => crate::hal::ticks(),
            Self::TaskCpu => task.cpu_user.load(Ordering::Relaxed),
            Self::ProcessCpu => task
                .cpu_user
                .load(Ordering::Relaxed)
                .saturating_add(task.cpu_system.load(Ordering::Relaxed)),
        }
    }
}

/// What `getitimer` reports about one timer: its reload value and the time
/// left on it, in ticks.
#[derive(Clone, Copy)]
pub struct ItimerSnapshot {
    pub interval_ticks: u64,
    pub remaining_ticks: u64,
}

/// How many POSIX interval timers (`timer_create`) one **process** may hold.
/// Linux bounds them by `RLIMIT_SIGPENDING` — thousands — and grows them on the
/// heap; a fixed slot count bounds the same surface by construction, and the
/// programs that real: vim keeps one. A create past the last slot answers
/// `EAGAIN`, which is the errno a caller that probes reads as "out of
/// resources" — and the message musl hands back through `timer_create`. The
/// count is the process's, not a thread's: Linux keeps the timer list on
/// `signal_struct`, so `docs/notes/` §2.11's measurement has sixteen creates in
/// one process answer 0 and this table names the fixed figure as its divergence.
pub const TIMER_SLOTS: usize = 8;

/// The `sigev_notify` values `timer_create` accepts, as the ABI numbers them.
///
/// `SIGEV_SIGNAL` is **0** and `SIGEV_NONE` is **1** - the order `linux/signal.h`
/// gives them, and the order `libc`'s linux table carries. The pair used to be
/// written the other way round here, and `abitest/lib/lin.rs` had the same
/// swap, so the two agreed with each other and disagreed with every libc: a
/// caller sending the real `SIGEV_NONE` (1) was read as `SIGEV_SIGNAL` and
/// refused `EINVAL` when its signo was left 0 (which is what a silent timer
/// does), and a caller sending the real `SIGEV_SIGNAL` (0) got a timer that
/// never fired. The migrated `t-timer-create` sends `libc::SIGEV_*` and found
/// it; the claim that 1 is the silent one and 0 the signalled one is pinned
/// beside the create.
pub const SIGEV_SIGNAL: u32 = 0;
pub const SIGEV_NONE: u32 = 1;
pub const SIGEV_THREAD_ID: u32 = 4;

/// `TIMER_ABSTIME`: `timer_settime`'s flag that names a deadline on the clock
/// rather than a delay from now.
pub const TIMER_ABSTIME: u32 = 1;

/// One POSIX interval timer: what it does when it fires, and whether it is
/// still counting.
#[derive(Clone, Copy)]
pub struct PosixTimer {
    /// The reload value in ticks, as `it_interval` spelled it. A one-shot
    /// timer has none; a periodic one reloads from where it was due, the same
    /// coalescing rule the itimers follow.
    interval_ticks: u64,
    /// The absolute tick the timer fires at. `None` is a disarmed timer —
    /// a `timer_settime` with a zero value, or a one-shot that has fired.
    /// The record stays either way: Linux keeps a timer valid until it is
    /// deleted, and `timer_gettime` of an expired one-shot answers zero.
    deadline: Option<u64>,
    /// The signal the expiry raises, in 1..=32 — 1..=31 being the range a
    /// disposition can name and 32 (`SIGRTMIN`) the number musl's
    /// `SIGEV_THREAD` helper waits on.
    signo: u8,
    /// The `union sigval` the creator asked the expiry to carry.
    value: u64,
    /// Where the signal goes: nowhere (`SIGEV_NONE`), the creating task
    /// (`SIGEV_SIGNAL`), or the named thread of the creator's group
    /// (`SIGEV_THREAD_ID`). A process-directed expiry aiming at the creator
    /// rather than "any thread that does not block it" is the one
    /// simplification this table owns, and it is spelled out on
    /// `handle_timer_create`, where its one real consumer cannot see it.
    notify: TimerNotify,
    /// Expiries that found the previous signal still pending — the live count
    /// the *record* carries as `si_overrun`/`ssi_overrun`.
    ///
    /// It is not the number `timer_getoverrun` answers, which is
    /// [`last_overrun`](Self::last_overrun): Linux keeps two counters and this
    /// struct needs both. Measured on 7.3.4 (the last.c probe):
    /// a 20 ms timer left unread for 400 ms delivered a record carrying
    /// `si_overrun` 19 while `timer_getoverrun` answered **0** at every one of
    /// four asks taken along the way, and answered 19 only *after* the record
    /// was read. So this field moves with every expiry that finds the record
    /// unread, and `last_overrun` moves only when a record is handed over.
    overrun: u32,
    /// `it_overrun_last`: the count the last **delivered** record carried,
    /// which is what `timer_getoverrun` answers. Zero while a record is still
    /// pending and zero again after an arm or a disarm, because Linux resets
    /// it there (the life2.c/rearm.c/first.c probes).
    ///
    /// The split matters more than it looks: a caller that armed a timer and
    /// asks `timer_getoverrun` before reading its first record must be told
    /// 0, not "every expiry since the timer was armed" - and the record it has
    /// not read yet is the door that carries that number.
    last_overrun: u32,
    /// The clock the deadline is measured on (`TimerClock`). A wall timer's
    /// `deadline` is a tick-counter value; a CPU-time timer's is a group CPU
    /// reading, and the two never mix.
    clock: TimerClock,
    /// The clock id the creator spelled, kept because `/proc/<pid>/timers`
    /// reports it and because a `ClockID` this table did not remember would
    /// have to be guessed from `TimerClock`, which holds only "wall or CPU"
    /// and cannot tell `CLOCK_REALTIME` from `CLOCK_TAI`.
    clock_id: i32,
    /// The boot epoch in **nanoseconds** the timer's tick `deadline` is a
    /// **wall reading** under, for an absolute wall arm: the deadline maps to
    /// the instant `anchor_ns + deadline·tick_ns`, so a settled clock
    /// re-derives it under the new anchor (Linux's `clock_was_set`). The
    /// anchor rather than the instant is what survives a periodic timer's own
    /// advances: the deadline walks in whole intervals, so it stays on the
    /// same wall grid under the anchor it was armed with. `None` for a
    /// relative arm, a monotonic absolute arm (whose tick deadline is already
    /// the instant), or a disarm.
    wall_anchor: Option<u64>,
    /// The number `timer_create` answered with - the caller's handle. Linux
    /// hands these out from a per-process counter that only ever moves
    /// forward, so a deleted timer's number is never given to the next one
    /// (measured: ids 0..4, delete 1, next create answers **5**;
    /// the t.c probe). That is why this is not the slot index:
    /// reusing the lowest free slot would hand a caller a number it has
    /// already deleted, and the handle in its hand would start naming a
    /// different timer.
    id: u32,
}

impl PosixTimer {
    /// The number `timer_create` answered with.
    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    /// The signal an expiry raises.
    pub(crate) fn signo(&self) -> u8 {
        self.signo
    }

    /// The `union sigval` an expiry carries.
    pub(crate) fn value(&self) -> u64 {
        self.value
    }

    /// Where an expiry's signal goes.
    pub(crate) fn notify(&self) -> TimerNotify {
        self.notify
    }

    /// The clock word `/proc/<pid>/timers` prints - the caller's id for a wall
    /// clock, Linux's encoded form for a CPU clock (see `abi::timer_clock_word`).
    pub(crate) fn clock_word(&self) -> i32 {
        self.clock_id
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TimerNotify {
    None,
    Signal,
    Thread(TaskId),
}

/// Which clock a POSIX timer's deadline is measured on.
///
/// Linux builds a timer **on a clock**, and the two clocks it accepts that are
/// not time in the tick sense are the CPU-time ones. `CLOCK_PROCESS_CPUTIME_ID`
/// counts the CPU the machine charged to the timer's own thread group: a timer
/// armed on it counts down while the process runs and stands still while it
/// sleeps. Measured on the host (the fire.c probe, 7.2.14) - a
/// 30 ms CPU-time timer had fired **0** times after 200 ms of `usleep` and once
/// after a CPU burn, and its `timer_gettime` remaining did not move across the
/// sleep at all. That is the whole distinction this enum carries: a wall timer's
/// deadline is against the tick counter, a CPU timer's against the group's own
/// charged ticks.
///
/// The reading is the one `clock_gettime` answers for the same id - the group's
/// own `utime + stime`, children's CPU excluded - so a caller cannot see the
/// timer's clock disagree with the clock it named (`§6.123`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TimerClock {
    /// The monotonic clock: the machine's tick counter, and the one clock an
    /// **absolute** arm can name exactly - the instant is a point on the same
    /// counter the deadline arithmetic keeps (`CLOCK_MONOTONIC`, and
    /// `CLOCK_BOOTTIME` where this machine has no suspend to tell them apart).
    Monotonic,
    /// The wall clock: an epoch over the same counter (`CLOCK_REALTIME`,
    /// `CLOCK_TAI`). A relative arm sleeps the same span; an absolute one
    /// carries the wall instant it named and is re-derived from it when
    /// `settimeofday`/`clock_settime` moves the epoch (Linux's
    /// `clock_was_set`), so a forward set can make it due at once and a
    /// backward one pushes it out.
    Wall,
    /// The owning thread group's own CPU time, in ticks, for
    /// `CLOCK_PROCESS_CPUTIME_ID`.
    Process,
    /// **One thread's** own CPU time, in ticks, for
    /// `CLOCK_THREAD_CPUTIME_ID` - and it is the **creating** thread's, not the
    /// reader's, because the timer outlives its creator.
    ///
    /// Measured on Linux 7.3.4 (the t4.c probe): a creator thread
    /// that burned ~60 ms of CPU with a 30 ms repeating timer produced **1**
    /// expiry, the process's own `RUSAGE_SELF` was irrelevant to it, and - the
    /// decisive reading - 300 ms of *main-thread* CPU after `pthread_join`
    /// produced **0** further expiries. So the clock counts that one thread and
    /// **stops** when the thread does; it never silently starts counting
    /// somebody else's CPU, which is the shape the old refusal existed to
    /// avoid.
    ///
    /// The reading is carried with the timer rather than looked up by slot
    /// because a slot is recycled: the creator's number would name a stranger
    /// after its death, which is the class AGENTS.md §5 records for pids and
    /// pidfds. `frozen` is the answer once the creator is gone.
    Thread {
        /// The creating thread's slot **and** the generation it had, so a
        /// recycled slot cannot read as the original thread.
        thread: TaskId,
        generation: u64,
        /// The creator's final CPU reading, latched when it exited. `None`
        /// while it lives, which is when the live counter is read instead.
        frozen: Option<u64>,
    },
}

impl TimerClock {
    /// The reading this clock has right now, in ticks - or `None` when the
    /// reading lives on a thread that has gone and has not been latched yet.
    ///
    /// All readings are in the same unit, which is why the deadline arithmetic
    /// needs no conversion.
    fn now(self, wall: u64, group_cpu: u64, thread_cpu: Option<u64>) -> u64 {
        match self {
            TimerClock::Monotonic | TimerClock::Wall => wall,
            TimerClock::Process => group_cpu,
            // The rule is the `abi` leaf's (`thread_clock_reading`), so the host
            // test that pins it pins the arithmetic this line uses. `None` -
            // the thread is gone and nothing was latched, which the exit path
            // makes unreachable - reads as 0 here only because `now` owes a
            // number; the doors that can say "this clock is over" ask
            // `thread_cpu.is_none()` themselves (`timer_arm`'s `ClockGone`).
            TimerClock::Thread { frozen, .. } => {
                mpos_abi::thread_clock_reading(thread_cpu, frozen).unwrap_or(0)
            }
        }
    }

    /// The thread this clock counts, if it counts one.
    fn thread(self) -> Option<(TaskId, u64)> {
        match self {
            TimerClock::Thread {
                thread, generation, ..
            } => Some((thread, generation)),
            _ => None,
        }
    }

    /// Latch the creator's final reading, if this clock counts `id`, answering
    /// whether it did. A clock that was already latched does not match twice:
    /// the first death is the one that stopped it.
    fn latch(&mut self, id: TaskId, generation: u64, reading: u64) -> bool {
        if let TimerClock::Thread {
            thread,
            generation: mine,
            frozen,
        } = self
            && *thread == id
            && *mine == generation
            && frozen.is_none()
        {
            *frozen = Some(reading);
            return true;
        }
        false
    }
}

impl PosixTimer {
    /// Whether an expiry is due, and what should happen after it.
    fn expired(&self, now: u64) -> bool {
        self.deadline.is_some_and(|d| now >= d)
    }
}

pub(crate) struct Task {
    /// Must stay put for as long as the task exists.
    pub(crate) context: Context,
    /// This task's System V semaphore undo list - the adjustments a `semop`
    /// with `SEM_UNDO` recorded, to be applied when the last holder of the list
    /// exits (`sysv_sem::UndoList`).
    ///
    /// `None` until something asks for an undo record, which is why the common
    /// case costs nothing: a program that never uses `SEM_UNDO` never allocates
    /// one. `Arc` rather than a plain `Vec` because `CLONE_SYSVSEM` is a
    /// *sharing* flag - `pthread_create` passes it, so a process's threads
    /// adjust one list, and the list is applied when the last of them exits
    /// (measured: a child forked without the flag neither sees nor applies its
    /// parent's adjustments, `docs/notes/` §6.14).
    pub(crate) sem_undo: Option<Arc<crate::sched::sysv_sem::UndoList>>,
    /// Whether the hardware floating-point registers currently hold *this*
    /// task's state - the whole of the lazy-FPU bookkeeping, and the reason
    /// `context.fpu` is not written on every switch.
    ///
    /// At most one task may have it set, and only the running one: the switch
    /// saves and clears it on the way out, and the `#NM` handler sets it when
    /// it loads an image the switch set `CR0.TS` for. A task that has never run
    /// a floating-point instruction therefore keeps `false` for its whole life
    /// and never costs either a save or a restore.
    ///
    /// Read/written only by the x86_64 lazy-FPU functions; present but inert on
    /// aarch64 (which restores FP in the context switch), so it is unused there
    /// until that machine wires its own FPU path.
    #[allow(dead_code)]
    pub(crate) fpu_live: bool,
    /// The CPU **this thread** has used, in internal clock ticks, as
    /// `(user, system)` - the pair behind `getrusage(RUSAGE_THREAD)`.
    ///
    /// A thread group's totals are `mm`'s (`Mm::cpu_all`), because `RUSAGE_SELF`
    /// and `times()` are the process's and a group's CPU is the sum of its
    /// threads'. Linux keeps both numbers, and they part company the moment a
    /// process has a second thread: measured on Linux 7.2.14
    /// (the b.c probe), a spinner thread moved `RUSAGE_SELF`'s
    /// `ru_utime` 0.033 s -> 0.046 s while `RUSAGE_THREAD` inside the joined,
    /// idle main thread stayed at 0.031 s.
    ///
    /// Charged in the same `charge_cpu` call that adds the tick to the group, so
    /// the two doors can never disagree about how many ticks there were, and
    /// they are atomics for the same reason the group's are: the charge happens
    /// in the timer interrupt, which may not allocate.
    pub(crate) cpu_user: core::sync::atomic::AtomicU64,
    pub(crate) cpu_system: core::sync::atomic::AtomicU64,
    /// The group-CPU tick at which the task's
    /// `clock_nanosleep(CLOCK_PROCESS_CPUTIME_ID)` ends, measured in the
    /// group's own `utime + stime` (`Mm::cpu_all`). The wait names a **CPU**
    /// instant, so it carries no wall deadline: a tick charged to the group
    /// crosses this number, and [`Table::check_cpu_sleeps`] wakes the task.
    /// `None` whenever the task is not parked on that clock.
    pub(crate) cpu_sleep_target: Option<u64>,
    /// The **wall-clock instant** at which the task's
    /// `clock_nanosleep(CLOCK_REALTIME/TAI, TIMER_ABSTIME)` ends, in
    /// nanoseconds since the epoch. The wait names a wall instant, so a
    /// settled clock re-derives its deadline rather than keeping the span it
    /// converted at entry: [`crate::sched::wake_wall_sleepers`] wakes it, and
    /// the loop in [`sleep_until_wall`] recomputes after the anchor moved.
    /// `None` whenever the task is not parked on a wall absolute sleep.
    pub(crate) wall_sleep: Option<u64>,
    /// The context switches **this thread** has taken, split the way
    /// `getrusage` splits them: `(voluntary, involuntary)`.
    ///
    /// A switch is voluntary when this task gave the CPU up because it could
    /// not use it - it went to sleep, parked on a deadline, waited for a
    /// device or a lock - and involuntary when the CPU was taken from it while
    /// it was still runnable: the tick preempted it, or it called
    /// `sched_yield`. Linux's rule is that one, spelled in `__schedule`'s
    /// `prev->state` test, and it is what the two names mean to every reader:
    /// `nvcsw` counts the times a program said "not now", `nivcsw` the times
    /// the machine said "not you". Measured on Linux 7.2.14
    /// (the switch.c probe, musl static): 200 `nanosleep(1ms)`
    /// moved `ru_nvcsw` by exactly +200 and `ru_nivcsw` by +0, while 200
    /// `sched_yield` moved them +0/+1 - the yield returns to the same task, so
    /// it is one switch, and it is the *involuntary* column because the task
    /// was runnable when it gave up the CPU.
    ///
    /// A group's totals are `mm`'s (`Mm::switches_all`), for the same reason
    /// its CPU is: `RUSAGE_SELF` is the process's and a group's switches are
    /// its threads'. Measured (the threadsw.c probe): a worker
    /// that slept a hundred times moved the main thread's `RUSAGE_SELF` pair
    /// 0/0 -> 101/1 while its own `RUSAGE_THREAD` read 100/0.
    ///
    /// Atomics because the charge happens in the switch path with the clock
    /// interrupt masked, which may not allocate. See
    /// [`Table::hand_over`] for where the classification is made - one place,
    /// after the caller has said where the task is going, so no reader can
    /// find a switch counted in neither column or both.
    pub(crate) nvcsw: core::sync::atomic::AtomicU64,
    pub(crate) nivcsw: core::sync::atomic::AtomicU64,
    /// How many minor faults *this thread* took - `/proc/<pid>/task/<tid>/stat`'s
    /// field 10, the thread half of [`super::child_mm::Mm::minflt`].
    ///
    /// Kept on the task for `nvcsw`'s reason and with the same measured split:
    /// on Linux 7.2.14 (the r.c probe) one worker faulting 400
    /// pages left the leader's `/proc/<pid>/stat` reading the group's 400 above
    /// its own zero, while that worker's `task/<tid>` spelling read 403 - its
    /// own. A group's figure is `Mm::minflt`; this is the per-thread one, and
    /// the two differ the moment a process has two threads.
    pub(crate) minflt: core::sync::atomic::AtomicU64,
    /// This thread's **major** faults - `task/<tid>/stat`'s field 12, the pair
    /// of [`Self::minflt`] above.
    ///
    /// The group's is `Mm::majflt`; this is the per-thread one, and the two
    /// are charged together by `child_mm::charge_fault` so a fault cannot land
    /// in one book and miss the other (`docs/BUGS.md` BUG-005).
    pub(crate) majflt: core::sync::atomic::AtomicU64,
    /// What this thread has asked the kernel to move, and how many times -
    /// `/proc/<pid>/io`'s first four lines, per thread.
    ///
    /// Linux keeps four counters and they answer four different questions:
    /// `rchar`/`wchar` are the **bytes returned to (or taken from) the caller**,
    /// and `syscr`/`syscw` are the **calls**, counted once per system call
    /// whatever the vector's length. Measured on a current host (Linux 7.2.14,
    /// the charge3.c probe, a child performing one call per round
    /// while its parent reads `/proc/<pid>/io` around it):
    ///
    /// ```text
    /// read(8) from a file           ret=8   drchar=9   dsyscr=2
    /// read(fd, buf, 0)              ret=0   drchar=1   dsyscr=2
    /// read(8) bad buffer (EFAULT)   ret=-1  drchar=1   dsyscr=2
    /// read(dir) (EISDIR)            ret=-1  drchar=1   dsyscr=2
    /// read(-1) (EBADF)              ret=-1  drchar=1   dsyscr=1
    /// readv(2 x 2 bytes)            ret=4   drchar=5   dsyscr=2
    /// write(/dev/null, 8)           ret=8   dwchar=25  dsyscw=3
    /// write(ro fd) (EBADF)          ret=-1  dwchar=17  dsyscw=2
    /// ```
    ///
    /// The `+1` on every row is the child's own `read` of its command byte, and
    /// the `+2` on `syscr` is that read plus the call under test; what matters
    /// is which rows move the *call* column and which do not. So the charge sits
    /// **after** the descriptor and mode checks and **at the point the answer is
    /// known**: `EBADF` never reaches it, while `EISDIR` and `EFAULT` do - a
    /// refused call was still a call, and Linux counts it as one. `rchar` takes
    /// the **return value**, which is why a failed read adds zero bytes but a
    /// successful one adds exactly what it returned.
    ///
    /// Atomics for `cpu_user`'s reason: the charge happens in the syscall path
    /// with interrupts maskable and must not allocate.
    pub(crate) rchar: core::sync::atomic::AtomicU64,
    pub(crate) wchar: core::sync::atomic::AtomicU64,
    pub(crate) syscr: core::sync::atomic::AtomicU64,
    pub(crate) syscw: core::sync::atomic::AtomicU64,
    /// The moment this task came into being, in `since_boot_nanos` - what
    /// `/proc/<pid>/stat`'s field 22 (`starttime`) reports, in the `USER_HZ`
    /// ticks Linux counts it in.
    ///
    /// Recorded at creation rather than derived from anything else, because
    /// nothing else knows it: a child forked late in a boot starts late, and
    /// `ps` computes a process's age as `now - btime - starttime/USER_HZ`, so a
    /// kernel that prints `0` there tells every reader its processes are as old
    /// as the machine. Measured on a current host (the p.c probe,
    /// Linux 7.2.14): two children created a second apart read field 22 `6343185`
    /// and `6343194`, i.e. one `USER_HZ` tick per centisecond of difference, and
    /// the unit is `sysconf(_SC_CLK_TCK)` = 100 - not this kernel's `TICK_HZ`
    /// (`docs/notes/` §6.104).
    pub(crate) start_nanos: u64,
    pub(crate) priority: Priority,
    /// `None` only for the boot task, whose stack belongs to the bootloader.
    pub(crate) stack: Option<Stack>,
    /// Set when the body has returned. The task is not freed here: it is running
    /// on the stack that needs freeing, so the scheduler reaps it later.
    pub(crate) exited: bool,
    /// Linux's `group_exit_code`: the code the group's **first** `exit_group`
    /// left (or the fatal signal that ended it), reused by every later thread's
    /// death so a parent's status is that code and not the last thread's own.
    pub(crate) group_exit: Option<isize>,
    /// Whether this task may be dispatched to a core other than the boot
    /// processor.
    ///
    /// False for every task the kernel and its programs create, and that is
    /// the safety property, not an optimisation: the VFS, the mount table and
    /// much else are still serialised by a *local* critical section, so a task
    /// that ran on an AP would race them. The boot turns it on for the one
    /// probe task whose whole body is an atomic store, which is how a core's
    /// own scheduler is shown picking from the ready queue without the rest of
    /// the machine moving onto that core.
    pub(crate) ap_runnable: bool,
    /// Where `fork` queued this task and where it last ran - a **preference
    /// for waking**, not a placement restriction since 2026-12-12: a task that
    /// never expressed a mask may run on every online core
    /// (`policy::may_run_within`). `u32::MAX` means "no core in particular"
    /// (a probe the boot queued for whichever application processor comes
    /// first).
    pub(crate) home_core: u32,
    /// The core this task last entered on, or `u32::MAX` before its first
    /// run - `/proc/<pid>/stat`'s field 39.
    pub(crate) last_core: u32,
    /// The cores this task may run on, as a mask of per-core slots; `u64::MAX`
    /// means "no restriction expressed yet", and placement then accepts every
    /// online core. `sched_setaffinity` writes it.
    pub(crate) affinity: u64,
    pub(crate) body: Option<Box<dyn FnOnce()>>,
    /// The ring-3 address space; `None` for tasks that only run kernel code.
    pub(crate) space: Option<AddressSpace>,
    /// Set for every task that was given a user image to run, and stays set
    /// after it exits: a zombie is still a process, and `/proc` - which has no
    /// address space of its own to look at any more - needs this to tell it
    /// from a kernel task, which never had one at all.
    pub(crate) user: bool,
    /// Set when the task has **left its thread group** - not when it exited.
    ///
    /// The two are not the same question and Linux answers them at different
    /// moments: a thread that calls `exit` (or `pthread_exit`) is gone from its
    /// group at once, while a thread an `exec` ends is unlinked by `de_thread`
    /// before the exec returns - and a **zombie leader** is still a member for
    /// as long as its group has any thread left (`delay_group_leader`). So
    /// `exited` cannot answer the group's census, and neither can "released"
    /// (a zombie gives its resources back at its exit while its slot, its
    /// identity and its corpse stay). This is the word that does: `/proc`'s
    /// `Threads:` counts members, and a group whose leader has left on the
    /// thread door reads `2` on Linux - which the first version of this kernel's
    /// count, filtered on `!exited`, read as `1`
    /// (`docs/notes/03-filesystem.md` §3.42, `t-leader-exit`).
    pub(crate) left_group: bool,
    /// Where a user task's first dispatch goes: the entry point and the stack
    /// `enter_user` hands the CPU. Kernel tasks have none.
    pub(crate) user_entry: Option<(usize, usize)>,
    /// Where a *forked* child's first dispatch goes: the parent's ring-3
    /// register file at the moment of the call, with `rax` set to zero. A
    /// child resumes mid-program rather than at the entry point, so it needs
    /// a whole register file where a freshly spawned task needs one address.
    pub(crate) user_resume: Option<UserFrame>,
    /// The thread group this task runs in: the frames behind its mappings and
    /// how many threads share them. A process with no threads has a group of
    /// one, so every task has one and nothing has to ask whether it is a
    /// thread to find its memory.
    pub(crate) mm: Arc<super::child_mm::Mm>,
    /// Where **this** task writes zero as it leaves, and which it wakes -
    /// `CLONE_CHILD_CLEARTID`, the word a libc's `pthread_join` sleeps on.
    ///
    /// Per task, and that is the whole point of it being here rather than on
    /// the `Mm` beside it. Every thread names its own address and a joiner
    /// waits on the address *its* thread named, so one word per address space
    /// was one word too few: the second `pthread_create` overwrote the first
    /// thread's address, the first thread then cleared the second's word, and
    /// the joiner of the first slept for ever on a `clone` that had already
    /// finished. Measured on the guest with two threads and a plain
    /// `pthread_join` (`docs/notes/` §4ac); Linux keeps it in `task_struct`
    /// for the same reason, and `PR_GET_TID_ADDRESS` is per thread there too.
    pub(crate) clear_tid: Option<usize>,
    /// The robust-futex list head **this task** registered with
    /// `set_robust_list`, and the list the exit walk follows.
    ///
    /// Per task for the reason [`Self::clear_tid`] above is: a libc registers
    /// one list per thread, and musl's `__thread_list_lock` shape is the one
    /// Linux's `exit_robust_list` is written for. On the `Mm` it was one head
    /// per group, so two threads registering overwrote each other and the
    /// first one out walked the second one's list - a lock the dying thread
    /// never held marked `FUTEX_OWNER_DIED` while the live one's was skipped
    /// (`docs/notes/` §6.215). A plain process's head is its own, and a
    /// forked child starts with `None` (`exit` does not inherit a registration).
    pub(crate) robust_head: core::sync::atomic::AtomicUsize,
    /// Set once this task's exit has been accounted for. The release pass runs
    /// on every reap, and a thread that left twice would take the group's count
    /// down twice - which would free memory a sibling is still using.
    pub(crate) released: bool,
    /// The thread group's id - the leader's task id. `getpid` answers this from
    /// every thread; `gettid` answers the task's own.
    pub(crate) tgid: TaskId,
    /// Signals sent to this task and not yet delivered.
    pub(crate) signals: signal::Pending,
    /// The `siginfo_t` behind each *standard* pending signal, indexed like
    /// `signals`. A standard signal is not queued, so one record per number is
    /// all the ABI implies; this is what lets a `sigqueue` payload reach the
    /// handler. Real-time signals are queued instead — see [`rtq`](Self::rtq).
    pub(crate) siginfo: [signal::SigInfo; signal::SIGINFO_SLOTS],
    /// The pending *real-time* signals, a FIFO ring: Linux queues every copy of
    /// `SIGRTMIN..=SIGRTMAX` (each with its own `si_value`), unlike a standard
    /// signal which coalesces into the slot above. The matching bit in `signals`
    /// stays set while any record for that number is still in this ring.
    pub(crate) rtq: signal::RtQueue,
    /// The signals this task has blocked with `rt_sigprocmask`. A blocked
    /// signal stays pending until it is unblocked, which is what makes a
    /// critical section able to say "not now" and be obeyed.
    pub(crate) blocked: signal::Pending,
    /// The mask a wait's temporary `sigmask` replaced, saved while the wait is
    /// in progress; `temporary_blocked` says `blocked` is that substitute and
    /// `saved_blocked` is what the syscall must restore before returning to
    /// user mode (or what a handler frame keeps as its mask).
    pub(crate) saved_blocked: signal::Pending,
    pub(crate) temporary_blocked: bool,
    /// What `rt_sigaction` recorded for this process, per signal - Linux's
    /// `sighand_struct`, shared by every thread of the group under
    /// `CLONE_SIGHAND` and copied by a `fork`. See [`signal::SignalHand`] for
    /// the measurement that says which door shares and which copies.
    pub(crate) dispositions: Arc<signal::SignalHand>,
    /// The alternate signal stack this process installed with
    /// `sigaltstack`, if it has one.
    pub(crate) alt_stack: Option<signal::AltStack>,
    /// The descriptors this task's fd numbers index. Kernel tasks share the
    /// kernel's table; a process has one of its own.
    pub(crate) fds: Arc<FdTable>,
    /// The process's filesystem context: the root absolute paths begin at, the
    /// cwd, the path that cwd was reached by, and the file-creation mask -
    /// Linux's `fs_struct`, and the one object `CLONE_FS` shares and
    /// `unshare(CLONE_FS)` splits.
    ///
    /// It is one `Arc` rather than four copied fields, and the sharing is the
    /// point rather than a tidy-up: with the four facts copied into a thread, a
    /// thread's `chdir` moved only that thread, where Linux's moves its whole
    /// process. Measured on a current host (7.2.9): a thread that `chdir`s to
    /// `/tmp` takes the creating thread's own `getcwd` with it, and only
    /// `unshare(CLONE_FS)` splits the two (`docs/notes/probes/probe_unshare_flags.c`).
    /// `crate::sched::fs` holds the object and the rule; this field is whose it
    /// is. The mount namespace is *not* in here - Linux keeps `fs_struct` and
    /// `nsproxy` apart, and so does the `fs_ns` slot below.
    pub(crate) fs: Arc<crate::sched::FsStruct>,
    /// The mount table this task resolves through - its namespace, in Linux's
    /// `nsproxy->mnt_ns`. `None` is the machine's one table (`vfs::mount::global`),
    /// which is where every task starts and what every boot step means;
    /// `unshare(CLONE_NEWNS)` replaces it with [`crate::vfs::mount::MountTable::copy`]
    /// of the current one, and `fork`/`clone` hand it on **by reference** — the
    /// child shares the parent's table until it unshares its own, exactly as the
    /// `uts` slot beside it works. A task's view of "what is mounted where" is
    /// therefore two facts held together: this table and the `root` above, which
    /// is why `current_fs_context` answers both in one call.
    pub(crate) fs_ns: Option<Arc<crate::vfs::mount::MountTable>>,
    /// The task that spawned this one in ring 3, if any. Its `wait` blocks on
    /// this task's exit; kernel-spawned tasks have none.
    pub(crate) parent: Option<TaskId>,
    /// The signal this task's `clone` was born to report - the low byte of the
    /// flag word, which is not a flag at all.
    ///
    /// It is what tells the two kinds of child apart at the *other* end: a task
    /// born to report `SIGCHLD` is a "non-clone" child, one born to report
    /// nothing (`0`) or something else is a "clone" child, and `wait`'s
    /// `__WCLONE`/`__WALL` bits choose which of the two a caller may hear
    /// ([`ChildKind`]). Kept as the byte the caller passed rather than as a
    /// boolean because the byte is also what Linux *delivers* on the death
    /// (measured: `clone(SIGTERM)` puts a `SIGTERM` with `si_code` 2 and the
    /// child's pid in the parent's queue, `docs/notes/probes/probe_wclone.c` C2) - that
    /// half is still named in `docs/uapi/` §5.2, and this field is its first
    /// half.
    ///
    /// `fork` and `vfork` are `clone(SIGCHLD)` on Linux and set it here too;
    /// a thread is given `SIGCHLD` whatever its word said, because Linux forces
    /// a thread's exit signal away (it never notifies) and this kernel's threads
    /// do retire a record for their creator - rewriting the byte there would
    /// turn every `pthread_create` into a child a default `wait` could not see.
    pub(crate) exit_signal: u8,
    /// The process group this task belongs to, named by its leader's id.
    ///
    /// It is what a terminal's interrupt is aimed at: Ctrl-C is not sent to
    /// the process reading the keyboard, it is sent to the *group* the
    /// foreground job lives in, which is why a pipeline of three programs all
    /// stop together and the shell that started them does not. A task inherits
    /// its parent's group, so `setpgid(0, 0)` in a child - which is what a
    /// shell does before `exec` - is the whole of what makes that job separate.
    pub(crate) pgid: TaskId,
    /// The session this task belongs to, named by its leader's id. Zero for
    /// tasks no `setsid` has claimed - the boot task, kernel tasks. What a
    /// session carries here is not a controlling terminal (that is `ctty`,
    /// a per-process property) but the orphan test: a process group whose
    /// members' parents all sit in other sessions - or nowhere - is a group
    /// nobody could un-stop, and stop signals are discarded for it.
    pub(crate) session: TaskId,
    /// The controlling terminal this process acquired with `TIOCSCTTY`, by
    /// device id. `/dev/tty` is a door to exactly this terminal for exactly
    /// this process, and a process that has acquired none cannot open the
    /// name at all - the answer a shell reads as "job control off". Inherited
    /// across `fork`, preserved by `exec`, lost at `setsid`.
    pub(crate) ctty: Option<(u32, u32)>,
    /// Who this process is - the real, effective and saved ids of its user
    /// and group, in that order. Root until something changes it, inherited
    /// across `fork`, preserved by `exec`.
    pub(crate) identity: Identity,
    /// The UTS namespace this task reads its names from: `uname(2)`'s `nodename`
    /// and `domainname`, and the pair `/proc/sys/kernel/{hostname,domainname}`
    /// report and write.
    ///
    /// An `Arc` rather than the two names themselves, because a namespace is
    /// something tasks *share*: a child inherits its creator's by reference and
    /// goes on reporting the same names until it asks for its own, at which
    /// point `unshare(CLONE_NEWUTS)` hands it a copy - Linux's `copy_utsname` -
    /// and the two diverge. Two owned `String`s per task would pass every test a
    /// single task can write and read like a different mechanism the first time
    /// a parent renamed itself after a `fork`. `src/uts.rs` holds the object and
    /// the rule; this field is only whose it is.
    pub(crate) uts: Arc<crate::uts::Uts>,
    /// The PID namespace this task's **own** numbers come from: what `getpid(2)`
    /// answers, and what `kill`, `wait4` and `/proc/<n>` mean when a reader in
    /// the same namespace asks about this task.
    ///
    /// Inherited by reference and *never* replaced by `unshare` - which is the
    /// point of the field below being a second one. A task that unshares keeps
    /// its number, so the namespace it already lives in must keep naming it.
    /// `crates/pidns` holds the object and the rule, `sched::pid` the two
    /// directions of the translation; this field is only whose it is.
    pub(crate) pid_ns: Arc<crate::pidns::PidNs>,
    /// The network namespace this task resolves and binds through, as the
    /// number `net` knows the stack by - `None` for the machine's own, the shape
    /// `fs_ns` above uses for "the machine's table".
    ///
    /// A *number* rather than an `Arc` of the object, and that is deliberate: the
    /// stacks live in `net`'s registry, and a `sched` holding an `Arc<NetNs>`
    /// would have to name `net` - which already names `sched` (it wakes tasks),
    /// so that would be a mutual dependency the design does not have
    /// (`ARCHITECTURE.md` §2/§3). Nothing else in the task table ever looks at it;
    /// `net` resolves it when a socket call asks.
    ///
    /// Inherited by reference across `fork`/`clone`, and given a fresh value by
    /// `clone(CLONE_NEWNET)`, which is where a namespace is *made* for a child.
    /// `unshare`/`setns` moving a live task are not served yet, and the reason is
    /// named: a socket here lives in its namespace's stack, and the registry's
    /// handles are per-stack indices, so moving a task with sockets open would
    /// let an inherited fd name a socket of the new namespace instead of its own
    /// (`docs/notes/` §6.3).
    pub(crate) net_ns: Option<u64>,
    /// The IPC namespace this task's `ipcs` objects live in, by the number the
    /// four tables key their state by.
    ///
    /// `None` is the machine's own, the value every task carries until something
    /// unshares; a real namespace is the **object**, held by `Arc`, so the last
    /// task to leave it (and the last descriptor naming it) frees the four
    /// tables' state for it (`docs/notes/` §6.16). Inherited by reference across `fork`/`clone` (measured: a
    /// child's `msgctl` finds its parent's queue), and moved by
    /// `unshare(CLONE_NEWIPC)` and by `setns` on `/proc/<pid>/ns/ipc` - unlike
    /// [`Self::net_ns`], which no live task may leave because a socket's stack
    /// is fixed at creation; an IPC object is a *copy* (a queued message, a
    /// set's counts) or a mapping whose address-space bookkeeping is the
    /// segment table's, so a task that moves keeps resolving numbers through
    /// the namespace it is in now, and an id from the old one answers `EINVAL`
    /// (measured, §6.16).
    pub(crate) ipc_ns: Option<alloc::sync::Arc<crate::vfs::ns::IpcNs>>,
    /// `PR_SET_NO_NEW_PRIVS`: whether this task has given up the right to gain
    /// privileges through `execve`, and whether it may therefore install a
    /// seccomp filter without `CAP_SYS_ADMIN`.
    ///
    /// Per thread, **inherited** by `fork`/`clone`, preserved by `exec`, and
    /// **one-way**: measured on a current host (`docs/notes/probes/probe_nnp.c`), the
    /// setter takes exactly `(1, 0, 0, 0)` - `2`, a non-zero later argument and
    /// a clearing `0` are all `EINVAL` - and the getter refuses a call whose
    /// unused arguments are not zero (a C caller that wrote `prctl(39)` and let
    /// the variadic tail be garbage gets `EINVAL`, which is how the first probe
    /// of this read "unimplemented" for half an hour).
    pub(crate) no_new_privs: bool,
    /// `PR_SET_CHILD_SUBREAPER`: whether an orphan of this task's descendants is
    /// reparented to it rather than to init.
    ///
    /// Per **process**, not per thread: `prctl` writes the group leader's slot
    /// and reads it back from there, which is Linux's `signal_struct` field in
    /// this kernel's vocabulary. Measured on a current host
    /// (`docs/notes/probes/probe_subreaper.c`): the value is a boolean (7 is stored as
    /// 1), it is **not inherited by `fork`**, it survives `exec`, and the
    /// behaviour it buys is that a grandchild whose own parent dies is reaped by
    /// the marked ancestor instead of by init.
    pub(crate) subreaper: bool,
    /// `PR_SET_PDEATHSIG`: the signal the kernel sends to this task when its
    /// parent dies, or 0 for none.
    ///
    /// Measured on a current host (`docs/notes/probes/probe_pdeathsig.c`): the value
    /// survives `execve` (a process may inherit one from the chain that started
    /// it - this sandbox's shell carries `SIGKILL`), is **cleared for the child
    /// of a `fork`**, accepts any value `0..=_NSIG` (`SIGKILL` and `SIGSTOP`
    /// included, which is why nothing filters them), and an invalid one is
    /// `EINVAL` with the old value kept. Delivered by the exit path, at the same
    /// walk that hands the dying task's children on.
    pub(crate) pdeathsig: u32,
    /// The namespace this task's **children** are created in - Linux's
    /// `nsproxy->pid_ns_for_children`.
    ///
    /// It starts as the task's own namespace, so an ordinary `fork` in a
    /// machine that never unshares is a no-op here, and `unshare(CLONE_NEWPID)`
    /// or `setns(fd, CLONE_NEWPID)` replaces **this** one only. That single
    /// sentence is the whole of "the call renumbers the caller's children and
    /// not the caller": the new namespace is empty and its first member is 1,
    /// while the task that asked for it goes on answering with the number it
    /// had. A child's `pid_ns` is its creator's value of this field, and the
    /// child is registered in that namespace **and every namespace above it**,
    /// which is what lets the parent, one level out, wait for it and find it in
    /// `/proc`.
    pub(crate) pid_ns_children: Arc<crate::pidns::PidNs>,
    /// The time namespace this task's **own** clocks come from: the offsets
    /// `CLOCK_MONOTONIC`, `CLOCK_MONOTONIC_RAW`, `CLOCK_MONOTONIC_COARSE` and
    /// `CLOCK_BOOTTIME` are read through.
    ///
    /// Inherited from the *creating* task's [`Task::time_ns_children`] - not
    /// from its `time_ns` - which is the whole mechanism of the kind: a task
    /// that `unshare(CLONE_NEWTIME)` called keeps reading its own clocks through
    /// the namespace it was already in, and only the children it makes
    /// afterwards wake up in the new one. The measured shape is that a caller's
    /// own `CLOCK_MONOTONIC` never moves, whatever it sets the offsets to
    /// (§6.3, and the probe-timens*.c probe).
    pub(crate) time_ns: Arc<crate::timens::TimeNs>,
    /// The time namespace this task's **children** are created in - Linux's
    /// `nsproxy->time_ns_for_children`.
    ///
    /// Equal to [`Task::time_ns`] until something unshares, so an ordinary task
    /// is in one namespace and creates its children in it; `unshare`/`setns`
    /// replace **this** one alone, which is the same rule
    /// [`Task::pid_ns_children`] follows and the reason `/proc/<pid>/ns` has a
    /// separate `time_for_children` name. `/proc/<pid>/timens_offsets` reads and
    /// writes *this* namespace's offsets, because they are the ones the next
    /// child will be born under - which is what makes the file useful at all.
    pub(crate) time_ns_children: Arc<crate::timens::TimeNs>,
    /// The user namespace this task's ids are read through: the table every
    /// observation of an id - `getuid`'s family, and the owner a `stat` reports
    /// - is translated by.
    ///
    /// **One field, not two.** Unlike PID and TIME, a user namespace has no
    /// children's slot: `unshare(CLONE_NEWUSER)` moves the caller into the new
    /// namespace (measured, §6.3 - the same shape `CLONE_NEWNET` has), so there
    /// is no `user_for_children` name in `/proc/<pid>/ns` and a child simply
    /// inherits the value its creator holds. The stored ids on this task are in
    /// the *parent* namespace's numbering, which is why a fresh namespace shows
    /// its own caller as [`crate::userns::NO_MAP_ID`] until the map is written.
    pub(crate) user_ns: Arc<crate::userns::UserNs>,
    /// The root of the cgroup hierarchy this task's group path is rendered
    /// from, when the task is inside a cgroup namespace: the group its
    /// creator was in at the moment `CLONE_NEWCGROUP` moved it, served by
    /// that namespace as `/`. `None` is the machine's own view - every task
    /// carries it until something unshares - and the answer then is the
    /// machine's path from the real root, exactly what a kernel without a
    /// cgroup namespace serves.
    ///
    /// A cgroup namespace is the number it was minted and the root it
    /// renders from: one object, shared by reference across `fork`/`clone`
    /// (a child that did not ask for a new one is in *this* namespace, so the
    /// number is the same namespace's) and replaced at a move.
    pub(crate) cgroup_ns: Option<alloc::sync::Arc<crate::vfs::ns::CgroupNs>>,
    /// The OOM-killer's score adjustment and the floor of it: the two numbers
    /// Linux keeps as `sig->oom_score_adj` and `sig->oom_score_adj_min`, and
    /// which `/proc/<pid>/oom_score_adj` reads and writes.
    ///
    /// Linux keeps them in the thread group's `signal_struct`; one task per
    /// process here, so they are per-task fields that behave the same way -
    /// inherited across `fork`, kept across `exec`. The floor is the point of
    /// the pair: a process may make itself as unkillable as it likes once, but
    /// going *below* what it has already asked for needs `CAP_SYS_RESOURCE`,
    /// which stops a privileged process from being talked back into the line
    /// by something it later runs. Nothing in this kernel scores a process for
    /// killing yet, so the pair is state with no policy on it - but the file
    /// has to hand back what it was given, or a write to `oom_score_adj` would
    /// read as a lie the next time anything asks.
    pub(crate) oom_score_adj: i32,
    pub(crate) oom_score_adj_min: i32,
    /// The call this task is **inside** right now, for
    /// `/proc/<pid>/syscall`.
    ///
    /// `None` is the answer Linux spells `running`: the task is in ring 3, not
    /// in a call. `Some` is set at dispatch entry and cleared when the dispatch
    /// returns, so a task parked *inside* a handler - a `read(2)` waiting on a
    /// pipe, a `wait4` on a child - keeps its record for as long as it waits,
    /// which is exactly the case the file exists for (`strace -p` asks what a
    /// process is stuck in).
    ///
    /// `execve` never returns, so its record is cleared where the image is
    /// replaced rather than at a return that never happens; `exit` needs no
    /// clear because a dead task answers the file's zombie form.
    pub(crate) syscall: Option<SyscallFrame>,
    /// The nice value, the `-20..19` number `setpriority` records and
    /// `getpriority` reports (in the raw syscall's `20-nice` encoding). Like
    /// `oom_score_adj` it is state this kernel keeps honestly rather than
    /// schedules by: the scheduler's priority *bands* are its policy and a
    /// caller cannot move a task between them, so the nice has no weight effect
    /// here (a named sub-gap) - but a program that set it and read it back must
    /// see what it set, or the call is the silent-success `NOTES.md` §4 forbids.
    /// Inherited across `fork`, kept across `exec`, as Linux keeps it.
    pub(crate) nice: i32,
    /// The block-I/O priority word `ioprio_set` records and `ioprio_get`
    /// reports: the class in the top three bits, the class data in the low
    /// thirteen (`IOPRIO_CLASS_SHIFT` 13, `IOPRIO_PRIO_MASK` 0x1fff).
    ///
    /// Kept honestly rather than scheduled by, for the same reason [`Self::nice`]
    /// is: this kernel has one disk and no I/O scheduler to weigh a class
    /// against, so the word has no effect here (a named sub-gap) - but a program
    /// that set it and read it back must see what it set. Inherited across
    /// `fork` and kept across `exec`, as Linux keeps it: measured on Linux 7.3.4
    /// (the iop3.c probe), a child reads its parent's word after
    /// a `fork`.
    ///
    /// `0` is the default and means `IOPRIO_CLASS_NONE`: a task nobody has
    /// spoken for. Measured (`iop3.c`): a fresh process reads 0, **not** the
    /// best-effort class a *group* query answers while other members are set.
    pub(crate) ioprio: u16,
    /// The process's resource limits, the `RLIMIT_*` table `getrlimit`/
    /// `setrlimit`/`prlimit64` read and write and `/proc/<pid>/limits` prints.
    /// Inherited whole across fork and exec, the way a limit belongs to the
    /// process rather than to the program it last ran.
    pub(crate) rlimits: [Rlimit; RLIM_NLIMITS],
    /// `SECCOMP_MODE_STRICT` is on for this thread: only `read`, `write`,
    /// `exit` and `sigreturn` are permitted and every other syscall is fatal
    /// (`SIGKILL`). Once set it cannot be cleared, and it survives `exec` and
    /// is inherited across `fork` - so it is a per-task latch, not a limit.
    pub(crate) seccomp_strict: bool,
    /// The `SECCOMP_MODE_FILTER` programs this thread has installed, oldest
    /// first. Cumulative the way Linux's are - a filter can be added and never
    /// taken away - and every one of them runs on every syscall, with the most
    /// restrictive answer deciding. Inherited across `fork`/`clone` and left
    /// alone by `exec`, both of which are the ABI's own rules.
    pub(crate) seccomp_filters: Vec<crate::seccomp::Program>,
    /// Per-process brk state for heap management. The frames behind the
    /// break's pages are on `user_frames` like every other frame the process
    /// owns; only the bookkeeping of *where* the break is stays here.
    pub(crate) brk_base: usize,
    pub(crate) brk_pages: usize,
    /// Per-process mmap cursor: where the next `mmap(MAP_ANONYMOUS)` that
    /// does not name an address starts looking. Each process starts where its
    /// layout drew it and only moves downward; no other process shares this.
    pub(crate) mmap_cursor: usize,
    /// One past the highest address this process's stack may use.
    ///
    /// Part of the same drawn layout as `brk_base` and `mmap_cursor`, and kept
    /// for the same reason: it is not a constant any more. Stack growth answers
    /// "is this address still mine?" with it, and a process that grew past its
    /// own top would be mapping over whatever the kernel had put below it.
    pub(crate) stack_top: usize,
    /// The path this process was started from - what `/proc/self/exe` reads
    /// through. Empty for tasks that never had an image (kernel tasks, the
    /// boot task).
    pub(crate) exe: alloc::string::String,
    /// The argument vector this process was entered with, `argv[0]` included -
    /// what `/proc/<pid>/cmdline` reads through, and the only record of it:
    /// the block was written onto the process's own stack, and once the
    /// program is running it is free to write over it.
    ///
    /// Shared rather than copied so that `fork` - which copies a whole process
    /// for a child that will usually `exec` something else in the next
    /// instruction - hands over one reference instead of cloning every string.
    /// `execve` replaces the whole vector, which drops the old one.
    pub(crate) argv: alloc::sync::Arc<alloc::vec::Vec<alloc::string::String>>,
    /// The environment the process was entered with, one `KEY=VALUE` per
    /// element - what `/proc/<pid>/environ` reads through.
    ///
    /// Kept for exactly the reasons `argv` is, and kept *only* here for the
    /// same reason: the block `execve` laid on the process's own stack is the
    /// program's to overwrite the moment it runs, so this vector is the one
    /// record of what it started with. Shared with `fork`, replaced (and the
    /// old one dropped) by `execve`.
    ///
    /// The file it feeds is not decoration. Read back as NUL-separated bytes it
    /// is how a program asks "what was I started with", and one that does is
    /// OpenRC: its `init.sh` decides whether `/proc` still needs mounting by
    /// reading `/proc/self/environ` twice under different `VAR=` values and
    /// comparing the digests. With the file absent the `[ -e ]` fails, so it
    /// concluded "not mounted" and mounted over a live procfs - `mount:
    /// mounting proc on /proc failed: Resource busy` on the Alpine boot.
    pub(crate) env: alloc::sync::Arc<alloc::vec::Vec<alloc::string::String>>,
    /// Where a child created by `clone(CLONE_CHILD_SETTID)` writes its own tid
    /// before it first runs. Zero when nothing was asked for.
    pub(crate) child_tid: usize,
    /// The thread-local storage base (FS) this task runs with. Per task, not
    /// per CPU: two processes each with their own TLS would otherwise overwrite
    /// each other's on every dispatch. `arch_prctl(ARCH_SET_FS)` and
    /// `clone(CLONE_SETTLS)` are what move it.
    pub(crate) tls: usize,
    /// The three interval timers `setitimer` arms, indexed by the ABI's
    /// `which`. All three expire: `ITIMER_REAL` against the machine's wall
    /// ticks, `ITIMER_VIRTUAL` and `ITIMER_PROF` against the task's own CPU
    /// ticks, each named by the state's [`ItimerClock`] and read through it by
    /// [`Table::check_itimers`]. Measured on Linux 7.2.14: a 100 ms CPU timer
    /// fires under a spin and never under a sleep, with `si_code` 128
    /// (`SI_KERNEL`) and no `_timer` words - the same record `ITIMER_REAL`
    /// carries.
    pub(crate) itimers: [Option<ItimerState>; 3],
    /// The POSIX interval timers `timer_create` made, indexed by the id the
    /// call answered with. The table is the **thread group's**: Linux keeps
    /// its timers on `signal_struct`, so the leader's table is the one every
    /// thread of the group reaches and the one an expiry fires from
    /// (`docs/notes/` §2.11), while a non-leader's table is never written.
    pub(crate) timers: [Option<PosixTimer>; TIMER_SLOTS],
    /// The next number [`timer_alloc`] hands out. Linux keeps this counter per
    /// process (`sig->posix_timer_id`) and only moves it forward, wrapping at
    /// `INT_MAX`; `TIMER_SLOTS` is eight, so a wrap cannot collide with a live
    /// timer here (it would take 2^32 creates) - but the counter is still the
    /// number's source, not the slot index (see `PosixTimer::id`).
    pub(crate) next_timer_id: u32,
    /// What a tracer has made of this task, if anything.
    pub(crate) trace: Tracing,
}

/// What `ptrace` has made of a task.
///
/// One field rather than half a dozen on `Task`, because a task no tracer has
/// ever touched is the overwhelmingly common case and deserves one word of "no"
/// rather than six. [`Tracing::default`] is that case exactly: untraced, no
/// options, running.
#[derive(Clone, Copy, Default)]
pub(crate) struct Tracing {
    /// The task tracing this one. Set by `PTRACE_TRACEME` from the tracee's own
    /// call and by `PTRACE_ATTACH` from the tracer's.
    ///
    /// This is the whole of the relationship: a task is traced iff something is
    /// named here, and every stop below is gated on it. It is deliberately not
    /// `parent` - a tracee is usually its tracer's child, but not always, and
    /// `PTRACE_DETACH` has to be able to take the link away without touching
    /// the family.
    pub(crate) tracer: Option<TaskId>,
    /// Whether the link was made with `PTRACE_SEIZE` rather than `PTRACE_ATTACH`
    /// or `PTRACE_TRACEME`.
    ///
    /// The difference is not bookkeeping: Linux refuses `PTRACE_INTERRUPT` on a
    /// tracee that was merely attached (`EIO`, measured - the p.c probe)
    /// and reports that pair's stop as `PTRACE_EVENT_STOP` rather than a bare
    /// `SIGTRAP`. A tracee born to a seized parent inherits the flag with the
    /// options, because that is how Linux attaches the child.
    pub(crate) seized: bool,
    /// The `PTRACE_O_*` word the tracer set with `PTRACE_SETOPTIONS`.
    pub(crate) options: usize,
    /// Where this task is stopped. `None` is a running, ready or sleeping task;
    /// `Some` is a task sitting still with its history waiting to be read.
    pub(crate) stop: Option<Stop>,
    /// Set by `PTRACE_SYSCALL`: stop at the next syscall boundary.
    ///
    /// Cleared by the stop it causes, not by the resume - which is exactly what
    /// makes the entry and the exit two separate events. A tracer that wants
    /// both re-arms on every resume, and the alternation follows.
    pub(crate) armed: bool,
    /// The user register file as of the stop.
    ///
    /// Saved rather than pointed at, twice over: the frame it came from is on
    /// the tracee's kernel stack, which nobody hands out a pointer to, and a
    /// `PTRACE_SETREGS` needs somewhere to put what it changed.
    ///
    /// Sized by the *machine's* register-file width ([`AbiRegs`]) rather than by
    /// any one architecture's ABI table, so the field exists - empty and unused
    /// - on a machine with no ptrace handler yet, and needs no gate.
    pub(crate) regs: Option<AbiRegs>,
    /// The debug registers the tracer wrote with `PTRACE_POKEUSER`, waiting to
    /// be loaded into the CPU when this task next returns to ring 3.
    ///
    /// Part of the stop's state rather than of the register file: the four
    /// address registers and the control word are not in any saved frame, so a
    /// machine that resumed without loading them would run the task with the
    /// previous tenant's watchpoints armed - the one shape a debug feature must
    /// not have. `None` for a task no tracer has touched is the same "no" as
    /// the rest of this structure.
    pub(crate) debug: crate::hal::DebugRegs,
    /// The syscall the tracee stopped in the middle of. Written at the entry
    /// stop and kept for the exit stop, because `PTRACE_GET_SYSCALL_INFO`
    /// describes both ends of one call and the exit half has no arguments of
    /// its own.
    pub(crate) syscall: Option<SyscallStop>,
    /// Whether the stop just delivered was this call's **entry**, so the exit
    /// stop is the other half of a pair the tracer has already seen.
    ///
    /// The exit stop is only meaningful paired with its entry. A tracer that
    /// arms `PTRACE_SYSCALL` while the tracee is already inside a syscall (the
    /// `PTRACE_SEIZE` + `SIGCONT` shape `strace` uses) must not be handed that
    /// call's exit alone: Linux's exit report is generated once, at the
    /// syscall-exit work, and a call that entered before the arm produced none.
    /// A lone exit is one phase of desynchronisation the tracer cannot recover
    /// from - `strace` decodes the entry as an exit and every later call one
    /// stop behind, which is how a trace came to contain an `execve` and
    /// nothing else (`docs/notes/` §6.121's ptrace thread).
    pub(crate) entry_reported: bool,
    /// A legacy exec trap is owed **after** this `execve`'s exit stop.
    ///
    /// With `PTRACE_O_TRACEEXEC` clear, Linux's measured order is entry, exit,
    /// then a plain `SIGTRAP` (the probe_legacy.c probe), so
    /// the trap cannot be taken where the exec happens - the exit stop has to
    /// go first. The exec path records the debt here and
    /// [`super::trace::legacy_exec_trap`] takes it when the syscall-exit
    /// handling is done with the call, whether or not that call's exit stop was
    /// reported (a `PTRACE_CONT` resume still owes the trap).
    ///
    /// Set only on a successful traced `execve` with the option clear, and
    /// starts false everywhere else.
    pub(crate) exec_trap_after_exit: bool,
    /// A `SIGCONT` ended a stop of this task and no `wait` has reported it yet.
    ///
    /// It outlives the stop itself, and has to: by the time a parent looks, the
    /// task is running again and the stop it was told about is gone. That is
    /// the `WIFCONTINUED` word, and the reason `wait` takes the flag at all.
    pub(crate) continued: bool,
    /// The event stop this task owes its tracer for a child it has just made,
    /// as `(PTRACE_EVENT_*, child pid)`.
    ///
    /// It travels this way because of *where* the two halves have to happen.
    /// The child is created deep inside the scheduler, and the stop has to be
    /// raised where the syscall frame is - a stop is a change to the registers
    /// the task will return through, and only the syscall layer has those. The
    /// alternative is raising the stop at the creation, in a place with no
    /// frame, which would report the parent's state from before the call
    /// instead of from inside it - and Linux raises it inside.
    ///
    /// `None` is the overwhelmingly common case: nobody is tracing, or the
    /// tracer did not ask about this kind of child.
    pub(crate) pending_event: Option<(u32, u64)>,
    /// A `PTRACE_INTERRUPT` the tracer asked for and the tracee has not honoured
    /// yet.
    ///
    /// The tracer's half of `INTERRUPT` runs in the **tracer's** context, and the
    /// stop has to be taken by the **tracee** - which is not running, or is
    /// running on another turn of the same core. So the request is recorded here,
    /// and the scheduler's own hand-over path (`take_interrupt_request`) turns it
    /// into a stop the next time this task is about to run. That is the same
    /// shape a pending signal takes, and for the same reason: the side that
    /// wants it is not the side that can act on it.
    pub(crate) interrupt_requested: bool,
    /// The signal a tracer **passed on** at a stop, waiting for the tracee to act
    /// on it.
    ///
    /// A resume and the stop it ends run in different contexts: the resume is the
    /// *tracer's* syscall, and the thing the signal then does belongs to the
    /// *tracee*, which is not running at that moment. So the decision is recorded
    /// here and read where it can be acted on.
    ///
    /// It exists because of one case, and it is the case a tracer most wants: a
    /// tracee stopped at a **fault** whose tracer `PTRACE_CONT`s it naming the
    /// signal the stop reported. Linux delivers that signal - for `SIGSEGV` with
    /// no handler, the process dies - while a resume that merely queued it left
    /// the tracee to re-execute the faulting instruction, fault again, and stop
    /// again, for ever (measured: `t-ptrace-fault-stop`'s last claim read
    /// `signaled false` after the tracee had parked a second time).
    ///
    /// Read by [`super::trace::fault_stop`], which clears it before it parks (so
    /// a decision from an *earlier* stop cannot answer for this one) and answers
    /// "not mine" when the resume ending the park named this fault's own signal -
    /// letting the fault path take its ordinary course. An ordinary signal stop
    /// needs nothing from it: `stop.delivering` already records the same fact
    /// there, and `resume_traced_with` acts on it directly.
    pub(crate) passed_on: Option<u8>,
}

/// The syscall a tracee is stopped at, as `PTRACE_GET_SYSCALL_INFO` reports it.
#[derive(Clone, Copy)]
pub struct SyscallStop {
    /// The call's number - `orig_rax` in the register file's terms.
    pub nr: u64,
    /// The six arguments, as they were when the call was made. Kept across the
    /// pair of stops because the exit half has none of its own.
    pub args: [u64; 6],
    /// Where the `syscall` instruction will return to, and the stack it was
    /// issued on: the `instruction_pointer` and `stack_pointer` fields.
    pub ip: u64,
    pub sp: u64,
    /// Whether this is the stop on the way *in*. What the tracer reads to know
    /// whether it is looking at a call's arguments or at its result.
    pub entry: bool,
}

/// A task held where it stands, and what the thing that put it there will be
/// told.
///
/// Two things stop a task, and they differ only in who collects the news. A
/// tracer stops a tracee at every syscall boundary and reports every signal
/// before it is delivered; a stop signal with no tracer stops the task for its
/// parent. Both are this structure, and `traced` is the flag that says which.
#[derive(Clone, Copy)]
pub struct Stop {
    /// The signal `wait(2)` reports as `WSTOPSIG`. For a syscall boundary it is
    /// `SIGTRAP`, with `TRACESYSGOOD`'s `0x80` set when the tracer asked for it;
    /// for a signal-delivery stop it is the signal itself.
    pub signal: u8,
    /// The `PTRACE_EVENT_*` the status word carries in its high byte. Zero for
    /// everything this kernel produces: a syscall boundary, a signal, an exec.
    pub event: u32,
    /// Whether a tracer is the one that will be told. A group stop has no
    /// tracer: it goes to the parent, and only to a parent that asked with
    /// `WUNTRACED`.
    pub traced: bool,
    /// Whether this is a *group* stop: the task was held by a stop signal of its
    /// own rather than by its tracer, and a `SIGCONT` may end it.
    ///
    /// It is deliberately not the same question as `traced`. A group stop of a
    /// traced task is reported to the tracer - it has to be, or nothing would
    /// ever resume it - but it is still the tracee's own stop, and `SIGCONT`
    /// ends it whether or not a tracer is watching. A tracer's stop is the
    /// tracer's alone, and no signal ends that one.
    pub group: bool,
    /// Whether this group stop is a **`PTRACE_LISTEN`**: the tracer has told
    /// Linux it wants to hear about new stops without resuming the tracee.
    ///
    /// A listening stop is still the tracee's own (a `SIGCONT` ends it), but it
    /// is not the *pending* group stop any more: Linux reports a later stop
    /// signal as a fresh `PTRACE_EVENT_STOP` rather than treating it as still
    /// being in the one it is in
    /// (the l2.c probe — the second `SIGSTOP` while listening is
    /// reported again, with `status >> 8 == 0x8013`). Without the bit a
    /// listening tracee would be indistinguishable from one merely resting in
    /// its group stop, and `SIGCONT` would have nothing to tell the tracer.
    pub listening: bool,
    /// Set once a `wait` has reported it. News is news once, and the tracee
    /// then sits in the stop until something resumes it.
    pub reported: bool,
    /// What `PTRACE_GETEVENTMSG` answers while the tracee sits here.
    ///
    /// Only the events carry one, and each carries a different thing: a fork,
    /// a vfork or a clone reports the **new child's pid**, an exec reports the
    /// **tid the task had before it exec'd**. Zero - "no message" - is a
    /// truthful answer for every other kind of stop, because there is no event
    /// for a message to belong to.
    ///
    /// It lives on the stop rather than on the task because that is the
    /// question the tracer is asking: *this* stop's message. A task that ran
    /// twice carries the second answer, and the first one is gone.
    pub message: u64,
    /// The signal this stop is reporting, when it *is* a signal-delivery stop.
    ///
    /// It is what makes resuming such a stop mean something: the tracer either
    /// passes the signal on or drops it, and Linux's rule is that the signal the
    /// tracer names is the one delivered, in place of this one either way. A
    /// syscall stop names nothing, because there is nothing to replace.
    pub delivering: Option<u8>,
    /// The syscall this stop is a boundary of, when it is one.
    ///
    /// It travels on the stop rather than being read out of the task, because
    /// what `PTRACE_GET_SYSCALL_INFO` must answer depends on *which* stop the
    /// tracer is looking at: an exec event and a signal delivery are stops too,
    /// and for those the honest answer is "this is not a syscall stop".
    pub syscall: Option<SyscallStop>,
}

impl Task {
    /// Record that a delivered record was a `timer_create` expiry's, carrying
    /// the count `si_overrun` reported: that count becomes what
    /// `timer_getoverrun` answers ([`PosixTimer::last_overrun`]), and the live
    /// accumulator starts again from zero.
    ///
    /// Measured on 7.3.4 (the life2.c probe): a record delivered
    /// with `si_overrun` 9 leaves `timer_getoverrun` answering 9, three further
    /// unread expiries leave it at 9 (it does not track the accumulation), and
    /// after that record is read the next one delivers 2. So the number this
    /// door answers is the last *delivered* count, not the pending one - which
    /// is the difference between "how many did I miss before the last signal I
    /// got" and "how many have piled up since".
    ///
    /// A record whose handle names no live timer of this task's is left alone:
    /// a timer can be deleted while one of its records is still queued, which
    /// this kernel keeps (a named divergence, `docs/notes/` §6.166).
    pub(crate) fn note_timer_delivered(&mut self, sig: u8, handle: u32, overrun: u32) {
        if let Some(timer) = self
            .timers
            .iter_mut()
            .flatten()
            .find(|timer| timer.id == handle && timer.signo == sig)
        {
            timer.last_overrun = overrun;
            timer.overrun = 0;
        }
    }

    /// The boot task: already running, with no body left to start and no stack
    /// of ours beneath it. Its context is empty until it first switches away.
    pub(crate) fn adopted() -> Task {
        Task {
            context: Context::empty(),
            cpu_user: core::sync::atomic::AtomicU64::new(0),
            cpu_system: core::sync::atomic::AtomicU64::new(0),
            cpu_sleep_target: None,
            wall_sleep: None,
            rchar: core::sync::atomic::AtomicU64::new(0),
            wchar: core::sync::atomic::AtomicU64::new(0),
            syscr: core::sync::atomic::AtomicU64::new(0),
            syscw: core::sync::atomic::AtomicU64::new(0),
            nvcsw: core::sync::atomic::AtomicU64::new(0),
            minflt: core::sync::atomic::AtomicU64::new(0),
            majflt: core::sync::atomic::AtomicU64::new(0),
            nivcsw: core::sync::atomic::AtomicU64::new(0),
            start_nanos: crate::hal::since_boot_nanos(),
            sem_undo: None,
            priority: Priority::NORMAL,
            stack: None,
            exited: false,
            group_exit: None,
            ap_runnable: false,
            home_core: my_core(),
            last_core: u32::MAX,
            affinity: {
                let claimed = crate::percpu::here()
                    .id
                    .load(core::sync::atomic::Ordering::Acquire);
                1u64 << (claimed as usize % crate::percpu::MAX_CPUS)
            },
            // The boot task has never run a floating-point instruction, and
            // nothing loaded registers for it - whatever the bootloader left in
            // them is not its state.
            fpu_live: false,
            mm: Mm::new(TaskId(0), 0, alloc::vec::Vec::new()),
            clear_tid: None,
            // `set_robust_list` has not run: `fork` does not inherit a
            // registration, and a thread registers its own.
            robust_head: core::sync::atomic::AtomicUsize::new(0),
            released: false,
            tgid: TaskId(0),
            body: None,
            space: None,
            user: false,
            left_group: false,
            user_entry: None,
            user_resume: None,
            signals: 0,
            siginfo: [signal::SigInfo::ZERO; signal::SIGINFO_SLOTS],
            rtq: signal::RtQueue::new(),
            blocked: 0,
            saved_blocked: 0,
            temporary_blocked: false,
            dispositions: signal::SignalHand::new(signal::Actions::default()),
            alt_stack: None,
            fds: crate::vfs::file::kernel_fds(),
            fs: crate::sched::FsStruct::new(crate::abi::DEFAULT_UMASK),
            fs_ns: None,
            parent: None,
            // Nothing waits for a kernel task, so the kind it was "born to
            // report" is unobservable; `SIGCHLD` is the shape a `fork` child
            // has, which is what these tasks are descended from.
            exit_signal: signal::SIGCHLD,
            pgid: TaskId(0),
            session: TaskId(0),
            ctty: None,
            identity: Identity::default(),
            // A kernel task starts in the machine's own namespace, the one
            // every task is born in until something unshares.
            // The machine's one UTS namespace (`crates/uts`'s `init` keeps the
            // first). The id is minted here because the pool is the kernel's;
            // only the first call's is worn, and a number nothing wears is the
            // price of a leaf that cannot mint its own.
            uts: crate::uts::init(crate::vfs::ns::mint()),
            // The machine's own PID namespace: the one a boot begins in, whose
            // numbers are the task slots themselves. A task created here is
            // registered nowhere - the init namespace's `task_of` is the
            // identity - so this is the field pair every task starts with and
            // nothing observable changes until something unshares.
            pid_ns: super::root_ns(),
            pid_ns_children: super::root_ns(),
            // The machine's own time namespace, in both slots: a kernel task is
            // in it and creates its children in it, which is the `pid_ns` pair
            // above replayed for the clocks. It is frozen from the moment it
            // exists - `init` is in it - which is why the offsets file refuses
            // every write on a machine that never unshared.
            time_ns: crate::vfs::ns::machine_time_ns(),
            time_ns_children: crate::vfs::ns::machine_time_ns(),
            // The machine's own user namespace: the identity map, so every id
            // reads back as itself and no reader changes until something
            // unshares.
            user_ns: crate::vfs::ns::machine_user_ns(),
            cgroup_ns: None,
            // The machine's own network namespace, which is `None`: every socket
            // call resolves to the stack the boot built.
            net_ns: None,
            // And the machine's own IPC namespace, `None` for the same reason:
            // every SysV and POSIX queue resolves to the tables the boot made.
            ipc_ns: None,
            // No parent-death signal: nothing has asked for one.
            pdeathsig: 0,
            // And not a subreaper: init is the machine's only one at boot.
            subreaper: false,
            // No privilege given up yet, and none asked for.
            no_new_privs: false,
            rlimits: default_rlimits(),
            seccomp_strict: false,
            seccomp_filters: Vec::new(),
            oom_score_adj: 0,
            oom_score_adj_min: 0,
            syscall: None,
            nice: 0,
            ioprio: 0,
            brk_base: 0,
            brk_pages: 0,
            mmap_cursor: crate::mm::elf::MMAP_BASE,
            stack_top: USER_STACK_TOP,
            exe: alloc::string::String::new(),
            argv: alloc::sync::Arc::new(alloc::vec::Vec::new()),
            // A kernel task or the boot task: no image, so nothing was handed
            // to it and `/proc/<pid>/environ` reads empty - the honest answer
            // for a thread that was never exec'd.
            env: alloc::sync::Arc::new(alloc::vec::Vec::new()),
            child_tid: 0,
            tls: 0,
            itimers: [None; 3],
            timers: [None; TIMER_SLOTS],
            next_timer_id: 0,
            trace: Tracing::default(),
        }
    }
}

pub(crate) struct Table {
    pub(crate) tasks: [Option<Task>; MAX_TASKS],
    pub(crate) sched: Scheduler,
    /// Where each core is executing, one slot per core. The scheduler is
    /// still driven from the boot processor only, so every slot but the
    /// boot's is `SCHED_ID`; per-core slots here are what let a second core
    /// take a turn without the two reading each other's task (`docs/notes/`
    /// §15.52).
    pub(crate) currents: [TaskId; crate::percpu::MAX_CPUS],
    /// The number the slot's **current** tenant was given when it took the
    /// slot, and the counter that hands the next one out.
    ///
    /// A `TaskId` is a slot index, and [`alloc_slot`](Table::alloc_slot) hands
    /// the first free one to the next tenant - so a descriptor that stored a
    /// bare `TaskId` would name whatever task took the slot after the one it
    /// meant was reaped. The generation is what makes a pidfd
    /// (`crate::vfs::pidfd`) a reference to a *task* rather than to a slot: it
    /// is read when the descriptor is made and compared on every later use.
    /// Zero means "never allocated", which is why the first tenant gets one.
    pub(crate) generations: [u64; MAX_TASKS],
    pub(crate) next_generation: u64,
    /// The task each core has just switched away from and may still be writing
    /// its saved context onto, one slot per core.
    ///
    /// [`enter`](Table::enter) publishes the *incoming* task as the core's
    /// current **before** `hal::switch_context` runs, and that switch saves the
    /// outgoing task's callee-saved registers onto the outgoing task's own
    /// stack. The table lock is released across the switch (round 8's shape), so
    /// a `reap` on another core could see a task that is `exited`, absent from
    /// `currents`, and free its stack in exactly that window - the next task
    /// bootstrapped onto the page zeroes the top, and a resumed frame returns to
    /// `rip 0` through a garbage `cs`
    /// (`mpos: timer frame rip changed ... now 0x0`, `#GP` at `iretq`,
    /// measured in the four-core sweep, `t-ptrace-attach`). This slot closes
    /// that window: `reap` skips it, and the core clears it the moment the
    /// switch has demonstrably completed (the scheduler loop's next turn, or the
    /// next task this core publishes).
    pub(crate) switching_from: [TaskId; crate::percpu::MAX_CPUS],
}

pub(crate) fn my_core() -> u32 {
    #[cfg(target_os = "none")]
    {
        crate::hal::core_index() as u32
    }
    #[cfg(not(target_os = "none"))]
    {
        0
    }
}

impl Table {
    // Const-evaluated in the `TABLE` static's initializer and nowhere else, so
    // the ~2.3 MB `Table` this builds is a compile-time constant rather than a
    // stack frame. Same reasoning as `Shared::new` above; see
    // `docs/notes/` §6.204.
    #[allow(clippy::large_unopt_stack_frames)]
    pub(crate) const fn new() -> Table {
        Table {
            tasks: [const { None::<Task> }; MAX_TASKS],
            sched: Scheduler::new(),
            currents: [SCHED_ID; crate::percpu::MAX_CPUS],
            // Slot 1 (init) and the top slot (the scheduler) are the two
            // tenants that never come through `alloc_slot`: they are written
            // into their reserved slots directly. Giving every slot generation
            // 1 says "the first tenant", and starting the counter at 2 keeps
            // the next allocated one from reusing that number. A stale pidfd
            // therefore reads "gone" both for a reused slot (different number)
            // and for the reserved ones (their tenant is the first forever).
            generations: [1; MAX_TASKS],
            next_generation: 2,
            switching_from: [TaskId(usize::MAX); crate::percpu::MAX_CPUS],
        }
    }

    pub(crate) fn task(&self, id: TaskId) -> &Task {
        self.tasks[id.0]
            .as_ref()
            .unwrap_or_else(|| panic!("there is no task {}", id.0))
    }

    pub(crate) fn task_mut(&mut self, id: TaskId) -> &mut Task {
        self.tasks[id.0]
            .as_mut()
            .unwrap_or_else(|| panic!("there is no task {}", id.0))
    }

    pub(crate) fn context_of(&mut self, id: TaskId) -> *mut Context {
        &raw mut self.task_mut(id).context
    }

    /// Make `id` the running task and hand back the pair of contexts to switch
    /// between.
    ///
    /// Aiming the machine at the incoming task happens here, on both paths in:
    /// a hand-over entering the scheduler and a pick entering a chosen task.
    /// It runs inside the critical section, so no interrupt can observe the
    /// half-aimed state, and the CR3 write is safe before the switch itself
    /// because the kernel half is mapped in every address space - the outgoing
    /// task's stack and this code stay reachable until the last moment.
    /// This core's slot in the table's per-core arrays.
    ///
    /// The boot processor is slot 0 on the host; on the machine the index is
    /// the one the lock already uses (`CPUID.01H:EBX[31:24]` / `MPIDR_EL1`),
    /// masked to the table's width, so a core that never started cannot
    /// collide with one that did.
    /// Give this core its own scheduler task, in the slot reserved for it, and
    /// make it the core's current tenant.
    ///
    /// Idempotent: a core that runs this twice keeps the task it made. The
    /// caller then runs [`scheduler_loop`](scheduler_loop) on this core - the
    /// loop's first switch saves this core's live state into that slot, so the
    /// task's own stack is never used and serves only as a place for `Context`
    /// and the task record to live.
    pub(crate) fn init_core_scheduler(&mut self) -> TaskId {
        let id = sched_slot(Self::core_slot());
        if self.tasks[id.0].is_none() {
            let made = self.create_at(id.0, scheduler_loop, Priority::CRITICAL, false);
            assert_eq!(
                made, id,
                "a core's scheduler did not land in its reserved slot"
            );
        }
        self.set_cur(id);
        id
    }

    /// The scheduler task **this** core hands over to and is resumed from.
    ///
    /// Slot `MAX_TASKS - 1 - core`, so each core owns a saved context of its
    /// own: two cores switching at once do not write the same `Context`.
    pub(crate) fn sched_id(&self) -> TaskId {
        sched_slot(Self::core_slot())
    }

    /// Whether this core is running its own scheduler task - the state in
    /// which no task of the machine is executing on it.
    pub(crate) fn on_scheduler(&self) -> bool {
        self.cur() == self.sched_id()
    }

    /// Express `mask` as a task's affinity. One door for the syscall and for a
    /// boot case, so the two cannot drift.
    pub(crate) fn set_affinity(&mut self, id: TaskId, mask: u64) -> Option<usize> {
        if let Some(task) = self.tasks.get_mut(id.0).and_then(Option::as_mut) {
            task.affinity = mask;
        }
        let runner = self
            .currents
            .iter()
            .take(crate::percpu::MAX_CPUS)
            .position(|current| *current == id);
        // A wake puts the task in the queue of its preferred core; the mask
        // decides which core that may be, so both the hint and the recorded
        // home follow the mask.
        let placement = self
            .tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .map_or(0, Self::placement_core);
        if let Some(task) = self.tasks.get_mut(id.0).and_then(Option::as_mut) {
            task.home_core = placement as u32;
        }
        self.sched.note_core(id, placement);
        // A task that is already queued stays where the old mask put it unless
        // it is moved: a queue is a physical place now, and a core the mask
        // left may never pick it again. Move it to the core the new mask names.
        if self.sched.is_ready(id) {
            let priority = self.task(id).priority;
            self.sched.leave_ready(id);
            self.queue_ready(id, priority);
        }
        let home_core = placement as u32;
        crate::sched::policy::displaced_by(mask, home_core, runner, super::online_mask())
    }

    /// May `task` run on a core whose per-core slot is `slot`?
    ///
    /// Which core may run this task: the mask it expressed, or - when it never
    /// expressed one - every online core, which is Linux's answer and the rule
    /// this kernel ships since 2026-12-12. The line was held back by a
    /// four-core disk boot that stopped after `MPOS_SWITCH_ROOT_OK`; the stop
    /// was the fork/COW class, and its last piece was the x86 AP trampoline
    /// leaving `CR0.WP` clear - a ring-0 write to a copy-on-write leaf on an
    /// application processor landed in the frame the parent still maps
    /// (`t-clone`'s `CLONE_CHILD_SETTID`, `docs/notes/` §17). With WP set on
    /// every core the boot reaches `mpos login:`, `nproc` reads 4, and the
    /// fork-class programs (`t-clone`, `t-prime`, `t-times`, `t-memfd-shm`,
    /// `t-lazy-buffer`, `t-signalfd`) pass on a four-core lane.
    ///
    /// The doors that had to be shut first remain shut: a page-table edit
    /// reaches the other cores that hold the space (a `LOADED_ROOT` ledger plus
    /// a shootdown with an ack wait, `paging.rs`), the console write path holds
    /// one writer at a time (`console.rs`), and the per-core kernel mapping and
    /// SIMD state are each core's own (`switch_to_root` is the picking core's).
    ///
    /// `home_core` is what it sounds like: where `fork` queued the task and
    /// where it last ran. It is a **preference for waking**, not a restriction
    /// on placement; a door that must place work on one processor says so in
    /// the mask (`spawn_on_core`).
    pub(crate) fn may_run_on(task: &Task, slot: usize) -> bool {
        Self::may_run_on_within(task, slot, super::online_mask())
    }

    /// The same question with the machine's online set passed in, so a host
    /// test can state the rule over four cores the host does not have.
    pub(crate) fn may_run_on_within(task: &Task, slot: usize, online: u64) -> bool {
        crate::sched::policy::may_run_within(task.affinity, task.home_core, slot, online)
    }

    /// The cores that have to be told a task just became ready, as a bitmask.
    ///
    /// A queue entry is not a delivery. A core with nothing to run parks in
    /// `idle` with no timer of its own, and only an interrupt brings it back -
    /// so a task made ready for a parked core is a task nobody runs. The policy
    /// records *what* it made ready (it owns no cores and cannot ask whether
    /// one is parked); this is the other half, *who* may run it, and it is the
    /// same question the picker asks (`may_run_on`), so a wake can never name a
    /// core that would then refuse the task.
    ///
    /// This core is included when it may run the task: it is awake by
    /// definition, and the sender filters itself out rather than the mask.
    ///
    /// Measured as a hang: a thread pinned to core 1 by `sched_setaffinity`
    /// and woken by a futex on core 0 stayed parked for the rest of the
    /// program's budget while the waker's own `FUTEX_WAKE` answered `1`, and
    /// the same wait on core 0 returned on time (`docs/notes/` §6.210,
    /// `t-tlb-shared`).
    fn ready_wake_mask(&mut self) -> u64 {
        let online = super::online_mask();
        let idle = self.idle_mask();
        let tasks = &self.tasks;
        let mut mask = 0u64;
        self.sched.drain_recently_ready(|id| {
            let Some(task) = tasks.get(id.0).and_then(Option::as_ref) else {
                return;
            };
            if task.exited {
                return;
            }
            // `ap_runnable` is deliberately not decided here. Those tasks are
            // the boot's own probes (`smp::spawn_ap_task_probe` and the two
            // preemption probes), and the door that starts one wakes exactly
            // the core(s) it means - the preemption probe's whole premise is
            // that **one** processor is woken so both of its tasks land on it,
            // and a fan-out from here would put them on two and make the
            // measurement read a coincidence. Their `home_core` is
            // `u32::MAX`, which no slot answers, so `may_run_on` cannot place
            // them either - the picker handles the flag before it asks
            // (`next_turn`'s slot-0 arm). No user task carries the flag.
            if task.ap_runnable {
                return;
            }
            // Waking every core a task *may* run on would be an interrupt
            // storm: the task has one queue, and the other cores would come to
            // steal it while their own queues hold work. The wake is a hint, so
            // it names where the task prefers to run - where it last ran - and
            // this core, which is awake by definition. An idle core that was
            // not woken can still steal the entry; a woken core that finds
            // nothing of its own steals from another queue.
            mask |= crate::sched::policy::wake_mask(
                task.affinity,
                task.home_core,
                Self::core_slot(),
                online,
                idle,
            );
        });
        mask
    }

    /// Which cores are in their own scheduler loop right now - the ones a wake
    /// can put straight to work.
    ///
    /// Read under the table lock, and only used as a wake *hint*: a core that is
    /// between "decided to park" and "executed `wfi`" may read as busy here, and
    /// the cost of that race is one missed hint, not a missed task - the entry
    /// sits in a queue another idle core can steal.
    fn idle_mask(&self) -> u64 {
        let mut mask = 0u64;
        for (slot, current) in self
            .currents
            .iter()
            .take(crate::percpu::MAX_CPUS)
            .enumerate()
        {
            if super::is_scheduler(*current) {
                mask |= 1u64 << slot;
            }
        }
        mask
    }

    fn core_slot() -> usize {
        #[cfg(target_os = "none")]
        {
            (crate::hal::core_index() as usize) % crate::percpu::MAX_CPUS
        }
        #[cfg(not(target_os = "none"))]
        {
            0
        }
    }

    /// The task this core is running.
    pub(crate) fn cur(&self) -> TaskId {
        self.currents[Self::core_slot()]
    }

    /// How many tasks a core is holding right now, this one included.
    ///
    /// `nr_running` is a machine-wide number, and so is this kernel's ready
    /// queue - one `Scheduler` per table, not per core. Reading only *this*
    /// core's [`cur`](Table::cur) therefore under-counts by one per busy core:
    /// measured on the four-core mask-only sweep, where the placement rule (the
    /// mask alone) put the three spinner threads of `t-loadavg` on three other
    /// cores and `/proc/loadavg` answered `1/16` where Linux answers `4/…`.
    /// The same number is `procs_running`'s, and `t-procstat` read `1` for the
    /// same reason.
    ///
    /// A core running its own scheduler loop is idle, not a runnable task - the
    /// rule `cpustat::charge` states for one core, applied to every one.
    pub(crate) fn running_count(&self) -> usize {
        self.currents
            .iter()
            .filter(|id| !is_scheduler(**id))
            .count()
    }

    /// Record that this core is now running `id`.
    ///
    /// Two records, one write: the table's `currents` (read by *other* cores,
    /// under this lock) and the per-processor block (read by this core with no
    /// lock at all). [`current`] reads the second, which is what keeps an
    /// identity question off the table lock from inside a claim's borrow - the
    /// inversion [`TENANTS`] records. Publishing both here rather than only in
    /// [`enter`](Table::enter) is what makes the two agree at every instant, so
    /// the lock-free answer is the locked one and not a near miss.
    pub(crate) fn set_cur(&mut self, id: TaskId) {
        let slot = Self::core_slot();
        self.currents[slot] = id;
        #[cfg(target_os = "none")]
        crate::percpu::here().set_task(id.0 as u32);
    }

    /// Publish what this table says about `slot` into [`TENANTS`].
    ///
    /// Called at every point the answer changes: a task installed, a task
    /// marked `exited`, a slot released. It derives both halves from the table
    /// rather than taking them from its caller, so a future writer that forgets
    /// one of them cannot make the two records disagree.
    pub(crate) fn publish_tenant(&self, slot: usize) {
        let word = match self.tasks.get(slot).and_then(Option::as_ref) {
            Some(task) => tenant_word(self.generations[slot], !task.exited),
            None => 0,
        };
        if let Some(cell) = TENANTS.get(slot) {
            cell.store(word, Ordering::Release);
        }
    }

    pub(crate) fn enter(&mut self, id: TaskId) -> (*mut Context, *const Context) {
        self.prepare(id);
        let from = self.cur();
        #[cfg(mpos_fpu_trap)]
        self.hand_over_fpu(from, id);
        self.set_cur(id);
        // A real task running here means the idle interval that ended in its
        // wake is over; a scheduler slot (`hand_over` with nothing to run)
        // leaves the flag for the tick that will charge it.
        if !super::is_scheduler(id) {
            crate::sched::cpustat::take_uninterruptible_wake(Self::core_slot());
        }
        // The queue a later wake returns this task to is the core it last ran
        // on; the per-core partition reads this hint.
        self.sched.note_core(id, Self::core_slot());
        // The core a task last entered on is a field a monitor reads back
        // (`/proc/<pid>/stat`'s 39), so it is recorded where the entry is.
        if let Some(task) = self.tasks.get_mut(id.0).and_then(Option::as_mut) {
            task.last_core = Self::core_slot() as u32;
        }
        // Publish it where another core can read it without the table lock -
        // the per-processor block a cross-core wake or a debugger asks.
        // A task is running on this core now, so whatever this core switched
        // away from has had its registers saved: its stack may be reaped.
        self.switching_from[Self::core_slot()] = TaskId(usize::MAX);
        #[cfg(target_os = "none")]
        {
            crate::percpu::here().set_task(id.0 as u32);
            if !is_scheduler(id) {
                crate::percpu::here().bump_dispatched();
                if Self::core_slot() != 0 {
                    arm_ap_timer_once(Self::core_slot());
                }
            }
        }
        (self.context_of(from), self.context_of(id))
    }

    /// The floating-point half of a switch, on the near side of it.
    ///
    /// The leaving task's registers are written out only if they are actually
    /// its own - `fpu_live` says so - and the entering task is marked as not
    /// holding the registers, with `CR0.TS` left to the assembly to set (see
    /// `mpos_context_switch`: doing it here would put the kernel in the window
    /// where a floating-point instruction faults with the table lock held).
    ///
    /// Writing the leaving task out here, rather than in the switch itself, is
    /// what makes the save correct at all: this runs while the outgoing task is
    /// still the one on the CPU, and the kernel between its last ring-3
    /// instruction and this point never touches an XMM register, so the
    /// registers are uncontroversially its. One consequence is worth naming: a
    /// task that is stopped or preempted always has a current `context.fpu`,
    /// which is exactly what `PTRACE_GETFPREGS` reads.
    ///
    /// x86_64's lazy-FPU scheme only. aarch64 has no `#NM` device-not-available
    /// trap: `mpos_context_switch` saves and restores the floating-point half
    /// *eagerly* into each context's `FpuState` on every switch, so there is
    /// nothing for the scheduler to hand over and no flag to clear. On that
    /// machine this function does not exist and `enter` does not call it.
    #[cfg(mpos_fpu_trap)]
    pub(crate) fn hand_over_fpu(&mut self, from: TaskId, to: TaskId) {
        if self.task(from).fpu_live {
            // Safe: `fpu_live` implies `CR0.TS` is clear - the only two things
            // that set the bit are this function and the switch it feeds, and
            // both clear the flag of every task they aim the bit at.
            debug_assert!(!hal::fpu_trapped());
            let task = self.task_mut(from);
            unsafe { hal::save_live_fpu(task.context.fpu_mut()) };
            task.fpu_live = false;
        }
        self.task_mut(to).fpu_live = false;
    }

    /// The floating-point image a child of `id` starts with.
    ///
    /// `fork` and a thread-creating `clone` copy the creator's registers, and
    /// `bootstrap` would otherwise hand the child the architectural reset state.
    /// Under the lazy scheme the *live* registers are the creator's only while
    /// `fpu_live` says so; when it does not, the registers belong to no task at
    /// all - the last owner had them written out on the way past - and copying
    /// them would hand the child whichever program happened to hold them last.
    /// The authoritative copy is then the one already in `context.fpu`.
    ///
    /// Writing the creator's image back first, while it is still the running
    /// task, is also what keeps `PTRACE_GETFPREGS` honest: a running task's
    /// saved block is stale by design, and this and the switch are the only two
    /// places that make it current.
    pub(crate) fn inherit_fpu(&mut self, id: TaskId) -> hal::Fpu {
        let task = self.task_mut(id);
        #[cfg(mpos_fpu_trap)]
        if task.fpu_live {
            debug_assert!(!hal::fpu_trapped());
            // Safe: `fpu_live` implies `CR0.TS` clear, by the same argument as
            // in `hand_over_fpu`.
            unsafe { hal::save_live_fpu(task.context.fpu_mut()) };
        }
        // On x86_64 the branch above makes the saved block current first; on
        // aarch64 the eager context switch has already written it, so the block
        // is current unconditionally and this is just the copy.
        let bytes = task.context.fpu().to_bytes();
        hal::Fpu::from_bytes(&bytes)
    }

    /// Make `id`'s saved floating-point block current before somebody reads it.
    ///
    /// A block is stale in exactly one situation: its task is running and still
    /// owns the registers, because every switch out of a task writes them back.
    /// The tracer's usual subject is a *stopped* task, so this is normally a
    /// no-op; it is here so that a caller asking about the running task gets its
    /// real state rather than whatever was last saved.
    ///
    /// The lazy-FPU capability only: it exists to make the trap's live registers
    /// current before `PTRACE_GETFPREGS` reads them. A machine whose switch
    /// restores the floating-point half eagerly keeps the saved block current
    /// already, so `trace_fpu` reads it directly and never calls this.
    #[cfg(mpos_fpu_trap)]
    pub(crate) fn sync_fpu(&mut self, id: TaskId) {
        let live = self
            .tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .is_some_and(|task| task.fpu_live);
        if live {
            let task = self.task_mut(id);
            // Safe: `fpu_live` implies `CR0.TS` clear.
            unsafe { hal::save_live_fpu(task.context.fpu_mut()) };
        }
    }

    /// Give the running task the floating-point registers back, loading its
    /// image if the switch did not.
    ///
    /// Called from the `#NM` handler, which is the only thing that can be
    /// running when the registers are in question: `CR0.TS` is set by the
    /// switch and cleared here, so a task that has already reclaimed its
    /// registers (a kernel-mode use, or a second fault for any other reason)
    /// finds `fpu_live` set and does not load the image over its own live state.
    ///
    /// x86_64 only: the whole `#NM`-trap reclaim scheme is the lazy-FPU design.
    /// aarch64's `mpos_context_switch` restores the incoming task's FP eagerly,
    /// so there is no fault to reclaim and no live-vs-saved split to reconcile.
    #[cfg(mpos_fpu_trap)]
    pub(crate) fn reclaim_fpu(&mut self) {
        // Safe: the caller is the `#NM` handler, so the bit is set - clearing
        // it is what lets the faulting instruction be re-executed.
        unsafe { hal::claim_live_fpu() };
        let id = self.cur();
        let task = self.task_mut(id);
        if !task.fpu_live {
            // Safe: the image is this task's own, 16-byte aligned because
            // `FpuState` is the first member of `Context`, and the registers
            // were just released to it.
            unsafe { hal::restore_fpu(task.context.fpu()) };
            task.fpu_live = true;
        }
    }

    /// Give the running task a floating-point image a signal frame carried.
    ///
    /// The mirror of [`reclaim_fpu`](Self::reclaim_fpu), and it runs inside
    /// `rt_sigreturn`: the handler has returned, and what the interrupted code
    /// must resume with is the image the frame kept from before the handler ran.
    ///
    /// Which copy is authoritative depends on the same `fpu_live` bit the rest of
    /// the scheme turns on. If the handler used a floating-point instruction the
    /// registers are the handler's own leftovers, so they have to be replaced
    /// now - writing only the record would leave those leftovers live and the
    /// interrupted code would resume with them, which is the very bug the frame
    /// exists to prevent. If it did not, the registers belong to no task and the
    /// record is what the next `#NM` loads, so writing it is enough.
    ///
    /// x86_64's lazy scheme only: aarch64's `SignalFrame::exit` writes the
    /// image into the trap frame, whose own exit loads it, and this function
    /// does not exist there.
    #[cfg(mpos_fpu_trap)]
    pub(crate) fn set_signal_fpu(&mut self, bytes: &[u8; hal::FPU_BYTES]) {
        let id = self.cur();
        let task = self.task_mut(id);
        *task.context.fpu_mut() = hal::Fpu::from_bytes(bytes);
        if task.fpu_live {
            // Safe: `fpu_live` implies `CR0.TS` is clear - the only two things
            // that set the bit are `hand_over_fpu` and the switch it feeds, and
            // both clear the flag of every task they aim the bit at.
            debug_assert!(!hal::fpu_trapped());
            unsafe { hal::restore_fpu(task.context.fpu()) };
        }
    }

    /// Aim the CPU at the task that is about to run: its address space under
    /// CR3, its kernel stack under `RSP0` for traps from ring 3, and its TLS
    /// base under FS.
    pub(crate) fn prepare(&mut self, id: TaskId) {
        // Take the outgoing task's *live* thread pointer before the incoming
        // task's overwrites the one register the whole CPU has.
        //
        // A program can move its own base with no syscall for the kernel to see:
        // aarch64's musl installs its TLS with a direct `msr tpidr_el0` at
        // startup, so the record this kernel wrote (`arch_prctl`-style, or the
        // cleared base a fresh image gets) stops being the truth the moment the
        // program runs. Without this read-back the record's stale value is what
        // the task gets handed on its next dispatch - measured: the aarch64 test
        // sweep's runner had its base reset to 0 by the first context switch
        // after it spawned a child, and its next TLS access faulted at
        // `0xffffffffffffff5c` (NULL minus musl's `errno`/canary slot).
        //
        // x86_64 is unaffected either way: its base is an MSR only the kernel
        // writes, so `thread_pointer` answers the recorded value and this is the
        // same value written back. Kernel tasks are skipped - they have no TLS,
        // and recording a user task's base into one would be a lie the
        // read-back checks could later quote.
        let outgoing = self.cur();
        if outgoing != self.sched_id()
            && let Some(task) = self.tasks.get_mut(outgoing.0).and_then(Option::as_mut)
            && (task.space.is_some() || task.mm.root() != 0)
        {
            task.tls = hal::thread_pointer();
        }

        let task = self.task(id);
        let root = match &task.space {
            Some(space) => space.root(),
            // A thread owns no address space; it runs on the group's, whose
            // paging root the group remembers. A kernel task has neither, and
            // runs on the kernel's own tables.
            None if task.mm.root() != 0 => task.mm.root(),
            None => hal::kernel_root(),
        };
        hal::switch_to_root(root);
        if let Some(top) = self.irq_stack_top_for(id) {
            hal::set_kernel_stack(top);
        }
        // FS.base is one register for the whole CPU, so every task that wants
        // its own thread-local storage has to reinstall it here. A process with
        // none gets a cleared base, which is the state a fresh image starts in.
        hal::set_thread_pointer(task.tls);
    }

    /// Where the TSS points while `id` runs: the top of its kernel stack, except
    /// for a core's scheduler task, whose trampoline still has to be readable
    /// when something switches back to it.
    ///
    /// A scheduler task is entered by *calling* its loop on the boot stack, so
    /// the trampoline `bootstrap` wrote just below its stack top is still the
    /// context a switch to it resumes. An interrupt pushes its frame down from
    /// `rsp0`, so pointing the TSS at the very top writes that frame over the
    /// trampoline: the core then resumes into a zeroed context and dies of a
    /// null fetch (`#PF at 0x0 (INSTRUCTION_FETCH) rip 0x0`, an all-zero stack,
    /// the core's own scheduler slot as "task") on about one boot in four.
    /// Reserving the trampoline and a frame below it closes that window.
    pub(crate) fn irq_stack_top_for(&self, id: TaskId) -> Option<usize> {
        let stack = self
            .tasks
            .get(id.0)
            .and_then(Option::as_ref)?
            .stack
            .as_ref()?;
        Some(if super::is_scheduler(id) {
            stack.top() - crate::hal::bootstrap_bytes() - IRQ_FRAME_RESERVE
        } else {
            stack.top()
        })
    }

    /// The core a task's queue entry belongs on: where it last ran if that core
    /// may still run it, else the lowest online core its mask names.
    fn placement_core(task: &Task) -> usize {
        let online = super::online_mask();
        let may = if task.affinity == u64::MAX {
            online
        } else {
            task.affinity & online
        };
        let home = (task.home_core as usize) % crate::percpu::MAX_CPUS;
        if may & (1u64 << home) != 0 {
            return home;
        }
        if may != 0 {
            return may.trailing_zeros() as usize;
        }
        home
    }

    /// Make a newly created task ready in the queue of the core it belongs to,
    /// and record that core as the one a later wake returns it to.
    pub(crate) fn queue_ready(&mut self, id: TaskId, priority: Priority) {
        let core = self
            .tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .map_or(0, Self::placement_core);
        self.sched.note_core(id, core);
        self.sched.push_ready_on(core, id, priority);
    }

    /// Put the running task at the back of its own band. This is a yield, and it
    /// is also what the clock does to a task that has used up its slice.
    pub(crate) fn requeue_current(&mut self) {
        let id = self.cur();
        let priority = self.task(id).priority;
        let core = Self::placement_core(self.task(id));
        // Deferred, not `push_ready`: this task's registers are still in the
        // live frame until the switch away from it has run, so the wake-up is
        // handed over as the `MIGRATE` hint below rather than sent from here.
        self.sched.note_core(id, core);
        self.sched.push_ready_deferred_on(core, id, priority);
        // A task an affinity mask confines to other cores cannot be picked
        // here. The core that *can* run it is parked in `idle` and sleeps until
        // an IPI, so wake it - but only once this core has finished switching
        // away, because the task's context is not saved until then. The hint is
        // taken at the top of `scheduler_loop`, which runs only after a switch
        // to the scheduler has completed.
        if let Some(task) = self.tasks.get(id.0).and_then(Option::as_ref) {
            let here = Self::core_slot();
            if task.affinity != u64::MAX && task.affinity & (1u64 << here) == 0 {
                MIGRATE[here].fetch_or(task.affinity, Ordering::Release);
            }
        }
    }

    /// Let `prepare` decide where the running task goes, then hand the CPU to
    /// the scheduler. One call, so that nothing - not even a tick - can happen
    /// between queueing the task and switching away from it.
    pub(crate) fn hand_over(
        &mut self,
        prepare: impl FnOnce(&mut Table),
    ) -> (*mut Context, *const Context) {
        prepare(self);
        assert!(
            !self.on_scheduler(),
            "the scheduler runs its own loop and never yields"
        );
        // What this core is abandoning, if it is dying: its stack must not be
        // freed until the switch below has written its last registers
        // (`reap`'s guard, and `switching_from`'s own note). Recorded *after*
        // `enter`, which clears the slot for the switch that already
        // completed.
        let leaving = self.cur();
        // A group exit or exec on another core can mark this task exited while
        // it is still running here (`end_group_siblings`). The prepare closure
        // above may then have requeued it (a tick's `requeue_current`) or put
        // it to sleep (a park) after that retire - entries that would outlive
        // the slot the reaper frees, and later wake or pick a slot nobody
        // holds. An exited task never runs again, so take it out of every
        // queue here, at the one door every switch goes through. Measured on
        // a four-core aarch64 lane: a sibling parked in the block mailbox
        // after the group marked it exited left its slot in the sleep heap,
        // the reaper freed the slot, and the completion interrupt called
        // `wake` on a task that no longer existed (`there is no task 9`,
        // complete_irq -> wake -> Table::task).
        if self
            .tasks
            .get(leaving.0)
            .and_then(Option::as_ref)
            .is_some_and(|task| task.exited)
        {
            self.sched.retire(leaving);
        }
        self.charge_switch();
        // Record the task this core is abandoning for **every** switch, not
        // only a dying one: the table lock is released before the registers
        // are saved, so `currents` stops naming the outgoing task a few
        // instructions before its context is complete. Another core that picks
        // a requeued (yielded or preempted) task in that window restores a
        // stack this core is still writing - two cores on one context. The
        // unexpressed-affinity rule measured it as a switch into slot 6 whose
        // saved resume address was 0: `mpos_context_switch` -> `ret` ->
        // instruction abort at 0, with this core's `x0`/`x1` the scheduler and
        // slot-6 contexts (first-fault frame, 2026-12-12). The record is
        // cleared at the scheduler loop's top, after the switch has finished
        // writing.
        let pair = self.enter(self.sched_id());
        if !super::is_scheduler(leaving) {
            self.switching_from[Self::core_slot()] = leaving;
        }
        pair
    }

    /// Count the switch this task is about to take, in the column Linux's
    /// `__schedule` would put it in: **voluntary** when the task has just
    /// taken itself off the ready queue (it went to sleep, parked on a
    /// deadline, or waits for something), **involuntary** when it is still
    /// runnable (the tick preempted it, or it yielded) and it did not die.
    ///
    /// The classification is read from the queue, not from a flag a caller
    /// sets, because the caller's `prepare` closure is the only thing that
    /// knows where the task went and every one of them ends here: `sleep`,
    /// `block_until*`, `exit` and `requeue_current` all reach this one place,
    /// so a switch cannot be counted in neither column or in both. An exiting
    /// task is counted in neither - it never runs again, and a zombie's
    /// `RUSAGE_SELF` is read by its parent through the child's own record,
    /// where the last switch it took was the one into the body it already
    /// charged. Measured rule (the switch.c probe, Linux 7.2.14):
    /// a sleep is voluntary, a yield is involuntary - the task was runnable
    /// when it gave the CPU up - and 200 of the former gave `+200/+0`.
    fn charge_switch(&mut self) {
        let id = self.cur();
        let Some(task) = self.tasks.get(id.0).and_then(|slot| slot.as_ref()) else {
            return;
        };
        if task.exited {
            return;
        }
        let voluntary = self.sched.is_sleeping(id);
        let counter = if voluntary { &task.nvcsw } else { &task.nivcsw };
        counter.fetch_add(1, Ordering::Relaxed);
        task.mm.charge_switch(voluntary);
    }

    /// Fire every interval timer whose deadline has passed.
    ///
    /// Firing is signal-add plus wake - the exact shape `send_signal` uses:
    /// the bit lands in the task's pending set, and a task parked in a
    /// `block_until` is pulled out of the sleep queue so it can act on it.
    /// A periodic timer reloads from where it was due, coalescing any
    /// periods a late check skipped; a one-shot disarms.
    ///
    /// This runs on every scheduler turn and on every clock tick, so the scan
    /// of all 64 slots is skipped entirely while `ITIMER_ARMED` says no task has
    /// an `ITIMER_REAL` - which is the state of every machine that never calls
    /// `setitimer`, and so of almost every program in the image.
    pub(crate) fn check_itimers(&mut self) {
        if !ITIMER_ARMED.load(Ordering::Relaxed) {
            return;
        }
        // Recomputed rather than trusted as "set": the one thing that can
        // disarm a timer without going through `itimer_swap` is a task exiting
        // while one is armed, and a flag that stayed set forever would cost the
        // full scan on every turn for the rest of the boot. One extra scan
        // after the last timer goes away is the price of never being stale in
        // the dangerous direction - saying "none armed" while one is.
        let mut any_armed = false;
        for (i, slot) in self.tasks.iter_mut().enumerate() {
            let Some(task) = slot.as_mut() else {
                continue;
            };
            if task.exited {
                continue;
            }
            // The three timers share one slot walk and one wake path. What
            // differs is the **clock each deadline is a tick of**, and that is
            // read through `ItimerClock::now` rather than compared against one
            // blanket `now`: `ITIMER_VIRTUAL` and `ITIMER_PROF` count the
            // task's own CPU ticks, so a process that sleeps accrues nothing
            // and one that spins crosses the deadline without a wall tick to
            // spare - measured on Linux 7.2.14 (a 100 ms CPU timer fired under
            // a 400 ms spin and never under a 300 ms sleep).
            for which in [ITIMER_REAL, ITIMER_VIRTUAL, ITIMER_PROF] {
                let Some(state) = task.itimers[which].as_ref() else {
                    continue;
                };
                any_armed = true;
                let now = state.clock.now(task);
                if now < state.deadline {
                    continue;
                }
                let interval = state.interval_ticks;
                let (signo, clock) = match which {
                    ITIMER_REAL => (signal::SIGALRM, state.clock),
                    ITIMER_VIRTUAL => (signal::SIGVTALRM, state.clock),
                    _ => (signal::SIGPROF, state.clock),
                };
                // An interval-timer expiry is `SI_KERNEL`, not `SI_TIMER`: it
                // has no `timer_create` handle and no overrun counter, so the
                // two `_timer` words a handler reads are zero. Measured on
                // 7.2.14 for all three: `ITIMER_REAL`/`ITIMER_VIRTUAL`/
                // `ITIMER_PROF` each arrived with `si_code` 128, while a
                // `timer_create` expiry of the same signal arrived with
                // `si_code` -2 and its handle (the it2.c probe against h2.c).
                queue_signal(task, signo, signal::SigInfo::kernel(signo));
                self.sched.wake(TaskId(i));
                let now_after = clock.now(task);
                match task.itimers[which].as_mut() {
                    Some(st) if interval > 0 => {
                        let mut next = st.deadline + interval;
                        while next <= now_after {
                            next += interval;
                        }
                        st.deadline = next;
                    }
                    _ => task.itimers[which] = None,
                }
            }
        }
        ITIMER_ARMED.store(any_armed, Ordering::Relaxed);
    }

    /// Fire every POSIX interval timer whose deadline has passed.
    ///
    /// The itimer scan above and this one are two scans over the same slots
    /// for the same reason: a `timer_create` timer can aim at a *thread*, so
    /// its expiry may queue a signal on a task other than the one that owns
    /// it, and writing that cross-task queueing inline in one pass would hold
    /// two `&mut` tasks at once. So the pass runs in three steps: read the
    /// table to see what each target is (its group, its pending set, its
    /// blocked mask), walk the timers and decide, then deliver - one `&mut`
    /// borrow at a time.
    ///
    /// What is walked is the **leaders'** tables, because the timer list is
    /// the thread group's (`§2.11`): a timer a worker created survives the
    /// worker, and a leader that has become a zombie still fires its group's
    /// timers while a thread of that group is alive - Linux's own shape, where
    /// the list hangs off `signal_struct` and not off the task. A process-directed
    /// expiry (`SIGEV_SIGNAL`) lands on a live thread that does not block the
    /// signal, the leader first, which is as close as a per-task pending set
    /// gets to Linux's group-shared one; a `SIGEV_THREAD_ID` expiry still aims
    /// at its named thread and is silent when that thread is gone.
    ///
    /// The armed flags are separate from the itimer's, so a machine with one
    /// kind of timer and not the other never scans for the other.
    pub(crate) fn check_posix_timers(&mut self) {
        if !POSIX_TIMERS_ARMED.load(Ordering::Relaxed) {
            return;
        }
        let wall_now = hal::ticks();
        // Step 1: what the scan needs about every task, without holding any
        // of them mutably. A signal queued in this pass is also tracked in
        // `fresh` below, so a second timer aiming at the same thread in the
        // same pass still counts an overrun rather than double-queueing. The
        // blocked mask rides along because a process-directed expiry has to
        // find a thread that will actually take the signal.
        let mut targets: alloc::vec::Vec<(TaskId, TaskId, bool, signal::Pending, signal::Pending)> =
            alloc::vec::Vec::with_capacity(MAX_TASKS);
        for (i, slot) in self.tasks.iter().enumerate() {
            if let Some(task) = slot {
                targets.push((
                    TaskId(i),
                    task.tgid,
                    task.exited,
                    task.signals,
                    task.blocked,
                ));
            }
        }
        // Every thread's live CPU, taken **before** the mutable walk below:
        // a `CLOCK_THREAD_CPUTIME_ID` timer reads the counter of the thread
        // that created it, and that task is usually not the one whose timer
        // table is being walked, so the read needs its own borrow (`§6.168`).
        // `targets` already copied what the scan needs about each task; this is
        // the same discipline one field further.
        let thread_cpus: alloc::vec::Vec<(TaskId, u64, u64)> = self
            .tasks
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                let task = slot.as_ref()?;
                Some((
                    TaskId(i),
                    self.generations[i],
                    task.cpu_user
                        .load(Ordering::Relaxed)
                        .saturating_add(task.cpu_system.load(Ordering::Relaxed)),
                ))
            })
            .collect();
        // Step 2: walk the timers and decide what each expiry does.
        let mut deliver: alloc::vec::Vec<(TaskId, u8, signal::SigInfo)> = alloc::vec::Vec::new();
        let mut fresh: alloc::vec::Vec<(TaskId, u8)> = alloc::vec::Vec::new();
        // Expiries that found their own signal still pending: the record
        // waiting on the target now has a larger overrun than the one it was
        // queued with, and Linux's reader sees the *current* count rather than
        // the count at queueing time - measured on 7.2.14, five expiries of a
        // 50 ms timer left one record reading `si_overrun` near the count (`life2.c`). The
        // target can be a task other than the timer's owner, so the write is
        // collected here and applied in step 3 with the deliveries.
        let mut bump: alloc::vec::Vec<(TaskId, u8, i32)> = alloc::vec::Vec::new();
        let mut any_armed = false;
        for (i, slot) in self.tasks.iter_mut().enumerate() {
            let Some(task) = slot.as_mut() else {
                continue;
            };
            let owner = TaskId(i);
            // Only the leader's table is a group's timers. A zombie leader's
            // is still the group's while a thread of the group is alive - the
            // case a worker-created timer outliving its group's leader shows.
            let leader = task.tgid == owner;
            if !leader {
                continue;
            }
            let group_live = targets
                .iter()
                .any(|(_, tgid, exited, _, _)| *tgid == owner && !*exited);
            // What a CPU-time timer's clock reads now: the group's own charged
            // CPU, the same pair `clock_gettime(CLOCK_PROCESS_CPUTIME_ID)`
            // answers from (`§6.123`). Read before the timers are borrowed.
            let group_now = {
                let (utime, stime, _, _) = task.mm.cpu_all();
                utime.saturating_add(stime)
            };
            for timer in task.timers.iter_mut().flatten() {
                // A `CLOCK_THREAD_CPUTIME_ID` timer reads its own thread's
                // counter, which is not the group's: measured, a creator's CPU
                // fires it and the main thread's does not (`§6.168`). The
                // lookup is by slot **and generation**, because a recycled slot
                // names a stranger.
                let thread_now = timer.clock.thread().and_then(|(id, generation)| {
                    thread_cpus
                        .iter()
                        .find(|(slot, generation_of, _)| {
                            *slot == id && *generation_of == generation
                        })
                        .map(|(_, _, cpu)| *cpu)
                });
                let now = timer.clock.now(wall_now, group_now, thread_now);
                if !timer.expired(now) {
                    if timer.deadline.is_some() {
                        any_armed = true;
                    }
                    continue;
                }
                // Reload before anything else, so an expiry is never lost to
                // a refusal below: a periodic timer coalesces the periods a
                // late check skipped exactly the way an itimer does, and a
                // one-shot disarms.
                match timer.deadline {
                    Some(d) if timer.interval_ticks > 0 => {
                        let mut next = d + timer.interval_ticks;
                        while next <= now {
                            next += timer.interval_ticks;
                        }
                        timer.deadline = Some(next);
                        any_armed = true;
                    }
                    _ => timer.deadline = None,
                }
                // Who the expiry targets: nowhere, a live thread of the
                // group (Linux's process-directed `SIGEV_SIGNAL`), or the
                // named thread - resolved here, because a `SIGEV_THREAD_ID`
                // thread can have left the group since the timer was made. A
                // timer whose thread is gone stays armed and silent, which is
                // what Linux's does; only the delivery is skipped.
                //
                // The process-directed choice prefers a thread that does not
                // block the signal, the leader first: Linux leaves the signal
                // on the group's shared set where any unblocked thread takes
                // it, and this kernel's pending set is per task, so it picks
                // the thread Linux would have found - naming the divergence
                // when every thread blocks it (the record then waits on one
                // task instead of on the group).
                let target = match timer.notify {
                    TimerNotify::None => continue,
                    TimerNotify::Signal => {
                        if !group_live {
                            continue;
                        }
                        let takes =
                            |blocked: signal::Pending| blocked & signal::bit(timer.signo) == 0;
                        targets
                            .iter()
                            .find(|(id, tgid, exited, _, blocked)| {
                                *tgid == owner && !*exited && *id == owner && takes(*blocked)
                            })
                            .or_else(|| {
                                targets.iter().find(|(_, tgid, exited, _, blocked)| {
                                    *tgid == owner && !*exited && takes(*blocked)
                                })
                            })
                            .or_else(|| {
                                targets
                                    .iter()
                                    .find(|(_, tgid, exited, _, _)| *tgid == owner && !*exited)
                            })
                            .map(|(id, _, _, _, _)| *id)
                    }
                    TimerNotify::Thread(t) => targets
                        .iter()
                        .find(|(id, _, _, _, _)| *id == t)
                        .filter(|(_, tgid, exited, _, _)| !*exited && *tgid == owner)
                        .map(|(id, _, _, _, _)| *id),
                };
                let Some(target_id) = target else {
                    continue;
                };
                // A standard signal is not queued, so an expiry that finds
                // its own last signal unread has nowhere to go but the
                // overrun count - Linux's own semantics for this class.
                //
                // Both signal classes do this. The count is the *record's*, and
                // a real-time signal's record lives in `rtq` rather than in
                // `siginfo`, so the two paths differ only in where the bump
                // lands - not in whether there is one. Measured on 7.3.4 with
                // `SIGALRM` and `SIGRTMIN+3` side by side: identical records,
                // identical counts (the life2.c probe). The
                // real-time half matters because `SIGRTMIN` is exactly the
                // signal musl's `SIGEV_THREAD` helper arms its timer with.
                let pending_there = targets
                    .iter()
                    .find(|(id, _, _, _, _)| *id == target_id)
                    .is_some_and(|(_, _, _, signals, _)| *signals & signal::bit(timer.signo) != 0)
                    || fresh.contains(&(target_id, timer.signo));
                if pending_there {
                    timer.overrun += 1;
                    bump.push((target_id, timer.signo, timer.overrun as i32));
                } else {
                    // A fresh record: its own count starts at 0.
                    //
                    // `last_overrun` is deliberately **not** touched here, and
                    // that is measured rather than argued: a repeating timer
                    // keeps firing after its record was read, so a reset at this
                    // point would take `timer_getoverrun` back to 0 in the
                    // window between the read and the caller's ask. Linux keeps
                    // the last *delivered* number until the next delivery
                    // (the life2.c probe: read 9, then three more
                    // unread expiries, door still 9 - which is what an
                    // implementation that reset here answered 0 to). The value
                    // moves in `Task::note_timer_delivered`, at the delivery.
                    timer.overrun = 0;
                    // The record carries the handle and the count as well as
                    // the payload, because Linux's `_timer` member is all
                    // three: a signalfd reader sees `ssi_tid`/`ssi_overrun`
                    // and a handler sees `si_timerid`/`si_overrun` at wire
                    // offsets 16 and 20, which is why the fields ride on the
                    // record rather than being fetched at the read
                    // (the dump.c/life2.c probes).
                    let info =
                        signal::SigInfo::timer(timer.signo, timer.id, timer.overrun, timer.value);
                    fresh.push((target_id, timer.signo));
                    deliver.push((target_id, timer.signo, info));
                }
            }
        }
        // Step 3: deliver, one target at a time, and wake it. The record goes
        // through `queue_signal`, so the pending bit and its `siginfo_t` are
        // set together the way every other raise site sets them.
        for (target, signo, info) in deliver {
            if let Some(task) = self.tasks.get_mut(target.0).and_then(Option::as_mut)
                && !task.exited
            {
                queue_signal(task, signo, info);
                self.sched.wake(target);
            }
        }
        // The overrun counts collected in step 2, written into the record that
        // is already waiting for its reader. A record whose slot no longer
        // holds this signal - the reader got there first, or another sender
        // replaced it - is left alone: the count it names belongs to a timer
        // whose record has gone.
        //
        // Which record that is depends on the class, and both classes have one:
        // a standard signal's sits in `siginfo`, a real-time one's in `rtq`.
        // The first version of this loop skipped the real-time half, so a timer
        // armed on `SIGRTMIN` - every `SIGEV_THREAD` timer musl makes - handed
        // its reader a count that never moved off 0.
        for (target, signo, overrun) in bump {
            let Some(task) = self.tasks.get_mut(target.0).and_then(Option::as_mut) else {
                continue;
            };
            if task.exited {
                continue;
            }
            if crate::sched::signal::is_rt(signo) {
                task.rtq.bump_overrun(signo, overrun);
                continue;
            }
            let slot = (signo as usize).min(crate::sched::signal::SIGINFO_SLOTS - 1);
            if task.siginfo[slot].signo == signo as i32 {
                task.siginfo[slot].overrun = overrun;
            }
        }
        POSIX_TIMERS_ARMED.store(any_armed, Ordering::Relaxed);
    }

    /// Wake every task whose `clock_nanosleep` on `CLOCK_PROCESS_CPUTIME_ID`
    /// has had its CPU time run down.
    ///
    /// The wait names a **CPU** instant, not a point on the wall clock, so it
    /// carries no deadline in the sleep queue: the honouring tick is the one
    /// `charge_cpu` adds to the group's `utime + stime`, and the crossing is
    /// noticed here - beside [`Self::check_posix_timers`] - because the
    /// scheduler already looks at the clock each turn and this walk may
    /// allocate the ready queue's growth, which the tick handler may not. A
    /// group's CPU can be spent by any of its threads (and on any core), so
    /// the reading is the sleeper's own `Mm::cpu_all`, the same one
    /// `clock_gettime(CLOCK_PROCESS_CPUTIME_ID)` answers with.
    ///
    /// The scan is gated on [`CPU_SLEEPERS`]: an empty machine pays one atomic
    /// load per turn instead of a walk of every slot.
    pub(crate) fn check_cpu_sleeps(&mut self) {
        if CPU_SLEEPERS.load(Ordering::Relaxed) == 0 {
            return;
        }
        for (slot, entry) in self.tasks.iter().enumerate() {
            let Some(task) = entry.as_ref() else {
                continue;
            };
            let Some(target) = task.cpu_sleep_target else {
                continue;
            };
            let (utime, stime, _, _) = task.mm.cpu_all();
            if utime.saturating_add(stime) >= target {
                self.sched.wake(TaskId(slot));
            }
        }
    }

    /// The scheduler's whole turn: fire timers, bury the dead, move the
    /// clock on, choose. `None` means there is nothing to run and the caller
    /// should idle.
    pub(crate) fn next_turn(&mut self) -> Option<(*mut Context, *const Context)> {
        // One core asking "what runs next?" is one scheduler turn. The counter
        // was written for the stall instrument and had no caller until
        // 2026-12-12, so every `0 scheduler turn(s)` a capture printed was a
        // dead reading rather than "the machine is not livelocked"
        // (`docs/notes/` §17).
        crate::sched::latency::note_scheduler_turn();
        // The clock work below belongs to the core that owns the tick. An AP
        // that ran it would arm the machine's one-shot with its own idea of the
        // earliest deadline - cancelling the boot processor's arm - and would
        // advance waits its timer never fires; so a core that is not the boot
        // processor only picks, and only from what it may run.
        // Collecting a death is not a clock job: with user tasks waking on
        // application processors, a parent's `waitpid` can return there while
        // the boot core is parked, and a slot left unreaped until the boot's
        // next turn is a pid a `pidfd_open` still finds (`t-process-madvise`'s
        // reaped-child claim, `docs/notes/` §17). Every core's turn reaps; the
        // clock work below stays on the one core that owns the tick.
        self.reap();
        if Self::core_slot() == 0 {
            self.check_itimers();
            self.check_posix_timers();
            self.check_cpu_sleeps();
            // The clock's finest reading, because a deadline is now a nanosecond
            // one (§10.7). A tick-only reading would make every sub-tick wait wake
            // at the tick above its deadline and waste the one-shot that fired here.
            // A wake out of an **uninterruptible** sleep marks its owner's core:
            // the tick that ends such a park finds the sleeper already ready, and
            // the interval the core spent idle was still the waiter's, so that
            // tick is `iowait` (`cpustat::note_uninterruptible_wake`).
            let tasks = &self.tasks;
            self.sched
                .advance_with(hal::since_boot_nanos(), |id, uninterruptible| {
                    if uninterruptible && let Some(task) = tasks.get(id.0).and_then(Option::as_ref)
                    {
                        crate::sched::cpustat::note_uninterruptible_wake(task.home_core as usize);
                    }
                });
            self.arm_next_wake();
        }
        // The picker hands back a queued id, and a queue can hold one that is
        // no longer a task: a task puts itself back when it yields or sleeps
        // without asking anything about itself first, and a slot the reaper
        // freed - or a task a group exit marked - cannot be run. Dropping the
        // id here is the answer, and this is the one place that can give it:
        // the queues are the scheduler's, and the table is the only thing that
        // knows whether the task behind an id is still one. `Scheduler::retire`
        // says the same thing from the other side: "a task left queued after
        // its slot went away is a pid the picker would dereference into
        // nothing", and `retire` is called for the siblings of a group exit
        // only - every other route to that state lands here.
        let picked = {
            // Disjoint field borrows: the predicate reads `tasks` while the
            // queue it filters is `sched`, and both are fields of `self`.
            let slot = Self::core_slot();
            // The task this core is running right now is not a candidate: a
            // queue can name it while it is still on the core (a yield pushes
            // it back before the switch), and switching a task to itself
            // restores its context on whatever stack is live - which the
            // machine reports as `rsp ... is outside this task's stack`.
            let running = self.cur();
            let Table {
                sched,
                tasks,
                currents,
                switching_from,
                ..
            } = self;
            if slot == 0 {
                // `ap_runnable` means "only a core other than this one may run
                // it": the boot processor must leave such a task on the queue,
                // or a probe meant to prove an AP dispatches would be run by
                // the boot instead and nothing would be proven. Otherwise the
                // task's mask decides - `may_run_on` asks it - and a user task
                // whose mask names this core is the boot's to run, since the
                // boot restores a user address space as every core does
                // (`docs/notes/` §13.16).
                let mut own = |id: TaskId| {
                    tasks[id.0].as_ref().is_some_and(|task| {
                        !task.exited
                            && id != running
                            && !currents.contains(&id)
                            && !switching_from.contains(&id)
                            && !task.ap_runnable
                            && Self::may_run_on(task, 0)
                    })
                };
                // Ask before taking: the same question a second pass would ask
                // when a core has nothing of its own and goes looking in
                // another core's share. Until that pass exists the answer only
                // says whether `pick_matching` would find anything, so the
                // choice is the one this arm made before.
                if sched.has_matching_on(0, &mut own) {
                    sched.pick_matching_on(0, &mut own)
                } else {
                    // Nothing of this core's own: steal the highest-band task
                    // another core's queue holds and this core may run. The
                    // predicate is the same one - an idle core does not take
                    // work it would have to refuse on arrival.
                    sched.steal_matching(0, &mut own)
                }
            } else {
                // Any task whose mask names this core: the run queue is one
                // queue, and a task that needs no address space of its own can
                // be picked where it stands. A **user** task is picked here too
                // because this core restores its address space in `prepare`
                // (`switch_to_root` is this core's, `docs/notes/` §13.16), and
                // the mask is the only question - a task that never expressed
                // one answers online, which is "wherever there is room".
                let mut own = |id: TaskId| {
                    tasks[id.0].as_ref().is_some_and(|task| {
                        if task.exited
                            || id == running
                            || currents.contains(&id)
                            || switching_from.contains(&id)
                        {
                            return false;
                        }
                        if task.ap_runnable {
                            return true;
                        }
                        // `home_core` scopes the work to one core already; the
                        // global "may application processors work yet" flag that
                        // used to stand here was a second door, and a closed one
                        // hid a queued task from a core that had landed
                        // (measured: quiet for 1 s, and 200 ms more after an SGI).
                        Self::may_run_on(task, slot)
                    })
                };
                if sched.has_matching_on(slot, &mut own) {
                    sched.pick_matching_on(slot, &mut own)
                } else {
                    // An idle core with nothing of its own takes from another
                    // core's queue - the balancer's second pass.
                    sched.steal_matching(slot, &mut own)
                }
            }
        };
        if let Some(id) = picked
            && let Some(task) = self.tasks[id.0].as_mut()
            && (task.home_core as usize) % crate::percpu::MAX_CPUS != Self::core_slot()
        {
            task.home_core = Self::core_slot() as u32;
        }
        match picked {
            Some(id) => {
                LAST_RAN_SLOT.store(id.0, core::sync::atomic::Ordering::Relaxed);
                Some(self.enter(id))
            }
            None => None,
        }
    }

    /// Arm the machine's one-shot for the earliest wait the next tick would be
    /// too late for, or cancel it when there is none.
    ///
    /// This runs on every turn, and recomputing the *earliest* deadline each time
    /// is what keeps the notes' coalescing trap shut: an arm that merely pushed a
    /// new instant could postpone a deadline somebody else had already armed, and
    /// the postponement would only show up under load. Asking the heap for its
    /// minimum and programming exactly that is idempotent by construction.
    ///
    /// Nothing here is done on a machine that cannot wake between ticks: it has
    /// no one-shot to arm, and `SUB_TICK_WAKE` is its own statement of that.
    fn arm_next_wake(&mut self) {
        if !hal::SUB_TICK_WAKE {
            return;
        }
        let now = hal::since_boot_nanos();
        let per_tick = hal::ns_per_tick();
        // The instant the periodic clock next advances; a deadline at or after it
        // is the PIT's to serve. The port answers the *real* boundary where it
        // can - the tick's phase is not the clock's zero, and dividing the clock
        // put a boundary most of a period away from the tick, so waits in that
        // gap waited for one that was never armed (`docs/notes/` §10.17). The
        // division stays as the fallback for a port that cannot name it.
        let next_tick = hal::next_tick_ns()
            .filter(|boundary| *boundary > now)
            .or_else(|| {
                now.checked_div(per_tick)
                    .and_then(|t| (t + 1).checked_mul(per_tick))
            });
        let arm = match (self.sched.next_deadline(), next_tick) {
            (Some(deadline), Some(boundary)) if deadline < boundary => Some(deadline),
            // A `None` here cancels an arm whose wait was woken by an event and
            // is no longer the earliest - without it a stale one-shot would fire
            // into a turn that has nothing to wake.
            _ => None,
        };
        hal::arm_wake_ns(arm);
    }

    /// Slot 1 is left free on purpose - it is init's pid - and the top slot is
    /// the scheduler's. Everything between them is first come, first served.
    pub(crate) fn alloc_slot(&mut self) -> Option<usize> {
        // A slot's number is recycled; the core that ran the previous tenant
        // may still have that number in `currents`. The picker now refuses any
        // id a core's `currents` names (Linux's `on_cpu`), so a stale name
        // would keep the next tenant off every queue for ever. Clearing the
        // names of dead slots here is the one place that can do it before a
        // new task is published.
        let named: [TaskId; crate::percpu::MAX_CPUS] = self.currents;
        for (core, id) in named.iter().enumerate() {
            if *id != SCHED_ID && self.tasks[id.0].is_none() {
                self.currents[core] = SCHED_ID;
            }
        }

        // The scheduler slots come off the top of the table, one per core, and
        // are written into directly by `init_core_scheduler`: they must never
        // be handed to a program, or a core would have no saved context of its
        // own to hand over to.
        let slot = (FIRST_ALLOC_SLOT..MAX_TASKS - crate::percpu::MAX_CPUS)
            .find(|&slot| self.tasks[slot].is_none())?;
        // The previous tenant may have died inside a trap, where the guard's
        // `Drop` never ran; the new tenant must not inherit that depth (it
        // would refuse to park on the console for ever, `sched::irqctx`).
        crate::sched::irqctx::reset(slot);
        // The new tenant's identity. Bumping here rather than on release means
        // a freed slot keeps the dead tenant's number until somebody takes it,
        // so a pidfd that outlives the task reads "gone" either way - the slot
        // is empty, or its number is not the one the descriptor recorded.
        // The debug registers are loaded per tenant and the cache is keyed on
        // the slot; a new tenant must not inherit the previous one's watchpoints.
        super::trace::forget_debug_regs();
        self.generations[slot] = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
        // A slot taken is a task made: `/proc/stat`'s `processes`, which Linux
        // counts in `copy_process` and therefore counts threads in too. The
        // scheduler's own reserved slot never comes through here (`create_at`
        // names it), so the count is of tasks the machine spawned.
        crate::sched::cpustat::count_task();
        Some(slot)
    }

    /// Allocate a slot, a stack and a bootstrap context for a kernel task. The
    /// task is not queued: the scheduler is created before there is a policy to
    /// queue it in, and must never be queued at all.
    pub(crate) fn create(
        &mut self,
        body: impl FnOnce() + 'static,
        priority: Priority,
        interruptible: bool,
    ) -> TaskId {
        let slot = self
            .alloc_slot()
            .expect("the kernel's own task creation has a slot at boot");
        self.create_at(slot, body, priority, interruptible)
    }

    /// [`create`](Self::create) in a slot the caller names, for the one task
    /// that cannot take whatever is free: the scheduler, whose slot is
    /// reserved so that it never collides with a pid.
    pub(crate) fn create_at(
        &mut self,
        slot: usize,
        body: impl FnOnce() + 'static,
        priority: Priority,
        interruptible: bool,
    ) -> TaskId {
        assert!(self.tasks[slot].is_none(), "slot {slot} is already taken");
        drop_retired(TaskId(slot));

        let stack = Stack::new();
        // Safety: the stack was just allocated and nothing else can reach it, so
        // the space below its top is ours to write the bootstrap state into.
        let context = unsafe { hal::bootstrap(stack.top(), task_entry, slot, interruptible) };

        self.tasks[slot] = Some(Task {
            context,
            cpu_user: core::sync::atomic::AtomicU64::new(0),
            cpu_system: core::sync::atomic::AtomicU64::new(0),
            cpu_sleep_target: None,
            wall_sleep: None,
            rchar: core::sync::atomic::AtomicU64::new(0),
            wchar: core::sync::atomic::AtomicU64::new(0),
            syscr: core::sync::atomic::AtomicU64::new(0),
            syscw: core::sync::atomic::AtomicU64::new(0),
            nvcsw: core::sync::atomic::AtomicU64::new(0),
            minflt: core::sync::atomic::AtomicU64::new(0),
            majflt: core::sync::atomic::AtomicU64::new(0),
            nivcsw: core::sync::atomic::AtomicU64::new(0),
            start_nanos: crate::hal::since_boot_nanos(),
            // A kernel task has no System V adjustments to record or apply.
            sem_undo: None,
            fpu_live: false,
            priority,
            stack: Some(stack),
            exited: false,
            group_exit: None,
            ap_runnable: false,
            home_core: my_core(),
            last_core: u32::MAX,
            affinity: u64::MAX,
            body: Some(Box::new(body)),
            space: None,
            user: false,
            left_group: false,
            mm: Mm::new(TaskId(slot), 0, alloc::vec::Vec::new()),
            clear_tid: None,
            // `set_robust_list` has not run: `fork` does not inherit a
            // registration, and a thread registers its own.
            robust_head: core::sync::atomic::AtomicUsize::new(0),
            released: false,
            tgid: TaskId(slot),
            user_entry: None,
            user_resume: None,
            signals: 0,
            siginfo: [signal::SigInfo::ZERO; signal::SIGINFO_SLOTS],
            rtq: signal::RtQueue::new(),
            blocked: 0,
            saved_blocked: 0,
            temporary_blocked: false,
            dispositions: signal::SignalHand::new(signal::Actions::default()),
            alt_stack: None,
            fds: crate::vfs::file::kernel_fds(),
            fs: crate::sched::FsStruct::new(crate::abi::DEFAULT_UMASK),
            fs_ns: None,
            parent: None,
            // Nothing waits for a kernel task, so the kind it was "born to
            // report" is unobservable; `SIGCHLD` is the shape a `fork` child
            // has, which is what these tasks are descended from.
            exit_signal: signal::SIGCHLD,
            pgid: TaskId(0),
            session: TaskId(0),
            ctty: None,
            identity: Identity::default(),
            // A kernel task starts in the machine's own namespace, the one
            // every task is born in until something unshares.
            // The machine's one UTS namespace (`crates/uts`'s `init` keeps the
            // first). The id is minted here because the pool is the kernel's;
            // only the first call's is worn, and a number nothing wears is the
            // price of a leaf that cannot mint its own.
            uts: crate::uts::init(crate::vfs::ns::mint()),
            // The machine's own PID namespace: the one a boot begins in, whose
            // numbers are the task slots themselves. A task created here is
            // registered nowhere - the init namespace's `task_of` is the
            // identity - so this is the field pair every task starts with and
            // nothing observable changes until something unshares.
            pid_ns: super::root_ns(),
            pid_ns_children: super::root_ns(),
            // The machine's own time namespace, in both slots: a kernel task is
            // in it and creates its children in it, which is the `pid_ns` pair
            // above replayed for the clocks. It is frozen from the moment it
            // exists - `init` is in it - which is why the offsets file refuses
            // every write on a machine that never unshared.
            time_ns: crate::vfs::ns::machine_time_ns(),
            time_ns_children: crate::vfs::ns::machine_time_ns(),
            // The machine's own user namespace: the identity map, so every id
            // reads back as itself and no reader changes until something
            // unshares.
            user_ns: crate::vfs::ns::machine_user_ns(),
            cgroup_ns: None,
            // The machine's own network namespace, which is `None`: every socket
            // call resolves to the stack the boot built.
            net_ns: None,
            // And the machine's own IPC namespace, `None` for the same reason:
            // every SysV and POSIX queue resolves to the tables the boot made.
            ipc_ns: None,
            // No parent-death signal: nothing has asked for one.
            pdeathsig: 0,
            // And not a subreaper: init is the machine's only one at boot.
            subreaper: false,
            // No privilege given up yet, and none asked for.
            no_new_privs: false,
            rlimits: default_rlimits(),
            seccomp_strict: false,
            seccomp_filters: Vec::new(),
            oom_score_adj: 0,
            oom_score_adj_min: 0,
            syscall: None,
            nice: 0,
            ioprio: 0,
            brk_base: 0,
            brk_pages: 0,
            mmap_cursor: crate::mm::elf::MMAP_BASE,
            stack_top: USER_STACK_TOP,
            exe: alloc::string::String::new(),
            argv: alloc::sync::Arc::new(alloc::vec::Vec::new()),
            // A kernel task or the boot task: no image, so nothing was handed
            // to it and `/proc/<pid>/environ` reads empty - the honest answer
            // for a thread that was never exec'd.
            env: alloc::sync::Arc::new(alloc::vec::Vec::new()),
            child_tid: 0,
            tls: 0,
            itimers: [None; 3],
            timers: [None; TIMER_SLOTS],
            next_timer_id: 0,
            trace: Tracing::default(),
        });
        self.publish_tenant(slot);
        TaskId(slot)
    }

    /// Free every task that has exited and been collected.
    ///
    /// Runs on the scheduler's stack, which is the only place it is safe to
    /// do: the task that exited is not running any more, but its stack is
    /// where it was.
    ///
    /// A task whose exit code is still waiting to be taken keeps its slot - it
    /// is the zombie a `wait` has not reached yet. Freeing it early would hand
    /// the pid to a new task, and the parent asking for that pid would be told
    /// about the wrong death. `discard_exit_code` is how a code nobody will
    /// ever want is cleared, which lets the slot go.
    /// Give back everything an exited process owned, at its exit rather than at
    /// its reap.
    ///
    /// A process stops needing its memory and its descriptors the moment it
    /// stops running. Releasing them only once its parent has collected its exit
    /// code would leave a zombie holding every pipe it ever wrote to open, and
    /// whoever is reading the other end would wait for an end-of-file that
    /// cannot arrive until the parent gets round to waiting - which, for the
    /// second stage of a pipeline, is exactly the order that deadlocks.
    ///
    /// What stays is the slot: a zombie still has a pid, a parent, and a code
    /// for that parent to read. Only the stack goes, and only in [`Self::reap`].
    pub(crate) fn release_exited(&mut self) {
        // Which tasks are waiting to be released, and which address space each
        // one's memory lives in. Both are collected before any of them is
        // touched: releasing a task borrows the slot it sits in, and asking
        // *then* which space its group runs on would borrow the table twice.
        let me = self.cur();
        let due: alloc::vec::Vec<(usize, Option<TaskId>)> = self
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, task)| task.as_ref().is_some_and(|t| t.exited && !t.released))
            .filter(|(slot, _)| {
                let id = crate::sched::policy::TaskId(*slot);
                // A task still on a core has not finished running: `exec`'s
                // `end_group_siblings` marks a sibling exited while it may be
                // inside a syscall on another core, and releasing its address
                // space here would free the tables and frames that core is
                // about to `sysret` through (`docs/notes/` §8.0.59). The exit
                // path still releases the leaving task itself (`id == me`): it
                // is in the kernel's exit sequence and runs no user code
                // again.
                id == me || (!self.currents.contains(&id) && !self.switching_from.contains(&id))
            })
            .map(|(slot, _)| {
                let id = crate::sched::policy::TaskId(slot);
                (slot, Some(self.space_owner(id)))
            })
            .collect();

        // Priority-inheritance futex words this batch still holds. A task that
        // dies holding one owes its waiters an answer, and the words live in
        // its memory: this runs before the loop below frees any of it. The
        // words are stored through the same ring-0 writer `write_clear_tid`
        // uses, then the waiters are woken once the table is free again.
        let mut pi_words: alloc::vec::Vec<(TaskId, usize, u32)> = alloc::vec::Vec::new();
        let mut pi_wake: alloc::vec::Vec<TaskId> = alloc::vec::Vec::new();
        for (slot, _) in &due {
            let id = crate::sched::policy::TaskId(*slot);
            let mut words = alloc::vec::Vec::new();
            let mut wake = alloc::vec::Vec::new();
            crate::sched::futex::release_pi(id, &mut words, &mut wake);
            for (address, word) in words {
                pi_words.push((id, address, word));
            }
            pi_wake.extend(wake);
        }
        for (owner, address, word) in pi_words {
            self.write_pi_word(owner, address, word);
        }
        for task in pi_wake {
            crate::sched::wake(task);
        }

        // **Linux's `exit_robust_list`**: a thread that dies holding a robust
        // mutex owes its waiters the same answer a PI holder does. The list
        // lives in the dying task's memory, so it is walked here - before the
        // loop below frees any of it - and each lock word it names is marked
        // `FUTEX_OWNER_DIED`. Measured on Linux 7.2.14 (`r.c`): after a thread
        // exits holding a robust lock, its word reads `0x40000000` - the died
        // bit with the owner cleared, and no `WAITERS` bit when nobody waited.
        //
        // The walk is the two-phase shape `release_pi` above uses: collect
        // (owner, address, word, wake) while the table is borrowed, then write
        // each word through `write_robust_word` and wake the queued waiter once
        // it is free again.
        //
        // The decision per word is `futex::robust_death`'s, not this loop's: a
        // word whose owner bits name a *live* thread is not the dying thread's
        // lock and must be left alone, and a pending entry whose owner is
        // already cleared owes a wake and no store. Both were measured
        // (`death_matrix.c`, Linux 7.3.6) after the first version marked every
        // non-zero word and woke nobody.
        let mut robust_words: alloc::vec::Vec<(TaskId, usize, u32)> = alloc::vec::Vec::new();
        let mut robust_wakes: alloc::vec::Vec<usize> = alloc::vec::Vec::new();
        for (slot, _) in &due {
            let id = crate::sched::policy::TaskId(*slot);
            // A thread has no address space of its own: the list it walked
            // lives in its group leader's, so the owner is asked for the root
            // rather than the dying task's own field (which a thread leaves
            // `None` - the shape that made the first version of this walk
            // silently skip every worker thread).
            let owner = self.space_owner(id);
            let Some(root) = self
                .tasks
                .get(owner.0)
                .and_then(|t| t.as_ref())
                .and_then(|task| task.space.as_ref().map(|space| space.root()))
            else {
                continue;
            };
            let head = self.task(id).robust_head.load(Ordering::Relaxed);
            // The owner bits a libc writes into a robust word are the **thread's
            // own** number, so the comparison inside `robust_death` needs it -
            // the group leader's number would mark a worker's lock as another
            // task's and skip it. Asked of the task's own namespace directly:
            // `sched::pid_number_of` takes the table this loop already holds.
            let tid = self
                .tasks
                .get(id.0)
                .and_then(|t| t.as_ref())
                .map(|task| task.pid_ns.number_of(id.0).unwrap_or(id.0 as u32))
                .unwrap_or(id.0 as u32);
            // The reader is this module's user-copy door: the walk in
            // `futex` owns the layout, and this owns how another task's
            // memory is read.
            let walked = crate::sched::futex::walk_robust_list(head, |at, bytes| {
                crate::sched::runtime::child_exit::read_user_of(root, at, bytes)
            });
            for word in walked {
                let (store, wake) = crate::sched::futex::robust_death(&word, tid);
                if let Some(store) = store {
                    robust_words.push((id, word.address, store));
                }
                if wake && !robust_wakes.contains(&word.address) {
                    robust_wakes.push(word.address);
                }
            }
        }
        for (owner, address, word) in robust_words {
            self.write_robust_word(owner, address, word);
        }
        // After the writes, so a woken waiter reads the marked word rather than
        // the old one: a sleeper released before its word moved would find the
        // owner it expected and park again, which is the lost wakeup the
        // futex table exists to avoid.
        //
        // On the deferred queue rather than here: `release_exited` runs with the
        // table borrowed, and `futex::wake` takes that table again - two
        // `&mut Table`s from one `UnsafeCell`, which is the undefined behaviour
        // `t-exec-de-thread` fired as a bare `trap sig=4` on aarch64.
        // `drain_release` runs outside the borrow, which is where a wake is a
        // schedule rather than a re-entry.
        if !robust_wakes.is_empty() {
            queue_robust_wake(robust_wakes);
        }

        // The words the leaving threads named, written after the loop rather
        // than inside it: the write reaches into the leader's task, and the
        // loop already holds a mutable borrow of the table.
        let mut clear_tids: alloc::vec::Vec<(Option<TaskId>, usize)> = alloc::vec::Vec::new();

        // Which **tasks** still name each due task's descriptor table. A
        // `CLONE_FILES` sibling names the same one and must not have it
        // emptied underneath it, so this is the question the release below
        // asks - not how many `Arc`s point at the table (see the gate's own
        // comment for why those are two different numbers). Collected before
        // the loop below borrows the slots mutably.
        //
        // Only a task that is **still running** is a user. A task that has
        // exited and not yet been released is on its way out too, and of a
        // `CLONE_FILES` group the last one out is the one that closes the
        // table: counting the others would make every member skip, and since
        // `released` is set for each of them in this same pass none would ever
        // look again.
        //
        // A count, not a bitmask: `MAX_TASKS` is 256 and a `u64` mask would
        // fold slot 64 onto slot 0 - which is the exact shape of bug this
        // whole change exists to stop, so the wide question gets a wide
        // answer.
        let mut sharing: Vec<usize> = alloc::vec![0; self.tasks.len()];
        for (slot, _) in &due {
            let Some(Some(task)) = self.tasks.get(*slot) else {
                continue;
            };
            let me = Arc::as_ptr(&task.fds);
            let mut users = 0usize;
            for (other, cand) in self.tasks.iter().enumerate() {
                let Some(cand) = cand.as_ref() else { continue };
                if other != *slot && !cand.exited && Arc::as_ptr(&cand.fds) == me {
                    users += 1;
                }
            }
            sharing[*slot] = users;
        }
        for (slot, group) in due {
            let share_count = sharing[slot];
            let Some(task) = self.tasks[slot].as_mut() else {
                continue;
            };
            task.released = true;
            // Linux's `exit_task_namespaces` runs at the end of `do_exit`, so a
            // zombie holds no `nsproxy` and its namespace pins die with the
            // process, not with the reap. Measured on a current host
            // (`docs/notes/probes/probe_zombie_ns.c`): a zombie's
            // `/proc/<pid>/ns/{mnt,ipc,uts,net,cgroup,time}` answer `ENOENT`,
            // while `ns/user` and `ns/pid` still resolve - they live on the
            // credentials and the pid, and this kernel keeps them there too.
            // The objects go to the deferred queue for the reason the
            // descriptors do just below: dropping a mount table drops
            // `Arc<dyn Inode>`s, which is filesystem code running here would
            // take under the task table's borrow.
            let namespaces = NamespaceBatch {
                mount: task.fs_ns.take(),
                ipc: task.ipc_ns.take(),
                cgroup: task.cgroup_ns.take(),
            };
            if !namespaces.is_empty() {
                queue_namespaces(namespaces);
            }
            // A thread says where it left, and wakes whoever waits there:
            // `pthread_join` sleeps on a futex at exactly this address. The
            // word is written first and the sleepers woken after, because a
            // joiner that wakes early reads the word, finds the thread still
            // there and goes back to sleep.
            //
            // The address is **this task's own**, which is why it is read off
            // the task and not off the group: every thread names one at its
            // `clone`, and a joiner waits on the one its thread named. Held on
            // the shared `Mm` these overwrote each other, so the first thread
            // out cleared the second's word and the first's joiner never woke
            // (`docs/notes/` §4ac, measured with two threads and a plain
            // `pthread_join`).
            //
            // Read before the `last` branch below, not inside its `else`:
            // Linux clears the word for *every* thread that named one, and the
            // `else` skipped the one case that is not hypothetical here - the
            // last thread of a group whose joiner is `wait`ing on a word in
            // another address space (a forked child). The write is harmless
            // when the space is already gone, because [`Self::write_clear_tid`]
            // answers nothing for a task with no space.
            if let Some(address) = task.clear_tid {
                clear_tids.push((group, address));
            }
            // A thread that leaves does not take the group's memory with it:
            // its siblings are still running on the same frames. Only the last
            // one out does what a process exit has always done here.
            let last = task.mm.leave();
            if last {
                // The address space first: if its CR3 is the one loaded,
                // dropping it switches back to the kernel's own before any page
                // table is freed. The drop frees tables only, so the frames the
                // mappings pointed at come back separately below.
                drop(task.space.take());
                for frame in task.mm.take_frames() {
                    // A frame shared by a copy-on-write fork is released, not
                    // freed: the process that still maps it owns it now.
                    if mm::free_frame_ref(frame) {
                        mm::free_frames(frame, 0);
                    }
                }
            }

            // The descriptors are handed over rather than dropped: dropping a
            // pipe end wakes whoever was blocked on it, and this runs with the
            // task table borrowed. The scheduler drops them once it is out.
            //
            // Only a table this task owns outright is its to close. Every
            // kernel task starts on the one shared table, and emptying that
            // would close the console out from under all the others - the
            // table is shared, so the descriptors do not belong to the task
            // that happened to exit first.
            //
            // The question is whether any **task** still names the table, not
            // how many `Arc`s point at it. Those are different numbers, and
            // the difference is a pipe that never reaches end-of-file:
            //
            // `Arc<FdTable>` is cloned for reading as well as for owning.
            // Every descriptor question goes through `current_fds()` - which
            // clones the table to look one fd up - and `fds_of` and
            // `pidfd_fd_table` hand one out for `kcmp` and `pidfd_getfd`. Such
            // a clone says nothing about who owns the table, and gating on
            // `Arc::strong_count == 1` therefore refused to close a table that
            // no task named any more. Because `released` is set unconditionally
            // above, there was no second attempt either, so the corpse kept its
            // descriptors for the rest of the boot.
            //
            // What that costs was measured, not argued: a zombie's write end
            // on a pipe keeps `writers` above zero, `poll_hup()` stays false,
            // and the reader's `poll(..., -1)` never wakes. `cargo new` hung
            // that way in `poll` with timeout `-1` while the `rustfmt` it had
            // spawned sat in state `Z` still holding `fd 1`/`fd 2` on the two
            // pipes cargo was waiting to see close. The `heartbeat` build named
            // the shape exactly - `gone slot 12 … fds=3 strong=2 sharers=0`:
            // two `Arc`s, and not one task naming the table
            // (`docs/notes/03-filesystem.md` §3.47).
            //
            // Linux asks this of `files->count`, which only a `task_struct`
            // holds, and its `atomic_dec_and_test` is true for the last one.
            // This is that count.
            //
            // The kernel's own table is refused **by name** rather than by
            // count. Every kernel task starts on it, and emptying it would
            // close the console out from under all the others - a rule worth
            // stating where it is enforced, instead of one that used to fall
            // out of the static's own reference happening to keep the `Arc`
            // count above one.
            let last_user = share_count == 0
                && Arc::as_ptr(&task.fds) != Arc::as_ptr(&crate::vfs::file::kernel_fds());
            if last_user {
                let files = task.fds.take_all();
                if files.iter().any(|block| !block.is_empty()) {
                    // Every per-open-file resource the process was holding is
                    // released here, by the subsystems that own those resources
                    // rather than by this one: each registers a hook at boot and
                    // the list is walked in registration order, *before* the
                    // batch is parked for dropping, while the counts still say
                    // who owns what. Record locks come first, because a lock is
                    // keyed by `(device, inode)` and the inode is reached
                    // *through* a descriptor; then the socket, inotify, evdev and
                    // uinput state keyed by the open file description. What this
                    // function used to do instead was name `vfs::locks`,
                    // `net::socket::close_sockets_at_exit`, `vfs::inotify`,
                    // `drivers::virtio::input` and `drivers::uinput` one after
                    // another, which is what made the scheduler unbuildable
                    // without the VFS, the network and the drivers
                    // (`NOTES.md` §11.1.3, V-3, and `sched::exit` for the rule
                    // that the order is the registration order).
                    for block in &files {
                        crate::sched::exit::run(block, task.tgid.0 as u32);
                    }
                    queue_release(files);
                }
            }
        }

        for (owner, address) in clear_tids {
            if let Some(owner) = owner {
                self.write_clear_tid(owner, address);
            }
            crate::sched::futex::wake_all(address);
        }
    }

    /// Whether the missing page behind `address` is one an exit writer may
    /// bring in while the task table is borrowed.
    ///
    /// `populate_in`'s anonymous arm spends a frame and a zero fill and asks no
    /// object for anything, so it cannot park. Its frame-backed arm asks the
    /// object for the page (`MappedObject::page_at`), and a file's object reads
    /// the filesystem: a cache miss parks the task on the device - banned
    /// inside a `with_table` closure, `docs/notes/` §6.181 - while a hit takes
    /// the ext4 cache lock under the task-table lock, the inversion in
    /// `docs/notes/` §3.126. A frame-backed word is therefore brought in by the
    /// door that *names* it (`prefault_clear_tid`, called from
    /// `set_tid_address`, `clone` and `clone3`), where the caller is in a
    /// syscall and a fault may sleep; a page still absent here is left to the
    /// translation-checked store below, which refuses instead of faulting in
    /// ring 0.
    fn page_is_anonymous(mm: &Mm, address: usize) -> bool {
        match mm.vma_at(pframe::align_down(address, PAGE_SIZE)) {
            Some(vma) => matches!(vma.kind, crate::mm::vma::VmaKind::Anon),
            None => false,
        }
    }

    /// Zero the word an exiting thread named in `CLONE_CHILD_CLEARTID`.
    ///
    /// The word lives in the leader's address space and this runs on the
    /// scheduler, translating through whoever happens to be current - so the
    /// space is loaded for the write, and a page the group still shares with a
    /// fork parent is copied first. That copy is not a nicety:
    /// `user_accessible` deliberately counts a copy-on-write page as writable,
    /// because for ring 3 the fault handler answers the write, but this store
    /// is made in ring 0, where a fault is a panic rather than a copy.
    pub(crate) fn write_clear_tid(&mut self, owner: TaskId, address: usize) {
        let Some(task) = self.tasks[owner.0].as_mut() else {
            return;
        };
        let mm = task.mm.clone();
        let Some(root) = task.space.as_ref().map(|space| space.root()) else {
            return;
        };
        if let Some(space) = self.tasks[owner.0].as_mut().and_then(|t| t.space.as_mut()) {
            split_cow(space, &mm, address);
        }
        // The word can sit in a page the group has never touched - a thread's
        // TLS is mapped on demand by its libc. The store below is made in ring
        // 0, where a fault is a panic rather than a copy, so an anonymous page
        // is brought in here, where the table is already borrowed and asking
        // for it again would be a second `&mut Table`. A frame-backed page is
        // **not**: its object would read the filesystem under this borrow,
        // which may park (`docs/notes/` §6.181) and takes the ext4 cache lock
        // under the table's (§3.126). The door that named the word brought that
        // page in (`prefault_clear_tid`); a page still absent here is refused
        // by the store below on the missing translation.
        if hal::phys_for_virt_of(root, address).is_none() && Self::page_is_anonymous(&mm, address) {
            populate_in(self, root, address, true, false);
        }
        crate::hal::write_user_u32(root, address, 0);
    }

    /// Store a priority-inheritance futex word in a task's memory.
    ///
    /// The same three steps as [`write_clear_tid`](Self::write_clear_tid) and
    /// for the same reasons: a copy-on-write page is copied first (this store
    /// is ring 0, where a fault is a panic), an anonymous page nobody has
    /// touched is brought in through the table this call already holds, and
    /// only then is the word written. A frame-backed page is not brought in
    /// here for the reason that method's comment gives - the word was resident
    /// when its holder locked it, and a page still absent is refused rather
    /// than read from the filesystem under this borrow.
    pub(crate) fn write_pi_word(&mut self, owner: TaskId, address: usize, word: u32) {
        let Some(task) = self.tasks[owner.0].as_ref() else {
            return;
        };
        let mm = task.mm.clone();
        let Some(root) = task.space.as_ref().map(|space| space.root()) else {
            return;
        };
        if let Some(space) = self.tasks[owner.0].as_mut().and_then(|t| t.space.as_mut()) {
            split_cow(space, &mm, address);
        }
        if hal::phys_for_virt_of(root, address).is_none() && Self::page_is_anonymous(&mm, address) {
            populate_in(self, root, address, true, false);
        }
        crate::hal::write_user_u32(root, address, word);
    }

    /// Store one robust-futex word in a task's memory: the value `futex`'s
    /// `robust_death` decided, through the same ring-0 writer and the same COW
    /// break [`Self::write_pi_word`] above uses.
    ///
    /// The value is the caller's because the rows differ: a marked word keeps
    /// the `FUTEX_WAITERS` bit a sleeping waiter set (measured: the word after
    /// a death reads `0xc0000000`, not `0x40000000`), and clearing it would
    /// strand the waiter the same exit is about to wake.
    pub(crate) fn write_robust_word(&mut self, owner: TaskId, address: usize, word: u32) {
        // The address space belongs to the group leader, not to the thread
        // that is leaving (`space_owner`'s rule), so the root and the COW
        // break are asked of the leader's slot.
        let space_owner = self.space_owner(owner);
        let Some(task) = self.tasks[space_owner.0].as_ref() else {
            return;
        };
        let mm = task.mm.clone();
        let Some(root) = task.space.as_ref().map(|space| space.root()) else {
            return;
        };
        if let Some(space) = self.tasks[space_owner.0]
            .as_mut()
            .and_then(|t| t.space.as_mut())
        {
            split_cow(space, &mm, address);
        }
        if hal::phys_for_virt_of(root, address).is_none() && Self::page_is_anonymous(&mm, address) {
            populate_in(self, root, address, true, false);
        }
        crate::hal::write_user_u32(root, address, word);
    }

    /// Which task owns the address space a group runs on. A process owns its
    /// own; a thread does not own one at all, so the leader's is the group's.
    pub(crate) fn space_owner(&self, id: TaskId) -> TaskId {
        self.task(id).mm.leader()
    }

    pub(crate) fn reap(&mut self) {
        self.release_exited();
        // How many tasks name each slot as the owner of the address space they
        // run on. A thread has no address space of its own: every question it
        // asks about its own memory is answered by looking its group **leader**
        // up (`space_owner`, above) and using the space the leader's slot owns.
        // A leader that is *named* is therefore not freeable, however dead it
        // is - its memory is already gone, and what remains is the answer to
        // the lookups its threads are still making. Linux keeps a thread group
        // leader until the group's last thread is gone for the same reason, and
        // the count is taken before the loop because the loop holds the table
        // mutably.
        //
        // Measured on both sides with `t-leader-outlived`. Without this count:
        // a compositor's main thread ended, the shell beside it collected the
        // pid (its prompt came back), the reaper freed the slot - and with it
        // the address space the compositor's worker threads were executing on -
        // and the next worker to ask for that space was answered with a panic
        // naming a pid the shell had already buried: `there is no task 10`.
        // Its siblings took `user #PF` on the pages the freed space had owned.
        let mut named = [0u32; MAX_TASKS];
        // Which slots are still carried as a **group** by a running task - the
        // question `delay_group_leader` asks, which `named[]` cannot (it counts
        // owners of the address space, and a leader that left on the thread door
        // leaves the space named by nobody).
        let mut group_runs = [false; MAX_TASKS];
        for (_slot, task) in self
            .tasks
            .iter()
            .enumerate()
            .filter_map(|(s, t)| Some((s, t.as_ref()?)))
        {
            named[task.mm.leader().0] += 1;
            // A **thread's** slot is also its group's number: `getpid` answers
            // the leader's slot from every member, so the leader cannot be
            // freed while one is alive - Linux's `delay_group_leader`, and the
            // half of this count that `exec` needs. An `exec` from a worker
            // ends its siblings (`end_group_siblings`) but the process keeps
            // the leader's number, exactly as Linux's `de_thread` does
            // (measured: a worker's `execv` leaves `Tgid` = the leader's
            // number, not the worker's tid); freeing that slot here would leave
            // the surviving task naming a slot no lookup can open.
            //
            // A process that is its own group leader counts once, through the
            // `mm` above - counting it twice would make every exited child
            // unreapable.
            if task.tgid != task.mm.leader() {
                named[task.tgid.0] += 1;
            }
            if !task.exited {
                group_runs[task.tgid.0] = true;
            }
        }
        // A `type` alias here would hide the `Mutex<RefCell<..>>` this tree's shared
        // state is *always* spelled with (AGENTS.md §3, "Never `spin::Mutex`"), which
        // is the one thing a reader of a `static` must not have to go and look up.
        #[allow(clippy::type_complexity)]
        let mut folds: alloc::vec::Vec<(
            TaskId,
            (u64, u64, u64, u64),
            (u64, u64, u64, u64),
            u64,
            (u64, u64),
        )> = alloc::vec::Vec::new();
        let current = self.cur();
        // Which task each core is running *right now*. A task is not freeable
        // while **any** core still stands on its kernel stack: an exit path
        // marks `exited` and then switches away, and with the table lock
        // released for the switch (round 8's shape) this reaper, running on
        // another core, used to free the stack out from under the dying task
        // and hand it to the next task - measured as a user task resumed on a
        // zeroed frame, `iretq` taking a garbage `cs` (§15.52).
        let currents = self.currents;
        // And which task each core may still be writing its saved context onto
        // (`switching_from`'s note): `currents` alone is published before the
        // switch, so it stops naming the outgoing task a few instructions too
        // early.
        let abandoned = self.switching_from;
        for (slot, entry) in self.tasks.iter_mut().enumerate() {
            let Some(task) = entry else { continue };
            if !task.exited {
                continue;
            }
            assert_ne!(TaskId(slot), current, "reaping the task that is running");
            if currents.contains(&TaskId(slot)) || abandoned.contains(&TaskId(slot)) {
                continue;
            }
            if exit_code_pending(TaskId(slot)) {
                continue;
            }
            // More than its own reference: a thread of this task's group still
            // runs on the space this slot owns, so the slot stays a zombie
            // until that thread is gone and the count above falls to one.
            if named[slot] > 1 {
                continue;
            }
            // Linux's `delay_group_leader`: a **leader** whose group still has a
            // thread stays a zombie whatever the count above says - the group's
            // *identity* is that slot, and every surviving thread's `tgid` names
            // it. Freeing it hands that slot to the next `alloc_slot`, so the
            // group's own threads report a `Tgid` that belongs to a stranger and
            // the parent's `wait` asks a live task for a death that is not its
            // (`docs/notes/03-filesystem.md` §3.42).
            //
            // `named[]` cannot answer this on its own: it counts who names the
            // slot's *address space*, and a leader that left on the thread door
            // is named by nobody once its `mm` has one fewer user. The question
            // here is "does any task still carry this slot as its group", which
            // the table answers directly.
            if task.mm.leader().0 == slot && group_runs[slot] {
                continue;
            }

            // A waited child's CPU folds into its parent's child totals before
            // the slot is freed - Linux accumulates on `wait`. Captured here and
            // applied after the loop, because `self.tasks[parent]` cannot be
            // borrowed while `iter_mut` holds the table. Kernel/boot tasks have
            // no parent, so nothing is folded for them.
            //
            // A **thread** is not a waited child, and its `mm` counters are the
            // group's (`cpu_all`), so folding one would charge the whole
            // group's work to the parent once per thread that happened to be
            // collected. Only the leader's slot is a process to hand up.
            //
            // Its context switches fold the same way, for the same reason:
            // Linux accumulates `cnvcsw`/`cnivcsw` on `wait` beside `cutime`/
            // `cstime`, and `RUSAGE_CHILDREN` reports both. Read out here, while
            // the child's `mm` is still reachable, and applied below under the
            // parent's.
            if task.tgid.0 == slot
                && let Some(parent) = task.parent
            {
                // Its `ru_maxrss` folds as a MAX, beside the CPU and switch
                // pairs' sums: Linux's `RUSAGE_CHILDREN` reports the largest
                // reaped child's peak, not their total (the u.c probe). Read while the child's `mm` is still reachable.
                // Its minor faults fold beside them for the same reason:
                // Linux accumulates `cminflt` on `wait` beside `cutime`, and
                // `RUSAGE_CHILDREN`'s `ru_minflt` reports it - measured as one
                // book with `/proc`'s field 11 (the l.c probe).
                // Own-plus-children, so a grandchild reaches the grandparent
                // through the child that collected it.
                folds.push((
                    parent,
                    task.mm.cpu_all(),
                    task.mm.switches_all(),
                    task.mm.maxrss_both(),
                    task.mm.faults_both(),
                ));
            }

            let stack = task
                .stack
                .take()
                .expect("only the boot task has no stack of ours");
            let canary = unsafe { (stack.base as *const u64).read_volatile() };
            assert_eq!(
                canary,
                STACK_CANARY,
                "task {slot} ran off the bottom of its {} KiB stack",
                STACK_SIZE / 1024
            );
            mm::free_pages(stack.base, stack.order);
            // A task a fatal signal ended inside a CPU-clock sleep never
            // reached the wait's own clear, so the scan's gate has to be
            // lowered here too - otherwise one death leaves every scheduler
            // turn walking the table for a target nobody is waiting on.
            if task.cpu_sleep_target.is_some() {
                CPU_SLEEPERS.fetch_sub(1, Ordering::Relaxed);
            }
            // The same lower for a wall absolute sleep a fatal signal ended.
            if task.wall_sleep.is_some() {
                WALL_SLEEPERS.fetch_sub(1, Ordering::Relaxed);
            }
            // Its numbers are forgotten where they were handed out, at every
            // level of its namespace chain: a number that outlived its task
            // would name whatever task next took the slot.
            super::release_pid(task, slot);
            // The slot is about to go back to the allocator. The task exit
            // path takes itself out of the queues, but a task marked exited by
            // a group exit on another core can still have been requeued or
            // slept by its own next park before this pass reached it; a
            // scheduler entry naming a freed slot would make the next wake or
            // advance dereference a task nobody holds. Retire the id here, at
            // the one place a slot becomes free, so the recyclable number
            // cannot outlive its tenant in any queue.
            self.sched.retire(TaskId(slot));
            *entry = None;
            // The slot holds nobody now, and a claim's `slot_tenant` must read
            // that without the lock this loop is inside.
            note_tenant_released(slot);
        }
        // The table borrow is released, so the parent's `super::mm::Mm` is reachable now.
        // Saturating, so a child cannot wrap the parent's counter; a parent whose
        // slot is already gone has nobody left to report the child to (the
        // reparent-to-init edge, beyond what the waited case needs).
        for (parent, child, switches, maxrss, faults) in folds {
            if let Some(parent_task) = self.tasks.get(parent.0).and_then(|slot| slot.as_ref()) {
                parent_task.mm.absorb_child(child);
                parent_task.mm.absorb_child_switches(switches);
                parent_task.mm.absorb_child_maxrss(maxrss);
                parent_task.mm.absorb_child_faults(faults.0);
                parent_task.mm.absorb_child_major_faults(faults.1);
            }
        }
    }
}
/// The task this core is running - the machine's cheapest and most-asked
/// identity question, answered without the table lock.
///
/// [`set_cur`](Table::set_cur) publishes the same id to this core's
/// per-processor block as it writes the table's `currents`, so the two records
/// hold the same value at every instant and reading the block is reading the
/// table. That is not an optimisation: three of the questions a block-cache
/// claim asks about its owner are asked **inside** the cache's own lock, and
/// answering them from the table lock is the inversion [`TENANTS`] documents.
///
/// The fallback is the boot context, which runs before any task is entered on
/// this core and whose block therefore still reads [`crate::percpu::NONE`].
/// Nothing on that path is inside a claim (the kernel mounts only the ramfs
/// itself; the disk's filesystems are mounted by pid 1), so it may take the
/// lock.
pub fn current() -> TaskId {
    #[cfg(target_os = "none")]
    {
        let id = crate::percpu::here().task();
        if id != crate::percpu::NONE {
            return TaskId(id as usize);
        }
    }
    with_table(|t| t.cur())
}

/// The running task's slot generation - the second half of "which task is
/// this?", for anything that has to outlive the moment it was asked.
///
/// A slot is recycled the moment a task is collected, so a bare `TaskId` kept
/// past a death names whoever took the slot next; `Task::cpu_user`'s own
/// consumer is the case (`TimerClock::Thread`, `§6.168`), and the pair is the
/// same one `pidfd_open` keeps (`docs/notes/` §6.8) and `AGENTS.md` §5 records
/// for `setpriority`/`prlimit64`.
pub fn current_generation() -> Option<u64> {
    let slot = current().0;
    let word = TENANTS.get(slot)?.load(Ordering::Acquire);
    // A running task's slot always holds a tenant, so this is the same answer
    // the table gives; `None` is kept for the one shape that can ask about an
    // empty slot without being a bug (a caller that already reaped itself).
    (word != 0).then_some(word >> 1)
}

/// Whether the task has already run its exit path - a task this kernel will
/// never schedule again ("a task with `exited` set is never scheduled again").
///
/// A device-job requester in that state cannot wait for its answer: parking
/// would park a task the scheduler has stopped running, and the job's
/// completion wake would land on a slot that has stopped being this task. The
/// exit path's device teardown (the cursor hide, the buffer unrefs) posts its
/// commands fire-and-forget for exactly this reason - the commands none of
/// them read their results back.
/// Whether `id` still names a live task: non-panicking, unlike [`is_exited`].
pub fn task_alive(id: TaskId) -> bool {
    slot_tenant(id).is_some_and(|(_, alive)| alive)
}

/// What the slot `id` names **now**: the generation of its tenant and whether
/// that tenant is still running - `None` when the slot holds nobody.
///
/// This is the pair a claim's give-back has to ask, and [`task_alive`] answers
/// only the second half. A slot is a *number* the table reuses the moment its
/// tenant is reaped, so a task that died holding a claim leaves an id the next
/// tenant adopts: "the slot holds a live task" then says nothing at all about
/// the claim's owner, and the two failures it produces are opposite and both
/// permanent - a dead owner read as alive never gives its claim back, and a
/// stranger's liveness gives a live claim away. `TimerClock`'s `Thread` arm and
/// `pidfd`'s generation answer the same question the same way, and `AGENTS.md`
/// §5 records the class (`docs/notes/` §6.90).
pub fn slot_tenant(id: TaskId) -> Option<(u64, bool)> {
    let word = TENANTS.get(id.0)?.load(Ordering::Acquire);
    if word == 0 {
        return None;
    }
    Some((word >> 1, word & TENANT_DEAD == 0))
}

/// [`is_exited`] that answers `false` for a slot with no task instead of
/// panicking - the same safe shape as [`task_alive`], for the diagnostic that
/// prints both.
fn is_exited_safe(id: TaskId) -> bool {
    with_table(|t| {
        t.tasks
            .get(id.0)
            .and_then(|task| task.as_ref())
            .map(|task| task.exited)
            .unwrap_or(false)
    })
}

pub fn is_exited(id: TaskId) -> bool {
    with_table(|t| t.task(id).exited)
}

/// Whether the scheduler has taken the machine over.
///
/// The boot code is not a task yet, and there is no queue to put it back on:
/// a caller that would sleep has to spin instead, which is what the console's
/// output path asks before it parks on the transmit ring.
pub fn started() -> bool {
    STARTED.load(Ordering::Relaxed)
}

/// Whether a *task* is running: not the boot code before [`init`], and not the
/// scheduler's own loop between two tasks.
///
/// These are two different absences and a caller cannot tell them apart by
/// asking the table. Before `init` there is no tenant anywhere; between two
/// tasks the table is full but `current` is [`SCHED_ID`], a reserved slot with
/// no task in it. Either way "the running task" has no answer, and a caller on a
/// trap path has to ask *here* rather than assume, because the boot takes traps
/// of its own: its EL0 check runs a program with no task behind it, so a
/// delivery that read the current context there asked the table about slot 255
/// and took the machine down with `there is no task 255` - measured 2026-11-12,
/// on every lane of the aarch64 sweep, which is what this guard is for.
pub fn in_task() -> bool {
    STARTED.load(Ordering::Relaxed) && !is_scheduler(current())
}

/// The kernel stack the running task is on, as `(base, top)` - the low and
/// high addresses of the block the frame allocator handed out for it.
///
/// The panic handler asks for this and nothing else does. A stack that ran
/// into its own bottom is the one failure whose damage lands on whatever the
/// frame allocator put in the next block over, which reads as corruption
/// anywhere but the stack; knowing how much of it was in use at the moment of
/// the fault is what tells that apart from a wild write. `None` for the boot
/// task, whose stack the bootloader owns and the kernel never measured.
pub fn current_stack_range() -> Option<(usize, usize)> {
    with_table(|t| {
        let task = t.tasks.get(t.cur().0)?.as_ref()?;
        let stack = task.stack.as_ref()?;
        Some((stack.base, stack.top()))
    })
}

/// The kernel-stack frames of `id` that look like return addresses, one
/// `[<0>] 0x...` line each - the body of `/proc/<pid>/stack`.
///
/// There is no frame-pointer chain to walk on both machines (only the x86_64
/// half is built with frame pointers), so this uses the same reading the
/// aarch64 fault report does: every word in the task's own kernel-stack range
/// that falls inside the kernel's text range can only be a return address (a
/// data word that happens to point into code prints as one frame, which is the
/// fault report's accepted trade). The table lock is held for the scan so a
/// concurrent reap cannot return the range to the allocator under the reader;
/// up to `max` addresses are collected under the lock and formatted after it.
///
/// `None` when the task is gone, has no stack of ours (the boot task), or has
/// exited - the same absence Linux's `try_get_task_stack` has.
pub fn stack_trace_text(id: TaskId, max: usize) -> Option<alloc::string::String> {
    let mut words = [0usize; 64];
    let want = max.min(words.len());
    let count = with_table(|t| {
        let task = t.tasks.get(id.0)?.as_ref()?;
        if task.exited {
            return None;
        }
        let stack = task.stack.as_ref()?;
        let text = crate::hal::kernel_text_range();
        let mut found = 0usize;
        let mut at = stack.top();
        while at > stack.base && found < want {
            at -= core::mem::size_of::<usize>();
            // SAFETY: the task is live, so its own stack range is mapped; the
            // word may change under a running task, which is a torn reading and
            // not a memory-safety question.
            let word = unsafe { core::ptr::read_volatile(at as *const usize) };
            if text.contains(&word) {
                words[found] = word;
                found += 1;
            }
        }
        Some(found)
    })?;
    let mut out = alloc::string::String::new();
    for word in &words[..count] {
        out.push_str(&alloc::format!("[<0>] {word:#x}\n"));
    }
    Some(out)
}

/// The descriptor table of the running task: what its fd numbers index.
///
/// Before [`init`] there is no running task to ask - the boot code is not one
/// yet - so the kernel's shared table answers, the same way [`spawn`] refuses
/// to guess before it could know.
pub fn current_fds() -> Arc<FdTable> {
    if !STARTED.load(Ordering::Relaxed) {
        return crate::vfs::file::kernel_fds();
    }
    let id = current();
    with_table(|t| t.task(id).fds.clone())
}

/// The running task's descriptor `fd`, or `None` when there is no running task
/// to ask or that number names nothing.
///
/// The **fallible** sibling of [`current_fds`], for a caller that has to ask a
/// question about a descriptor on a path that also runs during the boot, where
/// `current` can name a slot the table has momentarily emptied - `current_fds`
/// panics there, which is right for a door that is already committed to having a
/// task and wrong for a guard whose answer is "not this one, carry on".
///
/// `ioctl`'s `O_PATH` refusal is the caller (`docs/notes/` §6.179): judging it
/// before the request is dispatched is the honest placement, and doing so with
/// the panicking lookup ended the machine's init with a `#GP` in `sh` before one
/// program ran - a refusal that can kill the machine being worse than the
/// leniency it replaces.
pub fn running_fd(fd: i32) -> Option<Arc<crate::vfs::file::File>> {
    let table = with_table(|t| {
        t.tasks
            .get(t.cur().0)
            .and_then(|s| s.as_ref())
            .map(|task| task.fds.clone())
    })?;
    table.clone_at(fd).ok()
}

/// The path the running process was started from - what a `readlink` of
/// `/proc/self/exe` hands back. Empty when the process has no named image.
pub fn current_exe() -> alloc::string::String {
    let id = current();
    with_table(|t| t.task(id).exe.clone())
}

/// Which of a task's children a wait is about.
///
/// Linux's two wait doors name their subject in three ways - `wait4`'s pid
/// argument and `waitid`'s `idtype` are two spellings of the same three
/// selectors - and this is the one vocabulary both are translated into, so the
/// two doors cannot disagree about *which* child an answer describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitFor {
    /// Every child: `wait4`'s `-1` and `waitid`'s `P_ALL`.
    Any,
    /// One child by id: `wait4`'s positive pid and `waitid`'s `P_PID`.
    Pid(TaskId),
    /// Every child in one process group: `waitid`'s `P_PGID`, whose `id` is a
    /// group rather than a task. `wait4`'s `0` and negative pids name the same
    /// selector - the caller's own group - which that door does not ask yet.
    Pgid(TaskId),
}

impl WaitFor {
    /// Whether the task in slot `id` is one this selector names.
    pub(crate) fn names_task(self, id: TaskId, task: &Task) -> bool {
        match self {
            WaitFor::Any => true,
            WaitFor::Pid(want) => id == want,
            WaitFor::Pgid(group) => task.pgid == group,
        }
    }

    /// The same question about a *record*: its own task is gone (the slot was
    /// freed, or handed to a new tenant), so a group answer is read out of the
    /// record itself - which is why [`Retired`] carries a `pgid` and the
    /// signal the task was born to report.
    ///
    /// The kind is asked here rather than at the callers because it is the same
    /// question: Linux's `wait_consider_task` narrows by `exit_signal` in the
    /// one place that decides whether a child counts at all, so a selector and a
    /// kind that could disagree would be two spellings of one filter.
    pub(crate) fn names_retired(self, retired: &Retired, kind: ChildKind) -> bool {
        kind.sees(retired.exit_signal)
            && match self {
                WaitFor::Any => true,
                WaitFor::Pid(want) => retired.id == want,
                WaitFor::Pgid(group) => retired.pgid == group,
            }
    }
}

/// Which of a task's children a wait is allowed to be *answered* about, which is
/// a second question from which one it names.
///
/// `clone`'s low byte is not a flag but a signal - what the child's death should
/// send its parent - and Linux reads that byte back at the other end: a child
/// born to report `SIGCHLD` is a "non-clone" child, one born to report nothing
/// or something else is a "clone" child, and `wait`'s option word picks which of
/// the two it can hear (`wait(2)`: `__WCLONE` is clone children only, `__WALL`
/// is both, neither is non-clone children only). Measured on a current host
/// (`docs/notes/probes/probe_wclone.c`, Linux 7.2.9) - and the byte is what decides,
/// not the flag word alone: `clone(SIGTERM)` is a clone child too
/// (`docs/notes/probes/probe_wclone.c` C1).
///
/// The narrowing is not a hint. A wait that cannot see a child is answered
/// `ECHILD` — the same word as having no child at all, blocking or not
/// (measured: B1/B2/B3/G1/G2) — so a kernel that stores the byte and never asks
/// it hands a caller a child Linux would say it does not have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildKind {
    /// No `__WCLONE`, no `__WALL`: only the children born to report `SIGCHLD`.
    NonClone,
    /// `__WCLONE` alone: only the children born to report nothing or something
    /// other than `SIGCHLD`.
    Clone,
    /// `__WALL`: both kinds. `__WALL` wins when both bits are set, measured.
    Either,
}

impl ChildKind {
    /// Whether a child born to report `exit_signal` is one a wait with these
    /// options can be answered about.
    pub(crate) fn sees(self, exit_signal: u8) -> bool {
        match self {
            ChildKind::NonClone => exit_signal == signal::SIGCHLD,
            ChildKind::Clone => exit_signal != signal::SIGCHLD,
            ChildKind::Either => true,
        }
    }
}

/// What happened to one child, as `wait(2)` reports it.
///
/// Every variant carries the child's reported CPU as `utime`/`stime` in internal
/// clock ticks (own plus its own reaped children - `Retired::utime`'s pair),
/// because `wait4` and `waitid` both fill their `struct rusage` argument on
/// *every* event they report and not only on a death: Linux copies it from the
/// same `getrusage(p, RUSAGE_BOTH, ...)` call on the stop and the resume paths
/// (measured, `docs/notes/probes/probe_wait4_rusage.c` scenarios C, H and I, Linux
/// 7.2.9 - a stop, a `waitid(WSTOPPED)` and a resume each fill it). A death
/// carries it off the record, where the group is gone; a stop or a resume reads
/// the still-live group.
#[derive(Clone)]
pub enum WaitEvent {
    /// A death to collect.
    ///
    /// The uid rides the event because the record does not reach the caller: a
    /// collection takes the record out of the table, and `waitid` owes the
    /// child's real uid beside the code it writes.
    ///
    /// `dumped` is the same carry for the same reason: the core-dump
    /// classification (`CLD_DUMPED`/`WCOREDUMP`) is a fact about the *dead*
    /// child's `dumpable` flag, which is gone once the task is, so the record
    /// holds it and this hands it on.
    Exited {
        id: TaskId,
        code: isize,
        /// The dead process's numbers per namespace level, off the record -
        /// see [`Retired::numbers`]. The slot is gone by the time a caller
        /// reads this event, so the record is the only carrier.
        numbers: alloc::vec::Vec<(u64, u32)>,
        uid: u32,
        dumped: bool,
        /// The death's CPU, off the record - see the enum's own note.
        utime: u64,
        stime: u64,
        /// The death's context switches, own-plus-children, off the record for
        /// the CPU pair's reason: `ru_nvcsw`/`ru_nivcsw` are written on the
        /// same door that writes `ru_utime`/`ru_stime`, and the group's
        /// counters go with the slot.
        nvcsw: u64,
        nivcsw: u64,
        /// The death's `ru_maxrss` in KB, own-plus-children, off the record -
        /// see the enum's own note and [`Retired::maxrss`]. A stop or a resume
        /// names a live task and asks it through `maxrss_of`.
        maxrss: u64,
        /// The death's `ru_minflt`, own-plus-children, off the record for the
        /// same reason - see [`Retired::minflt`]. A stop or a resume asks the
        /// live task through `minflt_of`.
        minflt: u64,
    },
    /// A stop to report: the signal `WSTOPSIG` names, and the `PTRACE_EVENT_*`
    /// the status word's high byte carries.
    ///
    /// `traced` says whether a *tracer* took this stop rather than the parent's
    /// `WUNTRACED`. The `wait4` status word does not need it - a traced stop is
    /// already a `SIGTRAP` there - but `waitid` reports the two as different
    /// `CLD_*` codes (`CLD_TRAPPED` and `CLD_STOPPED`), and the event word
    /// cannot tell them apart: a ptrace signal-delivery stop carries
    /// `PTRACE_EVENT_NONE`, exactly as a group stop does.
    Stopped {
        id: TaskId,
        signal: u8,
        event: u32,
        traced: bool,
        /// The stopped child's CPU so far - see the enum's own note.
        utime: u64,
        stime: u64,
    },
    /// A `SIGCONT` ended a stop. Only ever reported to a caller that asked
    /// with `WCONTINUED`.
    Continued {
        id: TaskId,
        /// The resumed child's CPU so far - see the enum's own note.
        utime: u64,
        stime: u64,
    },
}

pub fn yield_now() {
    schedule(Table::requeue_current);
}

/// Whether any of `ids` is still on a core.
///
/// The question an `exec`'s `de_thread` wait asks before it frees the old
/// address space: a task that has been marked `exited` and retired is not
/// necessarily *stopped* - a sibling running on another core keeps executing
/// until its next tick - so the page tables it is running on must wait for it
/// (`docs/notes/` §8.0.59).
pub fn any_running(ids: &[TaskId]) -> bool {
    with_table(|t| {
        ids.iter()
            .any(|id| t.currents.contains(id) || t.switching_from.contains(id))
    })
}

/// Sleep for at least `ticks` clock ticks, or until a fatal signal ends the
/// task.
///
/// The signal check is the whole of why this is not simply "park until the
/// deadline". Linux ends a sleeping task when a fatal signal arrives, and a
/// sleep that ignores them is a `sleep 100` that survives `SIGTERM` - which
/// is what `timeout` reports as a kill that never happened, with the sleeper
/// still on the machine afterwards.
pub fn sleep_ticks(ticks: u64) {
    // A tick-denominated wait is still a wait to an *instant*, so the unit is
    // converted here - at the one boundary that knows what a tick is - rather
    // than rounding every deadline below up to the next tick.
    let nanos = ticks.saturating_mul(hal::ns_per_tick());
    sleep_until(hal::since_boot_nanos().saturating_add(nanos));
}

/// Sleep for at least `nanos` nanoseconds, or until a fatal signal ends the
/// task.
///
/// The finer sibling of [`sleep_ticks`], and what `nanosleep(2)` asks: Linux's
/// sleep does not round a duration up to a timer period, and a 1 ms sleep on a
/// 250 Hz clock that rounded would take four. On a machine with a sub-tick
/// wake-up (`hal::SUB_TICK_WAKE`) the scheduler arms a one-shot at the deadline;
/// on one without, the same call still ends on the next tick - honestly late,
/// rather than silently redefined.
pub fn sleep_ns(nanos: u64) {
    sleep_until(hal::since_boot_nanos().saturating_add(nanos));
}

/// The sleep both entry points share: wait until the absolute deadline,
/// re-reading the clock on every pass so a wake that was not the deadline does
/// not restart the wait.
fn sleep_until(deadline: u64) {
    let clock = || hal::since_boot_nanos();
    loop {
        if let Some(sig) = take_fatal_signal() {
            die_of_fatal_signal(sig);
        }
        if clock() >= deadline {
            return;
        }
        schedule(|t| {
            // Read the clock here rather than trusting the scheduler's last
            // turn. This task may have been running for a while since then,
            // and a deadline computed from a stale clock wakes early.
            t.sched.advance(clock());
            if clock() >= deadline {
                t.requeue_current();
                return;
            }
            let id = t.cur();
            let priority = t.task(id).priority;
            // What is *left* of the wait, so a wake that was not the deadline
            // does not start the whole sleep over.
            let remaining = deadline.saturating_sub(clock()).max(1);
            t.sched.sleep(id, priority, remaining);
        });
    }
}

/// Block the running task until `cond` returns true.
///
/// The last check of `cond` and the sleep that follows it happen in one
/// critical section, so a waker - which makes its side of the condition true
/// and calls [`wake`] from its own critical section - can never slip between
/// the two. That is what closes the lost-wakeup window: either the waker sees
/// the condition already true and does nothing, or it finds this task in the
/// sleep queue and wakes it. There is no third state to fall into.
///
/// Block until `id` has an exit code to collect.
///
/// A named wait rather than a `block_until` closure because the condition is
/// the retired-code list, and the second look below happens while `schedule`
/// holds the task table: a closure calling `exit_code` would take its own
/// critical section inside that one, and releasing the inner one would turn
/// interrupts back on before the outer section is done.
pub fn block_until_code(id: TaskId) {
    note_park_current(5);
    loop {
        if let Some(sig) = take_fatal_signal() {
            die_of_fatal_signal(sig);
        }
        if exit_code(id).is_some() {
            return;
        }
        schedule(|t| {
            if exit_code(id).is_some() {
                t.requeue_current();
            } else {
                let me = t.cur();
                let priority = t.task(me).priority;
                t.sched.sleep(me, priority, u64::MAX);
            }
        });
    }
}

/// The condition runs with interrupts off and must be short. It reads shared
/// state through its own borrow, which is the ordinary case.
pub fn block_until(cond: impl Fn() -> bool) {
    block_until_on(|_| cond())
}

/// [`block_until`] for a condition that reads the task table.
///
/// The condition is handed the table instead of reaching for it, because the
/// second look below happens while `schedule` already holds it: a condition
/// that took its own critical section there would nest one inside another, and
/// the inner release would hand interrupts back before the outer section is
/// done. Taking the borrow as a parameter makes the shared case the easy one.
fn block_until_on(cond: impl Fn(&Table) -> bool) {
    note_park_current(1);
    loop {
        // Signals are checked before the condition on every pass, so a fatal
        // signal kills a blocked task even if what it waited for also arrived.
        if let Some(sig) = take_fatal_signal() {
            die_of_fatal_signal(sig);
        }
        if with_table(|t| cond(t)) {
            return;
        }
        schedule(|t| {
            if cond(t) {
                t.requeue_current();
            } else {
                // u64::MAX means "until someone wakes me": the deadline
                // saturates, and only an explicit wake can end the sleep.
                let id = t.cur();
                let priority = t.task(id).priority;
                t.sched.sleep(id, priority, u64::MAX);
            }
        });
    }
}

/// [`block_until_on`] for a condition a *catchable* signal may end. On the same
/// table borrow it also checks `table_has_deliverable`, so a trapped signal
/// wakes the caller with [`WaitEnd::Interrupted`] instead of being swallowed and
/// re-slept - which is exactly what makes `wait4`/`waitid` interruptible the way
/// the pipe/futex/nanosleep waits already are (`NOTES.md` §2.5; measured on a real
/// Linux: `wait4` interrupted by a caught non-`SA_RESTART` signal returns `EINTR`,
/// and `SA_RESTART` restarts it). The deliverable signal is left pending, not
/// consumed, so the syscall gate can build the handler's frame on the way out.
pub(crate) fn block_until_on_interruptible(cond: impl Fn(&Table) -> bool) -> WaitEnd {
    loop {
        // As in `block_until_on`: a fatal signal is taken before the condition,
        // so a task that is killing itself does not first collect a child event.
        if let Some(sig) = take_fatal_signal() {
            die_of_fatal_signal(sig);
        }
        if with_table(|t| cond(t)) {
            return WaitEnd::Condition;
        }
        if with_table(|t| table_has_deliverable(t)) {
            return WaitEnd::Interrupted;
        }
        schedule(|t| {
            if cond(t) || table_has_deliverable(t) {
                t.requeue_current();
            } else {
                let id = t.cur();
                let priority = t.task(id).priority;
                t.sched.sleep(id, priority, u64::MAX);
            }
        });
    }
}

/// How a blocking wait's park ended. A child event was collected (`Event`),
/// there is no child to wait for (`NoChild`, which the caller turns into
/// `ECHILD`), or a catchable signal ended the wait (`Interrupted`, which the
/// caller turns into `EINTR` and the syscall gate restarts under `SA_RESTART`).
/// Keeping `Interrupted` distinct from `NoChild` is the whole reason this is not
/// an `Option`.
pub enum WaitPark<T> {
    Event(T),
    NoChild,
    Interrupted,
}

/// [`block_until`] with a clock on the wait: block until `cond` is true, the
/// `deadline` - a tick deadline, as the sleep queue keeps them - passes, or a
/// catchable signal demands the wait's attention. A wake still ends the sleep
/// early, exactly as it does for [`block_until`]; the clock and the signal
/// only add ways out. `u64::MAX` is the [`block_until`] spelling of "never",
/// which is how a caller with no timeout spells this call.
///
/// The three answers are the caller's to interpret: the condition holding
/// means woken, the clock means timed out, and a pending signal means the
/// wait has to go answer EINTR - the syscall gate delivers the signal on the
/// way out, and a libc's own handler is often the thing meant to end the
/// wait, which is why sleeping through it would hang the caller. The signal
/// is left pending, not consumed: taking it here would strand it where no
/// register file exists to build the handler's frame on.
pub enum WaitEnd {
    /// The condition held.
    Condition,
    /// The clock ran out with the condition still false.
    Deadline,
    /// A catchable, unblocked, non-ignored signal is pending.
    Interrupted,
}

/// Block until `cond` is true, the `deadline` passes, or a signal arrives.
///
/// The deadline is **nanoseconds since boot** — the clock `clock_gettime`
/// answers and the only one a wait can share with its own expiry check. There
/// used to be a tick-denominated spelling of this door whose input was
/// multiplied into nanoseconds on the way in, and that multiply is the bug this
/// shape exists to keep out: the tick *counter* and the nanosecond clock are two
/// clocks that any masked window longer than the wait can put a tick apart, and
/// a park that answers "deadline" against one while the caller checks expiry
/// against the other spins forever with interrupts masked — which is exactly
/// the aarch64 sweep freeze, measured 2026-10-24 (`docs/notes/` §6.23). One
/// door, one unit, and a caller cannot mix them.
///
/// `u64::MAX` stays "no clock at all" through every conversion.
pub fn block_until_nanos(cond: impl Fn() -> bool, deadline: u64) -> WaitEnd {
    note_park_current(2);
    loop {
        if let Some(sig) = take_fatal_signal() {
            die_of_fatal_signal(sig);
        }
        if cond() {
            return WaitEnd::Condition;
        }
        if with_table(|t| table_has_deliverable(t)) {
            return WaitEnd::Interrupted;
        }
        if hal::since_boot_nanos() >= deadline {
            return WaitEnd::Deadline;
        }
        schedule(|t| {
            let done = cond() || table_has_deliverable(t) || hal::since_boot_nanos() >= deadline;
            if done {
                t.requeue_current();
            } else {
                let id = t.cur();
                let priority = t.task(id).priority;
                // The deadline is absolute, the sleep's is relative: what is
                // left of the wait is what the clock should run down, and a
                // wake may still end it before that.
                t.sched.advance(hal::since_boot_nanos());
                let remaining = deadline.saturating_sub(hal::since_boot_nanos()).max(1);
                t.sched.sleep(id, priority, remaining);
            }
        });
    }
}

/// [`block_until_nanos`] with no clock: the wait a syscall can be ended by
/// a signal, which is Linux's `ERESTARTSYS` shape.
///
/// The named spelling exists because that is what a syscall means by "block
/// until this is ready": the condition, or a catchable signal - and never a
/// clock. Writing it as `block_until_nanos(cond, u64::MAX)` at every one of
/// those call sites says the same thing in more words and hides which waits
/// are interruptible from the reader looking for them. The signal is *not*
/// consumed here: the syscall gate delivers it on the way out, which is the
/// only place a handler's frame can be built.
pub fn block_until_interruptible(cond: impl Fn() -> bool) -> WaitEnd {
    block_until_nanos(cond, u64::MAX)
}

/// Park until the running task's **process** CPU time reaches `target` ticks.
///
/// The clock is `CLOCK_PROCESS_CPUTIME_ID`: the group's own `utime + stime`,
/// the pair `clock_gettime` answers from and any thread of the group may
/// spend. There is no wall deadline to keep - the group could go quiet for as
/// long as it likes - so the task is queued with no clock, and
/// [`Table::check_cpu_sleeps`] wakes it once a tick charged to the group
/// crosses the target. A catchable signal ends the wait as
/// [`WaitEnd::Interrupted`], exactly as it does on the wall clocks; a fatal
/// one ends the task inside the park (the ordinary contract of the
/// interruption-aware waits), and `Table::reap` lowers [`CPU_SLEEPERS`] for
/// the slot it frees.
///
/// The condition is handed the table ([`block_until_on_interruptible`])
/// because the re-check inside `schedule` runs while that borrow is held; a
/// `with_table` of its own there would nest two critical sections.
pub fn sleep_until_process_cpu(target: u64) -> WaitEnd {
    with_table(|t| {
        t.task_mut(t.cur()).cpu_sleep_target = Some(target);
    });
    CPU_SLEEPERS.fetch_add(1, Ordering::Relaxed);
    let end = block_until_on_interruptible(|t| {
        let (utime, stime, _, _) = t.task(t.cur()).mm.cpu_all();
        utime.saturating_add(stime) >= target
    });
    let cleared = with_table(|t| t.task_mut(t.cur()).cpu_sleep_target.take().is_some());
    if cleared {
        CPU_SLEEPERS.fetch_sub(1, Ordering::Relaxed);
    }
    end
}

/// The monotonic nanosecond a **wall instant** names under the current boot
/// anchor: the one conversion the wall-clock waits share, so an absolute
/// sleep and an absolute timer cannot come to different deadlines for the
/// same instant (`§6.97`).
fn wall_instant_mono(instant: u64) -> u64 {
    instant.saturating_sub(hal::boot_epoch_nanos())
}

/// Wake every task parked on a **wall-clock absolute** instant, after the
/// boot epoch moved (`settimeofday`/`clock_settime`, Linux's
/// `clock_was_set`).
///
/// The sleeper's deadline is a reading of the anchor, so the wake only makes
/// it recompute: [`sleep_until_wall`]'s loop re-reads `hal::boot_epoch` and
/// parks again with what is left under the new clock. A missed wake is safe
/// for the same reason a missed scheduler wake is: the park's own closure
/// re-checks the recomputed deadline under the table lock, and the anchor was
/// written before this walk ran.
pub fn wake_wall_sleepers() {
    if WALL_SLEEPERS.load(Ordering::Relaxed) == 0 {
        return;
    }
    with_table(|t| {
        for (slot, entry) in t.tasks.iter().enumerate() {
            if entry.as_ref().is_some_and(|task| task.wall_sleep.is_some()) {
                t.sched.wake(TaskId(slot));
            }
        }
    });
}

/// Park until the **wall-clock instant** `instant` (nanoseconds since the
/// epoch), recomputing the deadline whenever a clock set wakes the task.
///
/// This is `clock_nanosleep(CLOCK_REALTIME/TAI, TIMER_ABSTIME)`, so the wait
/// names a point on the wall clock rather than a span: a forward set past
/// the instant ends it at once (Linux returns 0), and a backward one pushes
/// it out by the span the clock took away. The deadline cannot be handed to
/// [`block_until_nanos`] because that door keeps one fixed number; the loop
/// here is its shape with the conversion redone each pass, and
/// [`wake_wall_sleepers`] is the door that makes a pass happen after a set.
/// A catchable signal ends the wait as [`WaitEnd::Interrupted`] (Linux's
/// `EINTR`); a fatal one ends the task inside the park, and `Table::reap`
/// lowers [`WALL_SLEEPERS`] for the slot it frees.
pub fn sleep_until_wall(instant: u64) -> WaitEnd {
    with_table(|t| {
        t.task_mut(t.cur()).wall_sleep = Some(instant);
    });
    WALL_SLEEPERS.fetch_add(1, Ordering::Relaxed);
    let end = loop {
        if let Some(sig) = take_fatal_signal() {
            die_of_fatal_signal(sig);
        }
        if with_table(|t| table_has_deliverable(t)) {
            break WaitEnd::Interrupted;
        }
        if hal::since_boot_nanos() >= wall_instant_mono(instant) {
            break WaitEnd::Condition;
        }
        schedule(|t| {
            let now = hal::since_boot_nanos();
            let deadline = wall_instant_mono(instant);
            if table_has_deliverable(t) || now >= deadline {
                t.requeue_current();
            } else {
                let id = t.cur();
                let priority = t.task(id).priority;
                t.sched.advance(now);
                t.sched
                    .sleep(id, priority, deadline.saturating_sub(now).max(1));
            }
        });
    };
    let cleared = with_table(|t| t.task_mut(t.cur()).wall_sleep.take().is_some());
    if cleared {
        WALL_SLEEPERS.fetch_sub(1, Ordering::Relaxed);
    }
    end
}

/// [`block_until_interruptible`] for a caller that has something to give back
/// before the task dies.
///
/// The one difference between the two is what a **fatal** signal does. Every
/// wait above takes a fatal signal as `exit`, in its loop's first line, so a
/// blocked task dies *inside* its own park - which is right for a park that took
/// nothing, because a woken task with nothing to undo has no use for the frame
/// it would have woken into. A park that *took* something cannot die there: the
/// give-back is the code after the park, and a death inside the park skips it.
/// The FIFO's open-time rendezvous is that caller - it takes a read or write
/// count so the peer it is waiting for can see it, and gives the count back on
/// every way out except the one where the task is ended mid-wait — the shape
/// that was named in `docs/uapi/` §5.2 and is served now (`docs/uapi/` §5.1 item
/// 28; `docs/notes/probes/probe_fifo_park.c` is the measurement).
///
/// So a fatal signal **ends this wait** and is left pending, exactly as a
/// catchable one is, and the death happens where Linux's does: the syscall gate
/// finds the signal still pending on its way out and takes its default action
/// (`syscall::linux::proc::deliver_signal`), which for every fatal signal is
/// `exit(-sig)` - the same death, of the same number, one syscall frame later
/// than before. Linux's own order, one `goto` away: `fifo_open`'s
/// `wait_event_interruptible` returns `-ERESTARTSYS` for `SIGKILL` too, the
/// `err_rd:` label gives the count back, and the task dies after the syscall has
/// unwound rather than in the middle of it.
///
/// Nothing about the call being interrupted changes for the caller: it still
/// reads [`WaitEnd::Interrupted`], and it is still the gate that acts on the
/// signal - including for a *traced* task, which now gets the signal-delivery
/// stop Linux gives it rather than dying without one.
pub fn block_until_interruptible_rolling_back(cond: impl Fn() -> bool) -> WaitEnd {
    note_park_current(3);
    loop {
        // The condition first, and not the fatal check: Linux's own precedence.
        // `wait_for_partner` leaves its loop when the count it watches changed
        // even with a fatal signal pending, so the open *succeeds* and the task
        // dies afterwards with its descriptor installed - and that path needs no
        // rollback at all, because the last close gives the count back.
        if cond() {
            return WaitEnd::Condition;
        }
        if with_table(|t| table_has_deliverable(t)) {
            return WaitEnd::Interrupted;
        }
        schedule(|t| {
            let done = cond() || table_has_deliverable(t);
            if done {
                t.requeue_current();
            } else {
                let id = t.cur();
                let priority = t.task(id).priority;
                t.sched.sleep(id, priority, u64::MAX);
            }
        });
    }
}

/// Block until `cond` is true — with **no way out but the condition**.
///
/// This is Linux's `TASK_UNINTERRUPTIBLE`, the state `ps` prints as `D`, and
/// it exists here for the same callers Linux gives it to: a task with an
/// operation **in flight on a device**. Every other wait in this file answers
/// a signal somehow — a fatal one by dying inside the park — and for a caller
/// that took nothing that is right. A transfer is not that caller: its request
/// and response records live on its own stack, and the device is reading or
/// writing through descriptors that name that stack. A fatal exit mid-wait
/// would free the frame under the DMA, leave the mailbox's waiter id naming a
/// corpse, and strand the in-flight request where no one will ever retire it —
/// so the wait ignores signals entirely and they stay pending until the
/// transfer is done, at which point the syscall gate finds them and acts, the
/// same one-frame-later death every other wait takes. Linux's own order:
/// `wait_on_buffer` sleeps uninterruptibly, and `SIGKILL` waits for the I/O.
///
/// The condition is re-checked inside `schedule`'s closure — the second look
/// every wait here takes — so a waker that runs between the first check and
/// the sleep cannot lose its wake: the waker's `wake` needs the task table the
/// sleeper holds for that second look, so it finds the task either already
/// asleep or already requeued on a true condition.
pub fn block_until_uninterruptible(cond: impl Fn() -> bool) {
    block_until_uninterruptible_at(4, cond)
}

/// [`block_until_uninterruptible`] with its [`PARK_SITE`] id named by the
/// caller.
///
/// Two waits of this shape that belong to different subsystems answer one
/// question differently - *which* hand-off is the stuck task in - and
/// `/proc/<pid>/wchan` is only as useful as the vocabulary it prints. The
/// block mailbox and the ext4 cache claims are exactly that pair: both park
/// here, and only the caller knows which (`docs/notes/` §7 R.9).
/// [`block_until_uninterruptible_armed`] whose wait also ends at `deadline`:
/// the condition, or the clock, and never a signal.
///
/// The block layer's transfer needs this and nothing else: its buffers are lent
/// to the device for the duration, so a signal must not unwind the wait - but a
/// completion interrupt that never came must not park the task for ever either.
/// Its own comment already promises "one poll per period for a wire that lost the
/// wake"; a park with `u64::MAX` as its deadline cannot deliver that, because
/// nothing wakes the task to look at the clock (`docs/notes/` §7 R.9's second
/// stall: a fill held by a task asleep on a transfer that never retires).
pub fn block_until_uninterruptible_until(site: u8, cond: impl Fn() -> bool, deadline: u64) {
    note_park_current(site);
    loop {
        if cond() || hal::since_boot_nanos() >= deadline {
            return;
        }
        schedule(|t| {
            if cond() || hal::since_boot_nanos() >= deadline {
                t.requeue_current();
            } else {
                let id = t.cur();
                let priority = t.task(id).priority;
                let now = hal::since_boot_nanos();
                t.sched.advance(now);
                let remaining = deadline.saturating_sub(now).max(1);
                // Uninterruptible, and the load average asks the queue which
                // sleepers are: Linux counts a task in `D` as load
                // (`docs/notes/` §6.98).
                t.sched.sleep_uninterruptible(id, priority, remaining);
            }
        });
    }
}

pub fn block_until_uninterruptible_at(site: u8, cond: impl Fn() -> bool) {
    block_until_uninterruptible_armed(site, cond, || {})
}

/// [`block_until_uninterruptible_at`] whose wake-up registration is **per
/// sleep**: `arm` runs before every park, so a waiter that is woken and sent back
/// to sleep (its condition false again - a new claim took what it waited for) is
/// registered for the next wake as well.
///
/// The one-shot shape is right for a caller that does its own arming around each
/// park; it is wrong inside a loop like this one, and the desktop boot is the
/// measurement: a waiter on the ext4 cache's scratch was woken by every claim that
/// ended - `claim-hits` in the heartbeat counted each one - and slept again after
/// each, registered only for the first. When the next claim ended there was
/// nobody on the list, and the boot stopped at `Starting udev ...` with the
/// waiter parked and both scratch flags false (`docs/notes/` §7 R.9).
pub fn block_until_uninterruptible_armed(site: u8, cond: impl Fn() -> bool, arm: impl Fn()) {
    note_park_current(site);
    loop {
        if cond() {
            return;
        }
        // The registration and the check after it: a wake that lands between them
        // finds a running task (a no-op) and the second look finds the condition
        // true, so the pair cannot lose it.
        arm();
        if cond() {
            return;
        }
        schedule(|t| {
            if cond() {
                t.requeue_current();
            } else {
                let id = t.cur();
                let priority = t.task(id).priority;
                t.sched.sleep_uninterruptible(id, priority, u64::MAX);
            }
        });
    }
}

/// [`block_until_uninterruptible_armed`] whose park also ends at `deadline`:
/// the condition, the clock, and never a signal - with the wake-up
/// registration still run before **every** sleep.
///
/// The pair exists for a claim wait on a device that cannot afford an
/// unbounded park: the registration covers a waiter that is woken and sent
/// back to sleep, and the deadline covers a wake that was delivered but never
/// observed (a task left in the sleep heap while the clock moved on - the
/// aarch64 sweep's idle machine with a task asleep on the block claim,
/// `docs/notes/` §7 R.9). A `u64::MAX` park has neither end.
pub fn block_until_uninterruptible_armed_until(
    site: u8,
    cond: impl Fn() -> bool,
    arm: impl Fn(),
    deadline: u64,
) {
    note_park_current(site);
    loop {
        if cond() || hal::since_boot_nanos() >= deadline {
            return;
        }
        arm();
        if cond() || hal::since_boot_nanos() >= deadline {
            return;
        }
        schedule(|t| {
            let now = hal::since_boot_nanos();
            if cond() || now >= deadline {
                t.requeue_current();
            } else {
                let id = t.cur();
                let priority = t.task(id).priority;
                t.sched.advance(now);
                let remaining = deadline.saturating_sub(now).max(1);
                t.sched.sleep_uninterruptible(id, priority, remaining);
            }
        });
    }
}

pub fn pause() -> ! {
    block_until(|| false);
    unreachable!("a task blocked on `false` is only ever woken to die")
}

/// Make a sleeping task runnable again, ahead of its deadline.
///
/// Returns whether it was asleep. Every other answer is a no-op: a running or
/// ready task will look at its condition again on its own, and an exited task
/// is gone. The caller must have made the task's wait condition true *before*
/// calling this, inside the same critical section if the condition is shared
/// state - otherwise the task may wake, see a false condition, and sleep again.
/// Express `mask` as a task's affinity and tell the cores it names.
///
/// A core asleep in its idle park is not looking at the queue, so a mask that
/// makes it eligible is a wake as much as a placement rule; measured: without
/// the wake the task stayed queued for 200 ms, with it a mask sent a task to
/// core 1 and core 1 ran it.
/// The mask a task runs under: what it expressed, or every core the machine
/// has when it expressed none. That second answer is the reported mask *and*
/// the placement since 2026-12-12 (`may_run_within` answers every online core
/// for an unexpressed task), so `sched_getaffinity` describes exactly the set
/// the picker honours. One reader for the two doors (`set`/`get`), so a caller
/// cannot write one mask and read another.
#[cfg(target_os = "none")]
pub(crate) fn affinity_of(id: TaskId) -> u64 {
    with_table(|table| {
        table
            .tasks
            .get(id.0)
            .and_then(Option::as_ref)
            .map_or(super::online_mask(), |task| {
                if task.affinity == u64::MAX {
                    super::online_mask()
                } else {
                    task.affinity
                }
            })
    })
}

#[cfg(target_os = "none")]
pub(crate) fn set_affinity(id: TaskId, mask: u64) {
    let displaced = with_table(|table| table.set_affinity(id, mask));
    // Only the core a running task is displaced from is poked, which is what
    // Linux's `set_cpus_allowed_ptr` does: a task that is no longer allowed
    // where it stands is migrated, and a task that is only queued needs no
    // wake at all because the ready queue is global - any core the mask names
    // takes it at its next pick. Waking every named core, which stood here,
    // was an interrupt storm for a mask change.
    if let Some(slot) = displaced {
        let _ = crate::hal::kernel::wake_core_slot(slot);
    }
}

pub fn wake(id: TaskId) -> bool {
    // An uninterruptible sleeper woken by a device marks its owner's core, so
    // the idle tick that follows charges `iowait` even though the task is
    // already out of the heap.
    let (hit, woke_core) = with_table(|t| {
        let uninterruptible = t.sched.sleeper_uninterruptible(id);
        let hit = t.sched.wake(id);
        let core = if hit && uninterruptible {
            // A wake on a task that no longer holds a slot is a no-op by this
            // function's contract. The queue entry should have been retired
            // when the slot went back to the allocator; reading the slot
            // through `task()` would turn a stale entry into a machine panic
            // from an interrupt (`complete_irq`'s stale mailbox waiter).
            t.tasks
                .get(id.0)
                .and_then(Option::as_ref)
                .map(|task| task.home_core as usize)
        } else {
            None
        };
        (hit, core)
    });
    if let Some(core) = woke_core {
        crate::sched::cpustat::note_uninterruptible_wake(core);
    }
    WAKE_CALLS.fetch_add(1, Ordering::Relaxed);
    if hit {
        WAKE_HITS.fetch_add(1, Ordering::Relaxed);
    } else {
        WAKE_MISSES.fetch_add(1, Ordering::Relaxed);
    }
    hit
}

/// How often [`wake`] was called, and how often the task it named was actually
/// asleep. A wake that misses is a no-op by contract (a running or ready task
/// re-checks its condition on its own) - so a stall with `misses` growing and a
/// task parked anyway is the one reading that separates "the wake went to the
/// wrong place" from "the woken task slept again" (`docs/notes/` §7 R.9).
pub static WAKE_CALLS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static WAKE_HITS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static WAKE_MISSES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Fire any interval timer whose deadline has passed, waking its sleeper.
///
/// Three call sites because the CPU can be in three places when a deadline
/// comes due: the clock interrupting a task (preempt), the scheduler idling
/// (next_turn), and the syscall gate. Missing one would leave a caller that
/// only ever does one of the three waiting forever.
pub fn check_itimer() {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    heartbeat();
    with_table(|t| t.check_itimers());
}

/// The counter a timer `which` names is now at, for arming a fresh deadline.
///
/// `setitimer` names a time *relative to now* on a timer's own clock, and the
/// two CPU clocks are not the wall tick - so the base has to come from the
/// same counter `check_itimers` will compare against. One door, so an arming
/// site cannot pick the wrong base and produce a timer that never fires.
pub fn itimer_now(which: usize) -> u64 {
    with_table(|t| {
        let task = t.task(t.cur());
        let clock = match which {
            ITIMER_REAL => ItimerClock::Wall,
            ITIMER_VIRTUAL => ItimerClock::TaskCpu,
            _ => ItimerClock::ProcessCpu,
        };
        clock.now(task)
    })
}

/// Install `new` as the running task's timer `which`, reporting what was
/// there - the value-plus-interval pair `setitimer`'s old_value wants.
pub fn itimer_swap(which: usize, new: Option<ItimerState>) -> Option<ItimerSnapshot> {
    #[cfg(all(target_os = "none", feature = "selftest"))]
    selftest_arm_gate(1, which != usize::MAX && new.is_some());
    with_table(|t| {
        let task = t.task_mut(t.cur());
        let old = task.itimers[which];
        task.itimers[which] = new;
        // Under the table lock, after the timer is recorded: the scan on the
        // boot processor also holds this lock and writes the flag back to the
        // state it saw, so a publish before the lock can be overwritten by a
        // scan that did not see the timer yet (`timer_arm` above carries the
        // four-core measurement).
        if new.is_some() {
            ITIMER_ARMED.store(true, Ordering::Relaxed);
        }
        old.map(|state| ItimerSnapshot {
            interval_ticks: state.interval_ticks,
            remaining_ticks: state.deadline.saturating_sub(state.clock.now(task)),
        })
    })
}

/// Read the running task's timer `which` without disturbing it.
pub fn itimer_snapshot(which: usize) -> Option<ItimerSnapshot> {
    with_table(|t| {
        let task = t.task(t.cur());
        let state = task.itimers[which].as_ref()?;
        Some(ItimerSnapshot {
            interval_ticks: state.interval_ticks,
            remaining_ticks: state.deadline.saturating_sub(state.clock.now(task)),
        })
    })
}

/// Make the running task a POSIX timer, answering the id `timer_t` names it
/// by, or the errno the refusal carries.
///
/// `target` is the thread a `SIGEV_THREAD_ID` expiry aims at; the table is
/// what can check it belongs to the caller's thread group, which is Linux's
/// own validation - a timer aimed at another process's thread is a way to
/// signal a process the caller may have no right to signal.
///
/// A timer is born disarmed, exactly as Linux's is: `timer_create` only makes
/// the record, and `timer_settime` is what arms it. The new timer's **slot** is
/// the lowest free one; the **number** it answers with is the group's next
/// counter value, never a slot that has been handed out before, because Linux
/// never gives a deleted timer's number to the next one (measured: five
/// creates answer 0..4, delete 1, the sixth answers **5** -
/// the t.c probe). The two used to be the same number, which made
/// a deleted timer's handle start naming whichever timer took its slot.
///
/// `clock` is the clock the timer is *on*, and it is part of the record rather
/// than of the arithmetic at each door: an expiry, a `timer_gettime` and a
/// `timer_settime`'s `old_value` all have to subtract from the same reading the
/// deadline was built against ([`TimerClock`]).
pub fn timer_alloc(
    signo: u8,
    value: u64,
    notify: TimerNotify,
    clock: TimerClock,
    clock_id: i32,
) -> Result<u32, isize> {
    with_table(|t| {
        if let TimerNotify::Thread(target) = notify {
            let ok = task_ok_for_timer(t, target).is_some_and(|grp| grp == t.task(t.cur()).tgid);
            if !ok {
                return Err(crate::err::EINVAL);
            }
        }
        // The group's table: `timer_create` by any thread, `timer_gettime`
        // from any thread, and an expiry fires the same table (`§2.11`).
        let leader = t.task(t.cur()).tgid;
        let task = t.task_mut(leader);
        let slot = (0..TIMER_SLOTS).find(|&s| task.timers[s].is_none());
        let Some(slot) = slot else {
            return Err(crate::err::EAGAIN);
        };
        let id = task.next_timer_id;
        task.next_timer_id = task.next_timer_id.wrapping_add(1);
        task.timers[slot] = Some(PosixTimer {
            interval_ticks: 0,
            deadline: None,
            signo,
            value,
            notify,
            overrun: 0,
            last_overrun: 0,
            clock,
            clock_id,
            wall_anchor: None,
            id,
        });
        Ok(id)
    })
}

/// A named thread's own CPU reading in ticks, or `None` when that thread is
/// gone or its slot has been handed to somebody else.
///
/// The generation is what makes this honest: a `CLOCK_THREAD_CPUTIME_ID` timer
/// keeps the slot its creator had, and a slot outlives the thread in it, so
/// without the check a timer whose creator died would read the next task's CPU -
/// the same class of defect AGENTS.md §5 records for `setpriority`/`prlimit64`
/// indexing a table with a raw number, and for a pidfd naming a recycled pid.
fn self_task_cpu(t: &Table, id: TaskId, generation: u64) -> Option<u64> {
    if t.generations.get(id.0).copied() != Some(generation) {
        return None;
    }
    let task = t.tasks.get(id.0).and_then(|slot| slot.as_ref())?;
    if task.exited {
        return None;
    }
    Some(
        task.cpu_user
            .load(core::sync::atomic::Ordering::Relaxed)
            .saturating_add(task.cpu_system.load(core::sync::atomic::Ordering::Relaxed)),
    )
}

/// The slot holding the running task's timer numbered `id`, or `None` when the
/// number names no live timer of this group.
///
/// The number and the slot came apart when ids stopped being reused: the table
/// is still `TIMER_SLOTS` slots, but a number outlives the slot it was born in
/// only until the timer is deleted, and never comes back afterwards. Eight
/// slots make the scan free.
fn timer_slot(t: &Table, id: usize) -> Option<usize> {
    let task = t.task(t.task(t.cur()).tgid);
    task.timers
        .iter()
        .position(|slot| slot.as_ref().is_some_and(|timer| timer.id as usize == id))
}

/// The thread group a task belongs to, for the `SIGEV_THREAD_ID` check, or
/// `None` when no such task is alive.
fn task_ok_for_timer(t: &Table, target: TaskId) -> Option<TaskId> {
    t.tasks
        .get(target.0)
        .and_then(Option::as_ref)
        .filter(|task| !task.exited)
        .map(|task| task.tgid)
}

/// What `timer_arm` answers: the state it replaced, or the reason it could not.
pub enum TimerArm {
    /// The timer was armed (or disarmed); these are the ticks it held before.
    Armed(u64, u64),
    /// No timer of this task's has that id - `EINVAL`.
    NoSuchTimer,
    /// The timer exists, but the thread its clock counts has exited, so it
    /// cannot be armed again - Linux's **`ESRCH`**.
    ///
    /// Measured on 7.3.4 (the disarm.c probe): after the creating
    /// thread of a `CLOCK_THREAD_CPUTIME_ID` timer exits, `timer_gettime`
    /// still answers 0/0 (so the timer was *disarmed*, not deleted),
    /// `timer_getoverrun` answers 0, `timer_delete` answers 0 - and
    /// `timer_settime` answers `ESRCH` (3). The clock has no reading left to
    /// arm a deadline against, and `ESRCH` is Linux's word for exactly that.
    ClockGone,
    /// The timer's clock cannot name an **absolute** deadline exactly: a CPU
    /// clock's instant is on its own counter, not the tick counter the wait is
    /// measured against - answered `EINVAL` (Linux serves such an arm on that
    /// counter; the refusal is this family's named gap). The wall clock's
    /// absolute form is served: its instant converts through the boot epoch and
    /// is re-derived when the clock is set.
    ClockNotAbsolute,
}

/// Arm or disarm the running task's timer `slot`, reporting the state it
/// replaced as `(interval, remaining)` ticks - the pair `timer_settime`'s
/// `old_value` wants. `None` is an id that names no timer of this task's.
///
/// `value_ticks` is zero for a disarm and the timespec's value in ticks for an
/// arm; the deadline itself is computed **here**, against the timer's own clock
/// ([`TimerClock`]), because that is the only place both the clock and the
/// reading are in hand - a caller converting a timespec into a tick-counter
/// value would arm a CPU-time timer against machine uptime, which is the defect
/// this signature exists to make unspellable (`§6.123`).
///
/// `absolute` says the arm names a deadline rather than a span: on the
/// monotonic pair `value_ticks` **is** that deadline (its reading is the tick
/// counter itself); on the wall clock `wall_instant` carries the instant in
/// nanoseconds since the epoch, converted here through the boot anchor
/// ([`mpos_abi::wall_instant_ticks`], rounded up with a past instant zero, so
/// its host tests pin this arithmetic). The arm stores the **anchor** it
/// converted under rather than the instant, so a settled clock re-derives the
/// deadline from the current tick - which is what keeps a periodic timer's
/// grid across a set. A CPU clock's absolute instant
/// is on its own counter, so it answers [`TimerArm::ClockNotAbsolute`] rather
/// than arm against the wrong base (`§6.97`).
pub fn timer_arm(
    id: usize,
    interval_ticks: u64,
    value_ticks: u64,
    absolute: bool,
    wall_instant: Option<u64>,
) -> TimerArm {
    #[cfg(all(target_os = "none", feature = "selftest"))]
    selftest_arm_gate(0, value_ticks != 0);
    with_table(|t| {
        let Some(slot) = timer_slot(t, id) else {
            return TimerArm::NoSuchTimer;
        };
        let leader = t.task(t.cur()).tgid;
        // The clock's own reading first, while the borrow is shared: a
        // `CLOCK_THREAD_CPUTIME_ID` timer reads a thread that is usually not
        // the one whose table this is (`§6.168`).
        let clock = match t.task(leader).timers.get(slot).and_then(Option::as_ref) {
            Some(timer) => timer.clock,
            None => return TimerArm::NoSuchTimer,
        };
        // An absolute arm names a deadline the timer's clock has to be able to
        // express. The CPU clocks cannot (their instants are on their own
        // counters), and a wall absolute needs the instant the handler read.
        // Refused before anything is mutated, so the caller's timer keeps the
        // state it had (`timer_settime` reports it back only on success).
        if absolute && matches!(clock, TimerClock::Process | TimerClock::Thread { .. }) {
            return TimerArm::ClockNotAbsolute;
        }
        if absolute && matches!(clock, TimerClock::Wall) && wall_instant.is_none() {
            return TimerArm::ClockNotAbsolute;
        }
        let thread_now = match clock.thread() {
            Some((thread, generation)) => self_task_cpu(t, thread, generation),
            None => None,
        };
        // A thread clock whose thread has gone cannot be armed again: Linux
        // answers `ESRCH`, measured (the disarm.c probe).
        if clock.thread().is_some() && thread_now.is_none() {
            return TimerArm::ClockGone;
        }
        let task = t.task_mut(leader);
        let group_now = {
            let (utime, stime, _, _) = task.mm.cpu_all();
            utime.saturating_add(stime)
        };
        let now = clock.now(hal::ticks(), group_now, thread_now);
        let Some(timer) = task.timers.get_mut(slot).and_then(Option::as_mut) else {
            return TimerArm::NoSuchTimer;
        };
        let old = (
            timer.interval_ticks,
            timer.deadline.map_or(0, |d| d.saturating_sub(now)),
        );
        timer.interval_ticks = interval_ticks;
        let wall = (absolute && matches!(clock, TimerClock::Wall))
            .then_some(wall_instant)
            .flatten();
        timer.deadline = (value_ticks != 0).then(|| {
            if absolute {
                match wall {
                    Some(instant) => mpos_abi::wall_instant_ticks(
                        instant,
                        hal::boot_epoch_nanos(),
                        hal::TICK_HZ as u64,
                    ),
                    None => value_ticks,
                }
            } else {
                now + value_ticks
            }
        });
        // An armed absolute wall arm's tick is a reading under the anchor in force
        // at this instant; storing that anchor is what lets a settled clock
        // re-derive the same wall point (`retime_wall_timers`), grid included.
        timer.wall_anchor = (value_ticks != 0)
            .then_some(wall)
            .flatten()
            .map(|_instant| hal::boot_epoch_nanos());
        // Arming is what resets `it_overrun_last`, and a disarm resets it too:
        // measured on 7.3.4, a timer read once with 2 overruns answered 0 as
        // soon as it was disarmed, and re-arming answered 0 as well
        // (the rearm.c/first.c probes). Linux sets
        // `it_overrun_last = 0` in `do_timer_settime`, which is the same place
        // this assignment sits - the table's own arm/disarm door.
        timer.last_overrun = 0;
        // Publish the armed flag **under the table's lock**, after the timer
        // has its deadline: the scan on the boot processor runs under the same
        // lock and resets the flag to what it saw. Publishing it before the
        // lock let a scan that ran in that window find no armed timer, store
        // `false`, and leave every later POSIX timer on this machine invisible
        // to `check_posix_timers` for the rest of the boot (`t-sfd-timer-record`
        // and `t-timer-cpuclock` on a four-core aarch64 sweep).
        if value_ticks != 0 {
            POSIX_TIMERS_ARMED.store(true, Ordering::Relaxed);
        }
        TimerArm::Armed(old.0, old.1)
    })
}

/// Re-derive every armed **wall-clock absolute** timer's tick deadline from the
/// anchor its current tick is a reading under, after the boot epoch moved
/// (`settimeofday` or `clock_settime`). Linux's `clock_was_set` re-bases the
/// realtime timers the same way, and it keeps a periodic timer on its wall
/// grid: a forward set can make a timer due at once, a backward one pushes it
/// out, and the grid the deadline walks is the one it was armed on. The
/// ordinal expiry scan fires it, because the tick deadline is what every
/// reader uses afterwards (`timer_gettime` included).
pub fn retime_wall_timers() {
    let hz = hal::TICK_HZ as u64;
    let anchor = hal::boot_epoch_nanos();
    let nanos_per_tick = (1_000_000_000 / hz.max(1)).max(1);
    with_table(|t| {
        for task in t.tasks.iter_mut().flatten() {
            for timer in task.timers.iter_mut().flatten() {
                // `deadline` is the armed flag: a one-shot that has fired has
                // no deadline, and re-deriving would resurrect it on the next
                // clock set.
                if matches!(timer.clock, TimerClock::Wall)
                    && let (Some(deadline), Some(old_anchor_ns)) =
                        (timer.deadline, timer.wall_anchor)
                {
                    // The wall instant the **current** tick names under the
                    // anchor it was converted against, then its tick under the
                    // new anchor - the deadline stays the same wall reading,
                    // and a periodic timer's advanced tick keeps the grid.
                    let instant_ns =
                        old_anchor_ns.saturating_add(deadline.saturating_mul(nanos_per_tick));
                    timer.deadline = Some(mpos_abi::wall_instant_ticks(instant_ns, anchor, hz));
                    timer.wall_anchor = Some(anchor);
                }
            }
        }
    });
}

/// Latch every timer whose `CLOCK_THREAD_CPUTIME_ID` clock counts `id`, so a
/// thread that has exited leaves its timers a reading they can keep.
///
/// Called **before** the exiting task is marked gone, from the one place that
/// knows a thread's CPU has stopped moving. A timer's clock would otherwise read
/// a dead thread as "no reading" - and worse, once the slot were reused it would
/// read the newcomer's CPU, which is the shape `self_task_cpu`'s generation check
/// refuses and this call makes unnecessary for the ordinary case.
///
/// Linux's own answer is that a `CLOCK_THREAD_CPUTIME_ID` timer's clock freezes
/// when its thread exits, measured on 7.3.4 (the t4.c probe: 300 ms
/// of main-thread CPU produced 0 further expiries), and `timer_gettime` reads
/// `0.000000000` on the frozen clock (`t3.c`). Latched, a timer armed 10 s on a
/// dead thread therefore stays armed and silent rather than firing on a
/// stranger's CPU.
pub fn latch_thread_clocks(t: &mut Table, id: TaskId) {
    let generation = match t.generations.get(id.0) {
        Some(generation) => *generation,
        None => return,
    };
    let reading = match t.tasks.get(id.0).and_then(|slot| slot.as_ref()) {
        Some(task) => task
            .cpu_user
            .load(core::sync::atomic::Ordering::Relaxed)
            .saturating_add(task.cpu_system.load(core::sync::atomic::Ordering::Relaxed)),
        None => return,
    };
    let leader = match t.tasks.get(id.0).and_then(|slot| slot.as_ref()) {
        Some(task) => task.tgid,
        None => return,
    };
    // The timer table is the thread **group's** (`§2.11`): a worker may create
    // a timer that outlives it, so the group's table is what to walk.
    //
    // What Linux does to such a timer when its clock dies is **disarm** it, and
    // that is measured rather than read: after `pthread_join`, `timer_gettime`
    // succeeds with `value = interval = 0`, `timer_getoverrun` is 0,
    // `timer_settime` answers **`ESRCH`**, and `timer_delete` still answers 0
    // (the disarm.c probe on 7.3.4). So the timer keeps existing
    // and stops counting - not a frozen reading, which is what the note this
    // replaces had assumed, and not a deletion, which would make `delete`
    // answer `EINVAL`. Disarming is also the shape that cannot lie: a deadline
    // on a clock nobody can advance has no honest remaining value.
    if let Some(task) = t.tasks.get_mut(leader.0).and_then(Option::as_mut) {
        for timer in task.timers.iter_mut().flatten() {
            if timer.clock.latch(id, generation, reading) {
                timer.deadline = None;
                timer.interval_ticks = 0;
                timer.overrun = 0;
                timer.last_overrun = 0;
            }
        }
    }
}

/// Read a timer's `(interval, remaining)` in ticks, for `timer_gettime`.
/// `None` is an id that names no timer of this task's; a disarmed timer
/// answers zero remaining, exactly as Linux's does.
pub fn timer_state(id: usize) -> Option<(u64, u64)> {
    with_table(|t| {
        let slot = timer_slot(t, id)?;
        let leader = t.task(t.cur()).tgid;
        // Both readings are `&self` reads of the table, so they are taken
        // before the timer is borrowed out of it (`§6.168`).
        let (utime, stime, _, _) = t.task(leader).mm.cpu_all();
        let timer = t.task(leader).timers.get(slot)?.as_ref()?;
        let thread_now = timer
            .clock
            .thread()
            .and_then(|(id, generation)| self_task_cpu(t, id, generation));
        let now = timer
            .clock
            .now(hal::ticks(), utime.saturating_add(stime), thread_now);
        Some((
            timer.interval_ticks,
            timer.deadline.map_or(0, |d| d.saturating_sub(now)),
        ))
    })
}

/// The overrun count `timer_getoverrun` reports, or `None` for an id that
/// names no timer of this task's.
///
/// This is Linux's `it_overrun_last` and not [`PosixTimer::overrun`]: the two
/// are different numbers on purpose, and the difference is measured. A 20 ms
/// timer left unread for 400 ms delivered a record carrying `si_overrun` 19
/// while this door answered **0** at each of four asks taken along the way,
/// and answered 19 only after the record was read; a disarm took it back to 0
/// (the last.c/life2.c/rearm.c/first.c probes). A caller asking here
/// before it reads its first record must be told 0 - the record it has not
/// read is the door that carries the accumulation.
pub fn timer_overrun(id: usize) -> Option<u32> {
    with_table(|t| {
        let slot = timer_slot(t, id)?;
        let leader = t.task(t.cur()).tgid;
        Some(t.task(leader).timers.get(slot)?.as_ref()?.last_overrun)
    })
}

/// Free a timer's slot. The id dies with it: a later use of the same number
/// is `EINVAL`, whether or not the slot has been handed out again, because a
/// timer that was deleted is not a timer whatever occupies its slot now.
pub fn timer_remove(id: usize) -> bool {
    with_table(|t| {
        let slot = match timer_slot(t, id) {
            Some(slot) => slot,
            None => return false,
        };
        let leader = t.task(t.cur()).tgid;
        let task = t.task_mut(leader);
        let (signo, handle) = match task.timers.get(slot).and_then(Option::as_ref) {
            Some(timer) => (timer.signo, timer.id),
            None => return false,
        };
        // Deleting a timer whose expiry is still unread frees its `sigqueue`
        // while leaving the pending **bit** set - Linux's own shape, measured on
        // 7.3.4 (the del.c/del2.c/del3.c/del4.c probes): after the
        // delete the bit is still in `sigpending`, but a take answers `EAGAIN`,
        // a blocking `sigtimedwait` parks its whole timeout and then answers
        // `EAGAIN`, unblocking runs no handler, and a `signalfd` read is
        // `EAGAIN`. The bit disappears at the first failed dequeue.
        //
        // This kernel used to keep the record, so a deleted timer's expiry was
        // still *delivered* - the handler ran and a `signalfd` read handed back
        // a full record naming a timer that no longer existed. The marker is
        // what tells the two apart; it is set only when a record is actually
        // waiting, because a timer deleted before it fired leaves nothing.
        let waiting = task.signals & crate::sched::signal::bit(signo) != 0;
        if waiting {
            if crate::sched::signal::is_rt(signo) {
                task.rtq.mark_freed(signo, handle);
            } else {
                let at = (signo as usize).min(crate::sched::signal::SIGINFO_SLOTS - 1);
                if task.siginfo[at].signo == signo as i32 {
                    task.siginfo[at].freed = true;
                }
            }
        }
        match task.timers.get_mut(slot) {
            Some(slot @ Some(_)) => slot.take().is_some(),
            _ => false,
        }
    })
}

/// Called from the clock interrupt: the running task has used its slice.
///
/// Does nothing before [`init`], and nothing at all when the scheduler itself is
/// running. The scheduler is resumed by tasks handing over to it, never by being
/// picked, so preempting it would leave it suspended halfway through a switch it
/// had already committed to.
pub fn preempt() {
    if !STARTED.load(Ordering::Relaxed) || is_scheduler(current()) {
        return;
    }
    preempt_now();
}

/// The clock if it caught a task in ring 3, where an armed restartable sequence
/// is the one thing the switch must not do.
///
/// The interrupted address is the machine's to read (the trap frame on one
/// machine, `ELR_EL1` on the other) and this is the only caller that knows it
/// was a *user* address. A task inside its armed span keeps the core for this
/// tick - the tick is spent, not the promise - and a task that is still inside
/// it on the next tick is ended, because a span is instructions and never a
/// millisecond (`crate::sched::rseq`'s header carries both measured readings).
pub fn preempt_at(ip: usize) {
    if !STARTED.load(Ordering::Relaxed) || is_scheduler(current()) {
        return;
    }
    match crate::sched::rseq::tick(ip) {
        crate::sched::rseq::Tick::Preempt => {}
        crate::sched::rseq::Tick::Defer => return,
        crate::sched::rseq::Tick::Kill => die_of_fatal_signal(crate::sched::signal::SIGSEGV),
    }
    preempt_now()
}

/// The switch itself, after the callers above have had their look.
fn preempt_now() {
    // An interval timer that came due while the task spun in ring 3 fires
    // here, on the clock that is guaranteed to run - which also wakes a task
    // parked in a blocking wait past its deadline.
    check_itimer();
    // A task that never blocks would otherwise never see a signal: the clock
    // is the one thing guaranteed to run while it spins. Delivering here is
    // legal for the same reason being preempted is - the trap frame is on the
    // task's own stack, and `exit` leaves it the way `requeue_current` does.
    deliver_pending_signal();
    schedule(Table::requeue_current);
}

/// End the running task if a fatal signal is waiting, at the one point a task
/// can be interrupted from without a register file to build on: the clock.
///
/// A signal that arrives while the task is spinning in ring 3 is acted on by
/// the next tick, so no program can outlast a `kill` by never making a
/// syscall. Called from interrupt context, where it must not block.
///
/// Only the *fatal* half is done here, and not because a handled one could not
/// be: the machine's trap frame carries the whole interrupted register file, so
/// a handler can be entered from it, and on this machine that is what happens -
/// the machine's interrupt entry hands its frame to
/// `hal::kernel::deliver_at_trap` before it preempts
/// (`arch/src/arch/aarch64/vectors.rs`, `docs/notes/` §2.13). What is left for
/// this function is the case with no frame at all to build on, which is also the
/// case that cannot wait: a signal with no handler ends the task, and a task
/// that never makes a syscall would otherwise never end.
///
/// A signal the task has blocked is not even looked at: that is what blocking
/// means.
pub fn deliver_pending_signal() {
    if let Some(sig) = take_fatal_signal() {
        die_of_fatal_signal(sig);
    }
}

/// Turn interrupts on and wait for the next one.
///
/// The only sanctioned way to stand still. A task resumed by [`schedule`] has
/// interrupts off - the switch saves the flags after its own `cli` - so a
/// busy loop parks this core deaf to its own clock, its own keyboard and every
/// other line. This is `sti; hlt`: the `sti` lets the interrupt through, the
/// `hlt` stops the core until it arrives, and `idle` takes interrupts back off
/// before returning so the caller is in the state `with_table` expects.
///
/// For a task with nothing left to do, and for the scheduler when the ready
/// queue is empty.
pub fn wait_for_interrupt() {
    // The heartbeat is fired from here as well as from the syscall gate and the
    // preempt path, because an all-parked machine reaches *none* of those. The
    // earlier reading concluded the idle loop could not print at all ("it
    // printed nothing at all"), but that reading was of a dump built under the
    // table lock; a heartbeat already owns the console's own no-park write and
    // is safe here. Without this the one failure shape the instruments cannot
    // see is exactly the one a deadlock produces: every task parked, no syscall
    // to enter, nothing in ring 3 to preempt, and a silent wire
    // (`docs/notes/` §7 R.9's "no heartbeat means nothing is running").
    check_itimer();
    hal::idle();
}

/// The `#NM` (device-not-available) trap: a task used a floating-point
/// instruction before its registers had been loaded back, which is the deferred
/// half of the switch.
///
/// Interrupts arrive here already off, and this takes the table lock the same
/// way any other handler does - which is safe because a fault of this kind can
/// only be raised by ring-3 code: the kernel is built `soft-float`, so nothing
/// between the switch setting `CR0.TS` and this handler was ever holding the
/// lock with a vector instruction in flight.
///
/// The `#NM` vector is x86_64's; the aarch64 IDT has no such entry, so this
/// handler (and the lazy `reclaim_fpu` it drives) exists only on x86_64.
#[cfg(mpos_fpu_trap)]
pub fn device_not_available() {
    with_table(|t| t.reclaim_fpu());
}

/// Put a signal frame's floating-point image back on the running task.
///
/// The free-function door to [`Table::set_signal_fpu`], because `rt_sigreturn`
/// is the caller and it lives above the table: the frame's machine half hands the
/// image back (`hal::SignalFrameExit::fpu`) and this is what makes it the task's
/// again.
///
/// x86_64's lazy scheme only - see the method.
#[cfg(mpos_fpu_trap)]
pub fn set_signal_fpu(bytes: &[u8; hal::FPU_BYTES]) {
    with_table(|t| t.set_signal_fpu(bytes));
}

/// The one path off a task's stack.
#[track_caller]
pub(crate) fn schedule(prepare: impl FnOnce(&mut Table)) {
    // A switch under a live `&mut Table` aliases it. That is not a rule anyone
    // can reliably remember across a call graph - `with_table`'s closures call
    // into the filesystem, the filesystem parks, and the park lands here - so it
    // is checked at the one place every switch goes through
    // (`docs/notes/` §6.181: the fault that resolved its own page inside a
    // borrow). The panic names the rule and the caller, because the fix is
    // always to move the parking call out of the closure.
    assert!(
        !table_borrowed(),
        "a task switch was asked for inside a `with_table` closure: that closure \
         must not park, sleep or yield (see `with_table`'s doc, and \
         `docs/notes/` 6.181 for the fault that did)",
    );
    // The invariant the door's doc states, measured rather than asked for: if
    // anything held a cross-core lock across the switch this records a non-zero
    // figure, and `no_lock_is_held_across_a_switch` in the self-test reads it.
    let _ = mpos_spin::note_switch_held();
    // A shootdown deferred where waiting was not allowed is settled here, at the
    // machine's most regular safe point: no table lock is held, and nothing has
    // been switched yet. A mask still owed an ack is drained before the next
    // task runs, so it cannot outlive the point it was recorded at.
    #[cfg(target_os = "none")]
    {
        // And the other direction: a core that was asked to drop a translation
        // serves that request here, because this is where it is *known* to be
        // in task context with interrupts on. The idle loop serves it too, for
        // a core that is parked rather than switching.
        crate::hal::kernel::service_pending_flush();
        crate::hal::kernel::settle_deferred_tlb_shootdowns();
    }
    crate::sync::irq::with(|cs| {
        // The machine-wide lock is held for the table work and released before
        // the switch, so another core can take the table the moment this one
        // yields. The switch itself stays inside the critical section: the two
        // stacks are swapped here, and an interrupt landing between the release
        // and the swap would run on a half-changed machine.
        let (outer, class) = table_lock_take();
        let (from, to) = table_mut(cs, |table| table.hand_over(prepare));
        let woken = table_mut(cs, |table| table.ready_wake_mask());
        table_lock_release(outer, class);
        wake_cores(woken);
        // One switch, counted after the table borrow is dead and before the
        // stacks change: `/proc/stat`'s `ctxt` is this number, and Linux counts
        // every switch the same way - the count is the machine's, not a task's,
        // so there is no table state to guard it with.
        crate::sched::cpustat::count_switch();
        unsafe { hal::switch_context(from, to) };
    });
}

/// Selftest door: an exited task survives one `reap` while the core that
/// abandoned it still names it in `switching_from`, and is collected by the
/// next one.
///
/// The window itself is nanoseconds wide and cannot be raced from a test - what
/// a test *can* pin is the rule `reap` applies, which is the rule the window
/// needs (`switching_from`'s own note has the measurement).
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) fn pin_reap_waits_for_switching_from() -> Result<(), &'static str> {
    // The body blocks rather than returns: a scheduler turn between the spawn
    // and the window can pick this task, and a body that *finished* would leave
    // a death record behind, which makes `reap` refuse the slot for a different
    // reason and the claim read the wrong failure (measured on aarch64, where a
    // boot with three landed cores loses that race).
    // Confined to this core by `spawn_on_core`: a probe task that any core may
    // steal can be picked by an application processor between the spawn and
    // the window, land in *that* core's `switching_from`, and then the last
    // claim below asks about a different core's switch (measured: with the
    // mask alone placing a task, this check read `reap never collected the
    // abandoned task once the window closed`). The property this case pins is
    // the rule one core applies, not how another core's switch ends.
    let core = Table::core_slot();
    let id = crate::sched::spawn_on_core(core as u32, || crate::sched::block_until(|| false));
    let kept = with_table(|t| {
        let Some(task) = t.tasks[id.0].as_mut() else {
            return false;
        };
        // Out of every ready band first: the body is empty and a scheduler turn
        // between this spawn and this window can pick it, run it and record its
        // death, after which `reap` would refuse it for a *different* reason
        // (`exit_code_pending`) and the claim would read the wrong failure.
        t.sched.leave_ready(id);
        task.exited = true;
        note_tenant_exited(id.0);
        t.switching_from[core] = id;
        t.reap();
        t.tasks[id.0].is_some()
    });
    if !kept {
        return Err("reap collected a task the core had only just abandoned");
    }
    let gone = with_table(|t| {
        t.switching_from[core] = TaskId(usize::MAX);
        t.reap();
        t.tasks[id.0].is_none()
    });
    if !gone {
        return Err("reap never collected the abandoned task once the window closed");
    }
    Ok(())
}

/// Selftest door: a slot the reaper frees leaves no scheduler queue naming
/// it, and a later wake on the old id is a miss.
///
/// The four-core aarch64 crash this pins was `complete_irq -> wake ->
/// "there is no task 9"`: a sibling marked exited by its group's exit while it
/// was still running went on to park in the block mailbox (its own park
/// closure slept it after `end_group_siblings` had retired it), the reaper
/// freed the slot, and the completion interrupt woke a sleep entry whose slot
/// was already gone. The state is built directly here rather than raced -
/// spawn, mark exited, sleep, reap - and the reaper's own retire is what the
/// final miss measures.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) fn pin_reap_retires_the_slots_scheduler_entries() -> Result<(), &'static str> {
    let id = crate::sched::spawn_on_core(Table::core_slot() as u32, || {
        crate::sched::block_until(|| false)
    });
    let retired = with_table(|t| {
        let priority = match t.tasks.get_mut(id.0).and_then(Option::as_mut) {
            Some(task) => {
                task.exited = true;
                task.priority
            }
            None => return false,
        };
        // The spawned task is ready; take that entry out first, then build
        // the stale state the window produced: exited, retired, and then put
        // back into the uninterruptible sleep heap by its own park.
        t.sched.leave_ready(id);
        t.sched.retire(id);
        note_tenant_exited(id.0);
        t.sched.sleep_uninterruptible(id, priority, u64::MAX);
        if !t.sched.sleeper_uninterruptible(id) {
            return false;
        }
        t.reap();
        t.tasks[id.0].is_none() && !t.sched.is_sleeping(id)
    });
    if !retired {
        return Err("reap freed a slot that still had a sleep entry queued");
    }
    if crate::sched::wake(id) {
        return Err("wake found a sleep entry for a slot the reaper already freed");
    }
    Ok(())
}

/// The selftest gate that separates a timer's flag publication from the timer
/// record it announces. `which` 0 is POSIX `timer_arm`, 1 is `itimer_swap`.
#[cfg(all(target_os = "none", feature = "selftest"))]
static SELFTEST_ARM_GATE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
#[cfg(all(target_os = "none", feature = "selftest"))]
static SELFTEST_ARM_WHICH: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
#[cfg(all(target_os = "none", feature = "selftest"))]
static SELFTEST_ARM_DONE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
#[cfg(all(target_os = "none", feature = "selftest"))]
static SELFTEST_ARM_RELEASE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[cfg(all(target_os = "none", feature = "selftest"))]
fn selftest_arm_gate(which: u8, waiting: bool) {
    use core::sync::atomic::Ordering;
    if waiting
        && SELFTEST_ARM_WHICH.load(Ordering::Acquire) == which
        && SELFTEST_ARM_GATE.load(Ordering::Acquire) == 1
    {
        SELFTEST_ARM_GATE.store(2, Ordering::Release);
        while SELFTEST_ARM_GATE.load(Ordering::Acquire) != 0 {
            core::hint::spin_loop();
        }
    }
}

/// Selftest door: the timer-armed flags are published under the table lock,
/// after the record they announce, so a concurrent scan cannot clear them.
///
/// The race is the window between an early `ARMED = true` and the timer's
/// insertion: a scan on the boot processor runs under the table lock, sees no
/// armed timer, and writes `false` back after the armer already published
/// `true`; the timer then never fires (`t-sfd-timer-record`'s "no record in
/// 3000 ms" and `t-timer-cpuclock`'s "0 records on tid 131" under a four-core
/// aarch64 sweep). This pin opens that window deterministically with the
/// selftest gate and requires the flag to be true once the arm returns.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) fn pin_timer_flags_are_published_under_the_table() -> Result<(), &'static str> {
    use core::sync::atomic::Ordering;
    let online = crate::sched::online_mask();
    let here = Table::core_slot();
    let Some(other) =
        (0..crate::percpu::MAX_CPUS).find(|&core| core != here && online & (1u64 << core) != 0)
    else {
        crate::println!("sched: one core online, timer flag ordering is not measured");
        return Ok(());
    };
    // Nothing else in a clean self-test boot should hold an armed timer; if
    // one does, its presence would make the scan leave the flag true for a
    // reason that is not the arm under test.
    let clean = with_table(|t| {
        t.tasks.iter().flatten().all(|task| {
            task.timers
                .iter()
                .flatten()
                .all(|timer| timer.deadline.is_none())
                && task.itimers.iter().all(Option::is_none)
        })
    });
    if !clean {
        return Err("another task held an armed timer before the flag pin".into());
    }

    // POSIX timer: timer_arm(0).
    SELFTEST_ARM_WHICH.store(0, Ordering::Release);
    SELFTEST_ARM_GATE.store(1, Ordering::Release);
    SELFTEST_ARM_DONE.store(false, Ordering::Release);
    SELFTEST_ARM_RELEASE.store(false, Ordering::Release);
    POSIX_TIMERS_ARMED.store(false, Ordering::Relaxed);
    let _task = crate::sched::spawn_on_core(other as u32, || {
        let Ok(timer) = timer_alloc(0, 0, TimerNotify::None, TimerClock::Monotonic, 1) else {
            SELFTEST_ARM_DONE.store(true, Ordering::Release);
            return;
        };
        let _ = timer_arm(timer as usize, 0, 1_000_000, false, None);
        SELFTEST_ARM_DONE.store(true, Ordering::Release);
        while !SELFTEST_ARM_RELEASE.load(Ordering::Acquire) {
            crate::sched::sleep_ticks(1);
        }
        let _ = timer_remove(timer as usize);
    });
    let deadline = hal::since_boot_nanos().saturating_add(2_000_000_000);
    while SELFTEST_ARM_GATE.load(Ordering::Acquire) != 2 {
        if hal::since_boot_nanos() >= deadline {
            SELFTEST_ARM_GATE.store(0, Ordering::Release);
            return Err("the spawned POSIX timer arm never reached the gate".into());
        }
        crate::sched::sleep_ticks(1);
    }
    with_table(|t| t.check_posix_timers());
    SELFTEST_ARM_GATE.store(0, Ordering::Release);
    while !SELFTEST_ARM_DONE.load(Ordering::Acquire) {
        if hal::since_boot_nanos() >= deadline {
            SELFTEST_ARM_RELEASE.store(true, Ordering::Release);
            return Err("the spawned POSIX timer arm never returned".into());
        }
        crate::sched::sleep_ticks(1);
    }
    let posix_ok = POSIX_TIMERS_ARMED.load(Ordering::Relaxed);
    SELFTEST_ARM_RELEASE.store(true, Ordering::Release);
    if !posix_ok {
        return Err("a scan cleared POSIX_TIMERS_ARMED after the timer was armed".into());
    }

    // ITIMER_REAL: itimer_swap(1).
    SELFTEST_ARM_WHICH.store(1, Ordering::Release);
    SELFTEST_ARM_GATE.store(1, Ordering::Release);
    SELFTEST_ARM_DONE.store(false, Ordering::Release);
    SELFTEST_ARM_RELEASE.store(false, Ordering::Release);
    ITIMER_ARMED.store(false, Ordering::Relaxed);
    let _task = crate::sched::spawn_on_core(other as u32, || {
        let _ = itimer_swap(
            ITIMER_REAL,
            Some(ItimerState {
                interval_ticks: 0,
                clock: ItimerClock::Wall,
                deadline: hal::ticks().saturating_add(1_000_000), // itimer-wall-clock-deadline: ITIMER_REAL's own counter, compared by check_itimers
            }),
        );
        SELFTEST_ARM_DONE.store(true, Ordering::Release);
        while !SELFTEST_ARM_RELEASE.load(Ordering::Acquire) {
            crate::sched::sleep_ticks(1);
        }
        let _ = itimer_swap(ITIMER_REAL, None);
    });
    let deadline = hal::since_boot_nanos().saturating_add(2_000_000_000);
    while SELFTEST_ARM_GATE.load(Ordering::Acquire) != 2 {
        if hal::since_boot_nanos() >= deadline {
            SELFTEST_ARM_GATE.store(0, Ordering::Release);
            return Err("the spawned itimer arm never reached the gate".into());
        }
        crate::sched::sleep_ticks(1);
    }
    with_table(|t| t.check_itimers());
    SELFTEST_ARM_GATE.store(0, Ordering::Release);
    while !SELFTEST_ARM_DONE.load(Ordering::Acquire) {
        if hal::since_boot_nanos() >= deadline {
            SELFTEST_ARM_RELEASE.store(true, Ordering::Release);
            return Err("the spawned itimer arm never returned".into());
        }
        crate::sched::sleep_ticks(1);
    }
    let itimer_ok = ITIMER_ARMED.load(Ordering::Relaxed);
    SELFTEST_ARM_RELEASE.store(true, Ordering::Release);
    if !itimer_ok {
        return Err("a scan cleared ITIMER_ARMED after the itimer was armed".into());
    }
    Ok(())
}

/// The id of the processor that holds the table right now, or zero.
///
/// A core's identity here is its **stack page**: the holder stores `rsp >> 14`,
/// which is the same number for every nested call on one core and differs
/// between cores (each has its own kernel stack, and two cores are never
/// inside one 16 KiB page). That makes the lock recursive per core without
/// needing a cheap per-processor id read - `hal::processor_id` walks the LAPIC,
/// which is not mapped this early (the first reading of it in `with_table`
/// hung the boot).
static TABLE_OWNER: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// This core's token for [`TABLE_OWNER`]: its index plus one, so zero always
/// means "free".
///
/// A per-core *register* rather than the stack pointer: the first version used
/// `rsp >> 14`, which changes whenever a deep call chain crosses a 16 KiB
/// boundary, so a nested entry looked like another core and spun for ever. The
/// index is planted by the boot (x86_64 writes `IA32_TSC_AUX`; its default zero
/// is the boot's index) and by every AP in `ap_entry`, and read with one `rdmsr`
/// or `mrs mpidr_el1`.
fn core_token() -> usize {
    #[cfg(target_os = "none")]
    {
        (crate::hal::core_index() as usize) + 1
    }
    #[cfg(not(target_os = "none"))]
    {
        // The host tests run one thread at a time, so one token is enough; it
        // still makes the recursive path reachable (`table_borrow_is_enforced`).
        1
    }
}

/// Whether **this** core is inside a [`with_table`] closure.
///
/// Zero everywhere except inside one, and it exists to make "`f` must not switch
/// tasks" **checkable** rather than a sentence in a doc comment. A closure that
/// parks switches tasks, the switch re-enters the table, and the two
/// `&mut Table`s alias - which is not a race that needs luck to show (one core)
/// but is undefined behaviour the compiler is entitled to miscompile, and which
/// in practice showed as a fault resolved twice (`docs/notes/` §6.181).
///
/// The check is in [`schedule`], the one path off a task's stack: if this core
/// holds the table when a switch is asked for, the closure broke its contract.
/// Asking *this core* (not "any core") is what keeps the guard right under SMP:
/// another processor is allowed to be inside its own closure while this one
/// switches.
pub fn table_borrowed() -> bool {
    TABLE_OWNER.load(Ordering::Acquire) == core_token()
}

/// Run `f` on the task table with interrupts off.
///
/// `f` must not switch tasks - and since item 301 that is **enforced** rather
/// than asked for: [`schedule`] refuses to switch while this core holds the
/// borrow, so the violation halts the machine with a named panic instead of
/// aliasing two `&mut Table`s and corrupting whichever structure the closure
/// held. See the module docs for why the rule exists.
///
/// Across processors the borrow is exclusive too: the first core in takes
/// [`TABLE_OWNER`] with a compare-exchange, and a second spins until it is free.
/// Interrupts are off, so the holder always makes progress. A nested call on
/// the same core sees its own token and only deepens the borrow, which the
/// suite pins (`table_borrow_is_enforced`).
#[track_caller]
pub(crate) fn with_table<R>(f: impl FnOnce(&mut Table) -> R) -> R {
    table_hold(f)
}

/// Borrow the table under the machine-wide lock, run `f`, release both.
///
/// The one implementation of the borrow: [`with_table`] and the two switch
/// paths ([`schedule`], [`scheduler_loop`]) all come through here, so a switch
/// cannot happen while a *second* core is inside the table - which is what the
/// per-core `critical_section` alone allowed.
#[track_caller]
fn table_hold<R>(f: impl FnOnce(&mut Table) -> R) -> R {
    crate::sync::irq::with(|cs| {
        let (outer, class) = table_lock_take();
        let out = table_mut(cs, f);
        // Waking is the **outermost** borrow's business: a nested one belongs
        // to a caller that will do it, and doing it here too would send the
        // same interrupt once per nesting level.
        let woken = if outer {
            table_mut(cs, |table| table.ready_wake_mask())
        } else {
            0
        };
        table_lock_release(outer, class);
        // After the release, never before: the core being woken needs this
        // lock to pick the very task it is being woken for.
        wake_cores(woken);
        // A page-table edit that asked for a shootdown while it held this lock
        // could not wait for the acks here - the cores that owe them may need
        // this very lock. The outermost release is the first point where
        // waiting is safe.
        if outer {
            crate::hal::kernel::settle_deferred_tlb_shootdowns();
        }
        out
    })
}

/// Tell every core in `mask` but this one to come and look at the ready queue.
///
/// One door for the three places a borrow of the table ends (`table_hold`,
/// `schedule`, `scheduler_loop`), so a task made ready cannot be left on a
/// queue whose only owner is parked. Deliberately unconditional per target
/// core: a core is skipped only when it is this one. Filtering by "is that core
/// parked" would need a state read that races the very window it is meant to
/// close - a core that has decided to park but not yet executed `wfi` reads as
/// running, and the wake that would have reached it is the one not sent.
///
/// `wfi` and `hlt` both return on a pending interrupt, so an interrupt that
/// arrives in that window is not lost: it is latched and ends the park at once.
fn wake_cores(mask: u64) {
    #[cfg(target_os = "none")]
    {
        let here = (crate::hal::core_index() as usize) % crate::percpu::MAX_CPUS;
        // A mask bit is a per-core slot; the IPI address is a firmware id.
        let mut pending = mask & !(1u64 << here);
        while pending != 0 {
            let slot = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            let _ = crate::hal::kernel::wake_core_slot(slot);
        }
    }
    #[cfg(not(target_os = "none"))]
    let _ = mask;
}

/// Take the machine-wide table lock for this core. **Interrupts must be off**
/// (every caller is inside a `critical_section`): a core that spins here cannot
/// be interrupted, so the holder always makes progress.
///
/// Returns whether this call took it (the outermost on this core) or only
/// deepened a borrow this core already holds.
fn table_lock_take() -> (bool, mpos_spin::ClassGuard) {
    let class = mpos_spin::enter_class(crate::sync::CLASS_TASK_TABLE);
    let me = core_token();
    if TABLE_OWNER.load(Ordering::Acquire) == me {
        return (false, class);
    }
    while TABLE_OWNER
        .compare_exchange_weak(0, me, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    (true, class)
}

/// Release what [`table_lock_take`] took, and only the outermost; the class
/// guard drops with the lock, so a caller that takes a lower class while this
/// one is held is refused before it spins.
fn table_lock_release(outer: bool, class: mpos_spin::ClassGuard) {
    if outer {
        TABLE_OWNER.store(0, Ordering::Release);
    }
    drop(class);
}

/// [`with_table`], named for the boot suite.
///
/// The suite is a child of `sched` but reaches the table through this crate's
/// public surface (that module's own header says why), and it has to *enter* a
/// borrow to prove the depth counter rises inside one. A `pub(crate)` door
/// would do; a named one says at the call site that this is the suite's window
/// into the invariant rather than a general-purpose escape hatch.
///
/// Gated to the test build, because nothing else may have it: an escape hatch
/// that exists in a production kernel is one a production caller can reach for,
/// and the whole point of §6.181's rule is that parking inside a borrow must be
/// unspellable rather than merely discouraged. In a non-test build this function
/// does not exist, so the gate's `dead_code` arm does not see it and no caller
/// can.
#[cfg(feature = "selftest")]
#[allow(private_bounds)] // the table stays crate-private; only the suite gets this window
pub fn with_table_public<R>(f: impl FnOnce(&mut Table) -> R) -> R {
    with_table(f)
}

/// When a task last ran and which one: the answer to "the machine is alive but
/// nothing is progressing", readable from the wire.
static LAST_PROGRESS_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static LAST_RAN_SLOT: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(usize::MAX);
static LAST_BEAT_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// How often the wire gets a heartbeat, and how stale "progress" may get before
/// the line says so.
///
/// The heartbeat exists because a hung boot cannot run `ps`: it says, every five
/// seconds, how long ago the last task switch was and which slot made it. A
/// large age is the stall itself; an age near zero while nothing visible
/// happens names the task that is spinning (`docs/notes/` §7 R.9 - the udev
/// stall's last reading had no idle gap at all, which is exactly the case a
/// single "is anything parked" dump cannot distinguish from progress).
const HEARTBEAT_NS: u64 = 5_000_000_000;

/// One table every [`HEARTBEAT_NS`] from the tick, in interrupt context: the
/// console's own write never parks, which is why this is safe from here where a
/// dump built in the idle loop was not (it printed nothing at all - the reading
/// is in the note).
///
/// The whole slot table and not one line, because the two halves of a hang have
/// to be read together: which slots are *parked* (and where) says what waits,
/// and which slots are switched to says what spins - a single last-ran line
/// named the spinner and could not say that udev's own processes were asleep
/// (`docs/notes/` §7 R.9).
///
/// It is a **build switch** - `Cargo.toml`'s `heartbeat` feature, off in every
/// ordinary build - and that is a statement about what this table is: a
/// twenty-line burst every five seconds is a console nobody can type on, so a
/// build that carries the instrument is a build being used to read a stall, and
/// nothing else. The reason a switch is the honest quieting rather than a
/// smarter condition is in the note: the stall this was written for had an
/// `age` that never left 0-3 ms, so "print only when nothing is progressing"
/// is exactly the state the instrument could not have detected.
fn heartbeat() {
    // Off: this is a `ret` (the guard is a compile-time constant), so an
    // ordinary boot pays nothing for the instrument existing. An early return
    // rather than `#[cfg]`d bodies keeps every static this reads a *reader*,
    // which is what stops a quiet build's dead-code report naming
    // `LAST_BEAT_NS`; measured with rustc (the cfgstr.rs probe) that the
    // optimiser still drops the format string from both a debug and an `-O`
    // binary in this shape, which is what the gate's byte scan of the image
    // reads.
    if !cfg!(feature = "heartbeat") {
        return;
    }
    use core::sync::atomic::Ordering;
    let now = hal::since_boot_nanos();
    let last = LAST_BEAT_NS.load(Ordering::Relaxed);
    if now.saturating_sub(last) < HEARTBEAT_NS {
        return;
    }
    LAST_BEAT_NS.store(now, Ordering::Relaxed);
    // The processors, first, because a hang that has no panic and no fault in
    // it is a hang in a task *or in a core*, and nothing above this line makes
    // that distinction: `age` near zero with a live core means a task is
    // spinning, and an age that grows with a core that stopped answering means
    // the core left the boot without saying why (measurement 2026-12-07: a
    // sweep stopped dead after 244 programs, its last line `RUN`, and the dump
    // had no way to name the core that stopped).
    // The processors first, because a hang in a *core* and a hang in a *task*
    // look identical from the wire, and the line this replaces could not tell
    // them apart (measurement 2026-12-07: a sweep stopped dead after 244
    // programs, its last line `RUN`, with no dump of any kind). The ledgers
    // behind it are `smp`'s and this module may not name that one - the pair
    // `sched <-> smp` is not in the module graph's allowance
    // (`xtask/src/depgraph.rs`) - so a reader elsewhere prints them; this keeps
    // the one reading whose owner *is* `sched`: what each core last entered,
    // which is the shape a stop with no panic needs, because the span record
    // below only moves when a call returns.
    #[cfg(target_os = "none")]
    {
        let mut gates = alloc::string::String::new();
        for core in 0..crate::percpu::MAX_CPUS {
            let Some(age) = crate::sched::latency::gate_age_ms(core) else {
                continue;
            };
            let (task, nr, _) = crate::sched::latency::last_gate(core);
            gates.push_str(&alloc::format!(" {core}: slot {task}/nr {nr}/{age}ms;"));
        }
        crate::hal::kernel::print_line(format_args!("mpos:   last gate per core:{gates}\n"));
    }
    let progress = LAST_PROGRESS_NS.load(Ordering::Relaxed);
    let age = now.saturating_sub(progress) / 1_000_000;
    let running = LAST_RAN_SLOT.load(Ordering::Relaxed);
    let fill = fill_owner()
        .map(|slot| {
            let pid = super::pid::pid_number_of(TaskId(slot)).unwrap_or(0);
            // The facts a reclaim decision rests on, printed beside the owner:
            // the stalled boot's owner slot is absent from the table below while
            // its claim is never freed, so liveness has to be *read*, not
            // inferred (`docs/notes/` §7 R.9).
            alloc::format!(
                "slot {slot}/pid {pid} alive={} exited={}",
                task_alive(TaskId(slot)),
                is_exited_safe(TaskId(slot)),
            )
        })
        .unwrap_or_else(|| "none".into());
    let run = run_owner()
        .map(|slot| {
            let pid = super::pid::pid_number_of(TaskId(slot)).unwrap_or(0);
            alloc::format!("slot {slot}/pid {pid}")
        })
        .unwrap_or_else(|| "none".into());
    crate::hal::kernel::print_line(format_args!(
        "mpos: heartbeat age={age}ms fill-owner={fill} run-owner={run} fill-busy={} run-busy={} blk-busy={} blk-waiter={} blk submits={} retires={} -- live slots:\n",
        EXT4_FILL_BUSY.load(Ordering::Relaxed),
        EXT4_RUN_BUSY.load(Ordering::Relaxed),
        BLK_BUSY.load(Ordering::Relaxed),
        match BLK_WAITER.load(Ordering::Relaxed) {
            slot if slot == usize::MAX => alloc::string::String::from("none"),
            slot => alloc::format!("slot {slot}"),
        },
        BLK_SUBMITS.load(Ordering::Relaxed),
        BLK_RETIRES.load(Ordering::Relaxed)
    ));
    crate::hal::kernel::print_line(format_args!(
        "mpos:   blk max-wait={}us slow={}\n",
        BLK_MAX_WAIT_NS.load(Ordering::Relaxed) / 1_000,
        BLK_SLOW_WAITS.load(Ordering::Relaxed)
    ));
    // The IF=0-stretch record (`sched::latency`): the longest masked stretch
    // the gates have produced, and how many calls outlasted two ticks. This
    // line is also the gate hooks' own wiring check - the count only moves if
    // a gate called the instrument (`docs/notes/` §17).
    let spans = crate::sched::latency::snapshot();
    crate::hal::kernel::print_line(format_args!(
        "mpos:   syscall max={}us slow={} samples={}\n",
        spans.max / 1_000,
        spans.slow,
        spans.samples
    ));
    crate::hal::kernel::print_line(format_args!(
        "mpos:   claim registrations={} handed-back={}\n",
        CLAIM_REGISTRATIONS.load(Ordering::Relaxed),
        CLAIM_WOKEN.load(Ordering::Relaxed)
    ));
    crate::hal::kernel::print_line(format_args!(
        "mpos:   wakes calls={} hits={} misses={} claim-hits={} claim-misses={} fill={}/{}(out={} {}) run={}/{}(out={})\n",
        WAKE_CALLS.load(Ordering::Relaxed),
        WAKE_HITS.load(Ordering::Relaxed),
        WAKE_MISSES.load(Ordering::Relaxed),
        CLAIM_WAKE_HITS.load(Ordering::Relaxed),
        CLAIM_WAKE_MISSES.load(Ordering::Relaxed),
        FILL_BEGINS.load(Ordering::Relaxed),
        FILL_ENDS.load(Ordering::Relaxed),
        FILL_BEGINS.load(Ordering::Relaxed) as i64 - FILL_ENDS.load(Ordering::Relaxed) as i64,
        match FILL_OUT_AT_NS.load(Ordering::Relaxed) {
            0 => alloc::string::String::from("none"),
            at => {
                let age = hal::since_boot_nanos().saturating_sub(at) / 1_000_000;
                let slot = FILL_OUT_SLOT.load(Ordering::Relaxed);
                let nr = FILL_OUT_SYSCALL.load(Ordering::Relaxed);
                alloc::format!("age={age}ms slot={slot} syscall={nr}")
            }
        },
        RUN_BEGINS.load(Ordering::Relaxed),
        RUN_ENDS.load(Ordering::Relaxed),
        RUN_BEGINS.load(Ordering::Relaxed) as i64 - RUN_ENDS.load(Ordering::Relaxed) as i64
    ));
    for slot in 0..MAX_TASKS {
        let state = with_table(|t| {
            t.tasks
                .get(slot)
                .and_then(|task| task.as_ref())
                .map(|task| task.exited)
        });
        let Some(exited) = state else {
            continue;
        };
        // A slot still occupied by an exited task is a zombie awaiting its
        // collect, or a teardown that never finished - invisible to the live
        // table and exactly the shape the boot's last stall hides behind
        // (`docs/notes/` §7 R.9). One line for each, every heartbeat.
        if exited {
            let pid = super::pid::pid_number_of(TaskId(slot)).unwrap_or(0);
            let mut comm = [0u8; 16];
            let mut tail = [0u8; 40];
            let parent = with_table(|t| {
                if let Some(Some(task)) = t.tasks.get(slot) {
                    comm = task.mm.comm_name_bytes();
                    let exe = task.exe.as_bytes();
                    let n = exe.len().min(tail.len());
                    tail[..n].copy_from_slice(&exe[exe.len() - n..]);
                    task.parent
                } else {
                    None
                }
            });
            let comm_end = comm.iter().position(|&b| b == 0).unwrap_or(comm.len());
            let name = if comm_end > 0 {
                core::str::from_utf8(&comm[..comm_end]).unwrap_or("?")
            } else {
                core::str::from_utf8(&tail).unwrap_or("?")
            };
            // The two halves of "how far did its exit get": `released` says
            // whether the teardown pass reached it, and `retired` whether a
            // collectable record exists. Between them they place a stuck exit
            // on one side or the other of the record the parent needs
            // (`docs/notes/` §7 R.9).
            let released = with_table(|t| {
                t.tasks
                    .get(slot)
                    .and_then(|t| t.as_ref())
                    .map(|t| t.released)
                    .unwrap_or(false)
            });
            let fds_left = with_table(|t| {
                t.tasks
                    .get(slot)
                    .and_then(|t| t.as_ref())
                    .map(|t| t.fds.open_files().len())
                    .unwrap_or(0)
            });
            let retired = crate::sync::irq::with(|cs| {
                RETIRED
                    .borrow(cs)
                    .borrow()
                    .iter()
                    .any(|record| record.id.0 == slot)
            });
            crate::hal::kernel::print_line(format_args!(
                "mpos:   gone slot {slot} pid {pid} name={name} parent={} park {} syscall {} released={released} retired={retired} fds={fds_left}\n",
                parent.map(|p| p.0).unwrap_or(usize::MAX),
                park_site(slot),
                last_syscall(slot),
            ));
            continue;
        }
        let pid = super::pid::pid_number_of(TaskId(slot)).unwrap_or(0);
        let park = park_site(slot);
        let nr = last_syscall(slot);
        // The command, copied out under the borrow: a stall that names park
        // sites only can say *where* a task waits, never *which* task - and the
        // post-trigger stall needs the second question answered (`docs/notes/`
        // §7 R.9). `comm` when the task set one, else the tail of its image.
        let mut comm = [0u8; 16];
        let mut tail = [0u8; 40];
        with_table(|t| {
            if let Some(Some(task)) = t.tasks.get(slot) {
                comm = task.mm.comm_name_bytes();
                let exe = task.exe.as_bytes();
                let n = exe.len().min(tail.len());
                tail[..n].copy_from_slice(&exe[exe.len() - n..]);
            }
        });
        let comm_end = comm.iter().position(|&b| b == 0).unwrap_or(comm.len());
        let name = if comm_end > 0 {
            core::str::from_utf8(&comm[..comm_end]).unwrap_or("?")
        } else {
            core::str::from_utf8(&tail).unwrap_or("?")
        };
        crate::hal::kernel::print_line(format_args!(
            "mpos:   slot {slot} pid {pid} name={name} park {park} ({}) syscall {nr} parks={}{}\n",
            crate::sched::wchan::PARK_SITES
                .get(park as usize)
                .copied()
                .unwrap_or("?"),
            parks_of(slot),
            if slot == running { "  <-- running" } else { "" }
        ));
    }
}

/// The scheduler task's body. Every scheduling decision is made here, on a stack
/// that belongs to no task and is therefore never freed underneath itself.
/// Which cores have armed the local-APIC timer that preempts them.
static AP_TIMER_ARMED: [core::sync::atomic::AtomicBool; crate::percpu::MAX_CPUS] =
    [const { core::sync::atomic::AtomicBool::new(false) }; crate::percpu::MAX_CPUS];

/// Give this core a periodic tick of its own, once.
///
/// Called where a core leaves its own scheduler rather than where it idles: a
/// core woken for one spinning task may never take an idle turn before the
/// task runs, and the tick has to be in place before then.
///
/// **Unconditional, and that is the fix.** This used to wait for a boot-time
/// switch (`sched::allow_ap_timers`) that only `steps::smp_preempt_probe`
/// turned on, on the reasoning that "steady-state cores have nothing to
/// preempt" - true while every ordinary task was confined to the boot
/// processor. The placement rule that lets a task run on any core in its mask
/// (Linux's own) ends that premise: measured on the four-core sweep, a task
/// picked up by an application processor ran with no clock over it at all, so
/// it was never preempted, never took the tick that hands a signal over at a
/// trap, and never had its CPU time charged. Five programs said so at once -
/// `t-iret` (`count exhaustion` where the loop should have been cut short by
/// the signal), `t-signal-trap-door` (an interrupted `rip`/`sp` of `0x0`,
/// because no tick ever built the frame), `t-proc-syscall` and `t-rr-interval`
/// (both killed at their 120 s budget) - and the two `nr_running` readers
/// (`t-loadavg`, `t-procstat`) under-counted beside them.
///
/// The `#PF at 0x0` this switch was originally shielding against is closed and
/// was never about the tick: `Table::irq_stack_top_for` keeps an interrupt
/// frame from landing on a scheduler task's still-live trampoline
/// (`docs/notes/` §15.53). A second comparator per core is what
/// `timer::arm_periodic_here` already is - it moves that core's deadline and
/// leaves the machine's tick count to the boot processor.
fn arm_ap_timer_once(slot: usize) {
    if !AP_TIMER_ARMED[slot].swap(true, core::sync::atomic::Ordering::Relaxed) {
        crate::hal::start_periodic_timer(4);
    }
}

/// One bitmask per core: the set of cores a task this core just made runnable
/// is confined to, when that excludes this core. Written by `requeue_current`
/// (under the table lock), drained by `wake_confined_off` at the top of the
/// scheduler loop - after the switch away from the task has saved its context.
static MIGRATE: [core::sync::atomic::AtomicU64; crate::percpu::MAX_CPUS] =
    [const { core::sync::atomic::AtomicU64::new(0) }; crate::percpu::MAX_CPUS];

/// Wake every other core named in this core's pending migrate mask, then clear
/// it. Called only from the scheduler loop's top, where no task is running on
/// this core and every task it abandoned has a saved context - the reason the
/// wake is not done inline in `requeue_current`, where the context is not yet
/// saved and a woken core could restore a half-written one.
fn wake_confined_off(self_slot: usize) {
    #[cfg(target_os = "none")]
    {
        let mask = MIGRATE[self_slot].swap(0, core::sync::atomic::Ordering::AcqRel);
        if mask != 0 {
            let mut pending = mask & !(1u64 << self_slot);
            while pending != 0 {
                let slot = pending.trailing_zeros() as usize;
                pending &= pending - 1;
                let _ = crate::hal::kernel::wake_core_slot(slot);
            }
        }
    }
    #[cfg(not(target_os = "none"))]
    let _ = self_slot;
}

pub(crate) fn scheduler_loop() {
    loop {
        // Reaching the top of the loop means the switch that brought this core
        // here has finished, so any task it abandoned has its context saved. A
        // task an affinity mask confines to another core was left on the ready
        // queue with a hint here; wake the core(s) that may run it so it is not
        // stranded on a queue whose only owner is parked in `idle`.
        wake_confined_off(Table::core_slot());
        // As in `schedule`: the machine-wide lock covers the table work and is
        // released before the stacks change, and the switch stays inside the
        // critical section so no interrupt runs mid-swap.
        let switched = crate::sync::irq::with(|cs| {
            let (outer, class) = table_lock_take();
            // Reaching this loop means the switch that brought this core here
            // has finished: any task it was abandoning has its registers saved.
            table_mut(cs, |table| {
                table.switching_from[Table::core_slot()] = TaskId(usize::MAX)
            });
            let next = table_mut(cs, |table| table.next_turn());
            // The clock's own wakes land here too: `advance` and the two timer
            // checks make sleepers ready under this borrow, and a sleeper whose
            // mask names another core is as stranded as any other.
            let woken = table_mut(cs, |table| table.ready_wake_mask());
            table_lock_release(outer, class);
            wake_cores(woken);
            match next {
                Some((from, to)) => {
                    let _ = mpos_spin::note_switch_held();
                    unsafe { hal::switch_context(from, to) };
                    true
                }
                None => false,
            }
        });

        // Outside the borrow above: dropping a description can wake a task, and
        // waking needs the table this loop just let go of.
        drain_release();

        if switched {
            LAST_PROGRESS_NS.store(
                hal::since_boot_nanos(),
                core::sync::atomic::Ordering::Relaxed,
            );
        } else {
            // Nothing to run. Halt with interrupts on so the next tick wakes us,
            // and let it turn them back off before the table is touched again.
            // The boot processor's clock is the PIT; an application processor
            // re-arms its own local-APIC timer here (a calibration that landed
            // after its first arming is picked up on this idle turn) and halts.
            if Table::core_slot() == 0 {
                wait_for_interrupt();
            } else {
                // A periodic timer re-arms itself, so this arms at most once
                // per core. Unconditional now: a core that takes an ordinary
                // task from the shared queue needs a clock over it, or the task
                // is never preempted and never charged CPU time (the four-core
                // measurement in `arm_ap_timer_once`'s own note).
                arm_ap_timer_once(Table::core_slot());
                hal::idle();
            }
        }
    }
}
