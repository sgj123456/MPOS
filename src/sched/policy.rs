//! Which task runs next.
//!
//! This is the half of the scheduler that has no idea what a register is: a set
//! of ready queues and a sleep queue, driven by a tick count the caller owns.
//! Everything here runs on the host under `cargo test`, which is the only reason
//! the policy is a separate module at all.
//!
//! The rule is strict priority between bands and round-robin within one. Strict
//! priority means a CRITICAL task starves a LOW one; that is deliberate for a
//! kernel whose CRITICAL band is the idle-adjacent bookkeeping and whose LOW
//! band is background work. Once M4 has been on real workloads for a while an
//! aging pass can be added here without touching any assembly.

use alloc::collections::{BinaryHeap, VecDeque};
use alloc::vec::Vec;
use core::cmp::{Ordering, Reverse};

use crate::percpu::MAX_CPUS;

/// The task slots this policy tracks a preferred core for. It is the kernel's
/// `MAX_TASKS` (256); the host tests do not compile the runtime module that
/// owns that name, so the number is here with an assertion at the one call
/// site that knows (`Table::alloc_slot`).
pub(crate) const TRACKED_TASKS: usize = 256;

/// How many priority bands exist. A `Priority` is an index into them, so this
/// number is the whole of the policy's tunable surface.
pub const BANDS: usize = 4;

/// The most strings a user process may be handed, and the most bytes they may
/// take. The syscall layer enforces the same limits on the argv blob it reads
/// from ring 3, so these bounds decide `spawn()`'s error cases too.
///
/// The block lands on the pages a program starts with - 64 KiB - and it may
/// span them, as it does on Linux: a block that has to fit one page is not a
/// budget, it is a cliff. A *program* is not a pathname either - `fish` runs
/// a completion helper with an `awk` script as one argument, several
/// kilobytes of it - and the earlier 3072 refused it with `Name is too long`
/// before the helper ever ran. Linux's own ceiling is megabytes
/// (`ARG_MAX`, a quarter of the stack); this is the same shape at the size of
/// the stack a program actually starts with, with room for the pointer words
/// and auxv the block carries alongside the strings.
pub const ARGV_MAX: usize = 512;
pub const ARGS_BYTES_MAX: usize = 32 * 1024;

const _: () = assert!(BANDS > 0, "a scheduler with no bands cannot queue anything");

/// Identifies a task. The runtime hands these out and they are never reused
/// while a task is alive, so the policy can hold one without holding a lock on
/// the task table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(pub usize);

/// What a file that reports a task's **memory** can answer, in Linux's three
/// cases.
///
/// The two refusals are different errnos and Linux reaches them at different
/// moments, which is why they are one answer here and not two `None`s: a number
/// that names nothing is `ENOENT` from path resolution, while a task that
/// exists but whose address space is gone - a zombie, whose `mm` `exit_mm`
/// released - is `ESRCH` from `mm_access` at the **open** (the z.c probe,
/// Linux 7.2.14: `open("/proc/<zombie>/auxv")` = -1 `errno=3`, the same for
/// `environ`; after the parent reaps, both are -1 `errno=2`).
///
/// It lives here, beside [`TaskId`], because it is a fact about a number and a
/// state rather than about the task table: the host build has no table and
/// still has to answer the two refusals for a test.
#[derive(Debug)]
pub enum TaskMemory {
    /// The bytes the file reports.
    Bytes(alloc::vec::Vec<u8>),
    /// `ESRCH`: the task exists but has no address space left to report.
    NoMemory,
    /// `ENOENT`: no task answers to the number.
    NoTask,
}

/// Which ready queue a task sits in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Priority(u8);

impl Priority {
    pub const LOW: Priority = Priority(0);
    pub const NORMAL: Priority = Priority(1);
    pub const HIGH: Priority = Priority(2);
    pub const CRITICAL: Priority = Priority(3);

    /// Clamped rather than rejected: a priority outside the bands has no queue to
    /// go in, and the alternatives are a panic or silently dropping a task.
    ///
    /// ```
    /// use mpos::sched::policy::{Priority, BANDS};
    ///
    /// assert_eq!(BANDS, 4);
    /// // Inside the bands the number is the band; outside it lands on the top.
    /// assert_eq!(Priority::new(1), Priority::NORMAL);
    /// assert_eq!(Priority::new(3), Priority::CRITICAL);
    /// assert_eq!(Priority::new(9), Priority::CRITICAL);
    /// assert_eq!(Priority::new(9).band(), BANDS - 1);
    /// ```
    pub const fn new(band: u8) -> Priority {
        if band as usize >= BANDS {
            Priority((BANDS - 1) as u8)
        } else {
            Priority(band)
        }
    }

    pub const fn band(self) -> usize {
        self.0 as usize
    }
}

impl Default for Priority {
    fn default() -> Priority {
        Priority::NORMAL
    }
}

/// A queued sleeper.
///
/// The ordering *is* the wake rule, so it is written out rather than derived:
/// the task that wakes first is the smallest, meaning earliest deadline, then
/// highest priority, then lowest id. The heap holds these wrapped in `Reverse`
/// because `BinaryHeap` is a max-heap. The last two rules only matter when
/// deadlines tie, and they exist to make wake order deterministic instead of a
/// function of heap internals.
///
/// A deadline is **nanoseconds since boot**, not ticks. The unit moved in §10.7
/// when the machine gained a wake-up source between ticks: a wait shorter than a
/// tick has to be expressible, and keeping the heap in ticks would have meant
/// every sub-tick deadline rounding to the tick above it. The policy still owns
/// no clock - the caller hands [`Scheduler::advance`] its reading in the same
/// unit.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Sleeper {
    deadline: u64,
    priority: Priority,
    id: TaskId,
    /// Whether this wait ignores signals - Linux's `TASK_UNINTERRUPTIBLE`, the
    /// `D` a block transfer parks in while its buffers are lent to a device
    /// (`docs/notes/` §6.98). It does not change the order of the queue: two
    /// sleepers with the same deadline and priority are still tie-broken by id.
    /// The load average is the only reader, and it asks the queue for it once
    /// every five seconds rather than per tick.
    uninterruptible: bool,
}

impl Ord for Sleeper {
    fn cmp(&self, other: &Self) -> Ordering {
        self.deadline
            .cmp(&other.deadline)
            .then_with(|| other.priority.cmp(&self.priority))
            .then_with(|| self.id.cmp(&other.id))
    }
}

impl PartialOrd for Sleeper {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Ready queues and a sleep queue. Holds no task state, so the runtime can ask
/// it for a decision while the task table is borrowed elsewhere.
pub struct Scheduler {
    /// One band per priority, **per core**: the partition the picker uses.
    /// A task sits in exactly one core's queue; an idle core may steal from
    /// another core's queue rather than scanning every task on the machine.
    ready: [VecDeque<TaskId>; BANDS * MAX_CPUS],
    /// The core whose queue each task belongs to - where it last ran, or the
    /// core its creator named. A wake or an expiring sleep puts the task back
    /// there; a steal changes it when the task next runs.
    preferred: [u8; TRACKED_TASKS],
    /// A task is runnable **once**, across every core's queue. The per-core
    /// partition must not turn one task into two entries when a wake races a
    /// queue push on another core.
    queued: [bool; TRACKED_TASKS],
    sleeping: BinaryHeap<Reverse<Sleeper>>,
    /// The ids this scheduler put on a ready queue since the last
    /// [`drain_recently_ready`](Self::drain_recently_ready).
    ///
    /// A queue entry is not a delivery: a core with nothing to do sits parked
    /// with no timer of its own, so the task is only *reachable* until some
    /// core is told to come and look. The policy owns no cores and cannot ask
    /// whether one is parked, so it records **what** it made runnable and the
    /// runtime answers **who** to wake - once per borrow, from a mask, rather
    /// than at each of the doors that make a task ready.
    ///
    /// Nothing else reads it, and the outermost table borrow empties it, so it
    /// never outlives the wake it describes.
    recently_ready: Vec<TaskId>,
    /// The clock as this scheduler last saw it, updated by [`Scheduler::advance`].
    /// Nanoseconds since boot; the policy never reads a clock itself.
    now: u64,
}

/// Which cores to wake for a task that has just been made ready.
///
/// Not "every core it may run on": the task has one queue, on the core it
/// prefers, and four cores waking for it would have three scan another core's
/// queue (or re-park) for nothing.
/// And not "its home core alone", which is what this was before per-core
/// accounting landed: a task whose home core is busy and whose mask allows
/// another core would sit in the queue while an idle core slept - the imbalance
/// Linux's `select_task_rq` exists to prevent.
///
/// So: the cores it prefers (home, and this one, awake by definition), plus
/// every online core that is **idle** and may run it. A spurious wake costs a
/// look at an empty queue; a missed one costs a core.
///
/// `affinity == u64::MAX` is "never expressed": the set this door may name
/// is whatever `may_run_within` accepts - every online core - narrowed to the
/// idle ones plus the two it would rather use.
#[cfg_attr(
    not(target_os = "none"),
    allow(
        dead_code,
        reason = "the bare-metal picker is its only caller; the host reads it through its tests"
    )
)]
pub(crate) fn wake_mask(
    affinity: u64,
    home_core: u32,
    this_slot: usize,
    online: u64,
    idle: u64,
) -> u64 {
    if affinity != u64::MAX {
        // An expressed mask is honoured exactly, and every core it names is
        // woken: the caller asked for that set, so a busy member is the
        // caller's choice rather than this door's second-guessing.
        return affinity & online;
    }
    // Never expressed: the mask this door may name is the *same* set the
    // picker will accept, asked through the one predicate that decides
    // placement (`may_run_within`) - not the raw online set.  The two answers
    // disagreed while the `home_core` stopgap stood: the wake went to an idle
    // core that then refused the task, while the core that would have taken it
    // was never told.  Deriving both from one door keeps a wake from naming a
    // core that re-parks on arrival.
    let mut may = 0u64;
    for slot in 0..64 {
        if may_run_within(affinity, home_core, slot, online) {
            may |= 1u64 << slot;
        }
    }
    let home = (home_core as usize) % 64;
    let preferred = (1u64 << this_slot) | (1u64 << home);
    let mask = may & (idle | preferred);
    if mask != 0 {
        return mask;
    }
    // Nothing idle and not where it would prefer: still wake the cores it would
    // rather use, because a wake is only a hint and their pickers will find it.
    may & preferred
}

/// May a task with `affinity` run on the core whose per-core slot is `slot`?
///
/// The affinity rule on its own, with the machine's online set passed in, so a
/// host test can state it over four cores the host does not have. `u64::MAX`
/// means "never expressed", and that answer is every online core - Linux's
/// default, landed 2026-12-12 when the fork/COW class behind the disk-root
/// boot's stop was closed (`docs/notes/` §17).
#[cfg_attr(
    not(target_os = "none"),
    allow(
        dead_code,
        reason = "the bare-metal picker is its only caller; the host reads it through its tests"
    )
)]
pub(crate) fn may_run_within(affinity: u64, _home_core: u32, slot: usize, online: u64) -> bool {
    if affinity != u64::MAX {
        return affinity & (1u64 << slot) != 0;
    }
    // Never expressed: every core the machine brought up, which is Linux's
    // answer. The rule landed 2026-12-12 once the fork/COW class it was waiting
    // on was closed: the x86 AP trampoline left CR0.WP clear, so a ring-0 write
    // to a copy-on-write leaf on an application processor landed in the frame
    // the parent still maps (`t-clone`'s CLONE_CHILD_SETTID; `docs/notes/` §17).
    online & (1u64 << slot) != 0
}

/// Which core has to give a task up when its mask stops naming that core?
///
/// Linux's `set_cpus_allowed_ptr` migrates a task that is no longer allowed
/// where it stands; it does not kick every CPU the new mask names. Making the
/// same distinction here is what keeps a mask change from being an interrupt
/// storm, and it is the only case in which a core has to be poked at all: a
/// queued task is moved to the queue of a core the new mask names when the mask
/// changes, and any permitted core can take it from there.
#[cfg_attr(
    not(target_os = "none"),
    allow(
        dead_code,
        reason = "its only caller runs on a machine with more than one core"
    )
)]
pub(crate) fn displaced_by(
    affinity: u64,
    home_core: u32,
    runner: Option<usize>,
    online: u64,
) -> Option<usize> {
    let slot = runner?;
    if may_run_within(affinity, home_core, slot, online) {
        None
    } else {
        Some(slot)
    }
}

impl Scheduler {
    /// Const so the runtime can put one in a `static`. Neither queue allocates
    /// until it is used.
    pub const fn new() -> Scheduler {
        Scheduler {
            ready: [const { VecDeque::new() }; BANDS * MAX_CPUS],
            preferred: [0; TRACKED_TASKS],
            queued: [false; TRACKED_TASKS],
            sleeping: BinaryHeap::new(),
            recently_ready: Vec::new(),
            now: 0,
        }
    }

    pub fn now(&self) -> u64 {
        self.now
    }

    pub fn ready_count(&self) -> usize {
        self.ready.iter().map(VecDeque::len).sum()
    }

    /// How many ready tasks sit in `core`'s queue.
    pub fn ready_on(&self, core: usize) -> usize {
        let start = (core % MAX_CPUS) * BANDS;
        self.ready[start..start + BANDS]
            .iter()
            .map(VecDeque::len)
            .sum()
    }

    pub fn sleeping_count(&self) -> usize {
        self.sleeping.len()
    }

    /// True when some task could run this instant. The runtime halts when this
    /// is false and waits for the next tick to make it true again.
    pub fn has_ready(&self) -> bool {
        self.ready_count() > 0
    }

    /// True when there is nothing to run now and nothing the clock will bring
    /// back later. Distinct from [`has_ready`](Self::has_ready): a task asleep
    /// until tick 1000 leaves the scheduler empty of ready work but not empty.
    pub fn is_empty(&self) -> bool {
        self.ready_count() == 0 && self.sleeping.is_empty()
    }

    /// Whether `id` is waiting on something rather than able to run - the
    /// difference `ps` spells `S` and `R`.
    ///
    /// Asked from outside the task table, by `/proc/<pid>/stat`: a process
    /// blocked in a read or a `wait` is asleep in *this* queue, and there is no
    /// other record of it. A task in neither queue has been picked and is the
    /// one running, which is as close to `R` as a single CPU gets.
    pub fn is_sleeping(&self, id: TaskId) -> bool {
        self.sleeping
            .iter()
            .any(|Reverse(sleeper)| sleeper.id == id)
    }

    /// Whether `id` sits in a ready band - the third state beside running and
    /// asleep, for the stall's task-table dump. A task in neither queue is the
    /// one a core is running, which a reader finds from `currents` instead.
    pub fn is_ready(&self, id: TaskId) -> bool {
        id.0 < TRACKED_TASKS && self.queued[id.0]
    }

    /// The deadline of `id`'s sleep entry, if it has one: what separates
    /// "asleep until an instant the clock will serve" from "asleep until
    /// somebody wakes me" (`u64::MAX`). A deadline already past while the task
    /// is still queued is a wake the tick has not served - the reading a stall's
    /// dump needs.
    pub fn sleeping_deadline(&self, id: TaskId) -> Option<u64> {
        self.sleeping
            .iter()
            .find(|Reverse(sleeper)| sleeper.id == id)
            .map(|Reverse(sleeper)| sleeper.deadline)
    }

    /// The task to run next, removed from **any** core's queue.
    ///
    /// The aggregate door: tests and readers that ask "what would run" use it,
    /// and it keeps the band-major order of the old single queue. A core asks
    /// [`pick_on`](Self::pick_on), then [`steal_matching`](Self::steal_matching).
    /// Popping from the front and [`push_ready`](Self::push_ready) appending to
    /// the back is all the round-robin there is: a task that yields goes to the
    /// end of its own band and does not run again until everything ahead of it
    /// has had a turn.
    pub fn pick(&mut self) -> Option<TaskId> {
        for band in (0..BANDS).rev() {
            for core in 0..MAX_CPUS {
                if let Some(id) = self.ready[core * BANDS + band].pop_front() {
                    self.clear_queued(id);
                    return Some(id);
                }
            }
        }
        None
    }

    /// The next task in `core`'s own queue, highest band first.
    pub fn pick_on(&mut self, core: usize) -> Option<TaskId> {
        let core = core % MAX_CPUS;
        for band in (0..BANDS).rev() {
            if let Some(id) = self.ready[core * BANDS + band].pop_front() {
                self.clear_queued(id);
                return Some(id);
            }
        }
        None
    }

    /// Pick the highest-band ready task `allowed` accepts, leaving every
    /// entry it rejects where it is.
    ///
    /// A core that may run only part of the machine's work asks this instead
    /// of [`pick`](Self::pick): the aggregate pops the front of the highest
    /// non-empty band on any core, which for such a core can be a task it must
    /// not take. The bands are searched in the same order `pick` uses.
    pub fn pick_matching(&mut self, mut allowed: impl FnMut(TaskId) -> bool) -> Option<TaskId> {
        for band in (0..BANDS).rev() {
            for core in 0..MAX_CPUS {
                if let Some(at) = self.ready[core * BANDS + band]
                    .iter()
                    .position(|&id| allowed(id))
                {
                    let id = self.ready[core * BANDS + band]
                        .remove(at)
                        .expect("positioned");
                    self.clear_queued(id);
                    return Some(id);
                }
            }
        }
        None
    }

    /// [`pick_matching`](Self::pick_matching) limited to `core`'s own queue.
    pub fn pick_matching_on(
        &mut self,
        core: usize,
        mut allowed: impl FnMut(TaskId) -> bool,
    ) -> Option<TaskId> {
        let core = core % MAX_CPUS;
        for band in (0..BANDS).rev() {
            if let Some(at) = self.ready[core * BANDS + band]
                .iter()
                .position(|&id| allowed(id))
            {
                let id = self.ready[core * BANDS + band]
                    .remove(at)
                    .expect("positioned");
                self.clear_queued(id);
                return Some(id);
            }
        }
        None
    }

    /// Take a task from another core's queue - the balancer's half.
    ///
    /// Only the highest band across every donor, and only what `allowed`
    /// accepts: the caller is an idle core, so it takes work it may run and
    /// leaves each donor's queue in order for the rest.
    pub fn steal_matching(
        &mut self,
        core: usize,
        mut allowed: impl FnMut(TaskId) -> bool,
    ) -> Option<TaskId> {
        for band in (0..BANDS).rev() {
            for offset in 1..MAX_CPUS {
                let donor = (core + offset) % MAX_CPUS;
                if let Some(at) = self.ready[donor * BANDS + band]
                    .iter()
                    .position(|&id| allowed(id))
                {
                    let id = self.ready[donor * BANDS + band]
                        .remove(at)
                        .expect("positioned");
                    self.clear_queued(id);
                    return Some(id);
                }
            }
        }
        None
    }

    /// Would [`pick_matching`](Self::pick_matching) find anything, without
    /// taking it?
    ///
    /// A core that finds nothing of its own asks this before it goes looking in
    /// another core's queue: the question is what makes "steal" a second pass
    /// rather than a second predicate, so a core never takes work unless it has
    /// nothing of its own to run first.
    pub fn has_matching(&self, mut allowed: impl FnMut(TaskId) -> bool) -> bool {
        (0..BANDS).rev().any(|band| {
            (0..MAX_CPUS).any(|core| {
                self.ready[core * BANDS + band]
                    .iter()
                    .any(|&id| allowed(id))
            })
        })
    }

    /// Would [`pick_matching_on`](Self::pick_matching_on) find anything in
    /// `core`'s queue, without taking it?
    pub fn has_matching_on(&self, core: usize, mut allowed: impl FnMut(TaskId) -> bool) -> bool {
        let core = core % MAX_CPUS;
        (0..BANDS).rev().any(|band| {
            self.ready[core * BANDS + band]
                .iter()
                .any(|&id| allowed(id))
        })
    }

    /// Put a task at the back of its band on the core it prefers, and record
    /// that some core has to be told about it.
    pub fn push_ready(&mut self, id: TaskId, priority: Priority) {
        self.push_ready_on(self.preferred_of(id), id, priority);
    }

    /// [`push_ready`](Self::push_ready) into a named core's queue - the door a
    /// creator uses for a task it just decided the home of.
    pub fn push_ready_on(&mut self, core: usize, id: TaskId, priority: Priority) {
        self.push_ready_deferred_on(core, id, priority);
        self.recently_ready.push(id);
    }

    /// Record where `id` last ran (or where its creator placed it), which is
    /// the queue a later wake or expiring sleep returns it to.
    pub fn note_core(&mut self, id: TaskId, core: usize) {
        if id.0 < TRACKED_TASKS {
            self.preferred[id.0] = (core % MAX_CPUS) as u8;
        }
    }

    fn preferred_of(&self, id: TaskId) -> usize {
        if id.0 < TRACKED_TASKS {
            usize::from(self.preferred[id.0]) % MAX_CPUS
        } else {
            0
        }
    }

    fn clear_queued(&mut self, id: TaskId) {
        if id.0 < TRACKED_TASKS {
            self.queued[id.0] = false;
        }
    }

    /// [`push_ready`](Self::push_ready) with no wake-up recorded.
    ///
    /// One door needs this and only one: a task that yields puts **itself**
    /// back on the queue, and its registers are still in the live frame until
    /// the switch away from it has run. Waking the core that may run it from
    /// here would let that core restore a half-written context, so the fact is
    /// handed over instead as the `MIGRATE` hint the scheduler loop drains once
    /// the switch has completed (`Table::requeue_current`).
    pub fn push_ready_deferred(&mut self, id: TaskId, priority: Priority) {
        self.push_ready_deferred_on(self.preferred_of(id), id, priority);
    }

    /// [`push_ready_deferred`](Self::push_ready_deferred) into a named core's
    /// queue.
    pub fn push_ready_deferred_on(&mut self, core: usize, id: TaskId, priority: Priority) {
        // A task is runnable **once**, across every core's queue. The partition
        // must not turn one task into two entries when a wake races a push on
        // another core: two entries run the task twice per rotation with no
        // other turn in between, which is the alternating case's `[0, 0, 1, 1,
        // …]` pair pattern. The stop-park path can leave a ready entry beside a
        // sleep entry on purpose (`leave_ready` documents that state), so a
        // wake of such a task must not add a second: measured 2026-12-12, a
        // user task was pushed by `Scheduler::wake` while already queued, and
        // the duplicate ran it again (`docs/notes/` §17-smp-deferral).
        if id.0 < TRACKED_TASKS {
            if self.queued[id.0] {
                return;
            }
            self.queued[id.0] = true;
        } else if (0..MAX_CPUS).any(|core| self.ready[core * BANDS + priority.band()].contains(&id))
        {
            return;
        }
        self.ready[(core % MAX_CPUS) * BANDS + priority.band()].push_back(id);
    }

    /// Hand every id made ready since the last call to `f`, and forget them.
    ///
    /// The buffer is drained rather than taken so its allocation survives the
    /// pass: this runs inside the task table's own borrow, on the path every
    /// syscall takes.
    pub fn drain_recently_ready(&mut self, mut f: impl FnMut(TaskId)) {
        for id in self.recently_ready.drain(..) {
            f(id);
        }
    }

    /// Take a task out of every queue - ready and sleeping. It will never run
    /// again: this is how a group exit disposes of its siblings, whose slots
    /// the release pass frees while their contexts sit unreached. A task left
    /// queued after its slot went away is a pid the picker would dereference
    /// into nothing.
    pub fn retire(&mut self, id: TaskId) {
        for band in self.ready.iter_mut() {
            band.retain(|queued| *queued != id);
        }
        self.clear_queued(id);
        let mut rebuilt = BinaryHeap::new();
        while let Some(Reverse(sleeper)) = self.sleeping.pop() {
            if sleeper.id != id {
                rebuilt.push(Reverse(sleeper));
            }
        }
        self.sleeping = rebuilt;
    }

    /// Queue a task to wake after `nanos` more nanoseconds of clock.
    ///
    /// A wait of 0 is not "wake immediately": the task still has to wait for the
    /// next [`advance`](Self::advance), which is what makes a sleep a scheduling
    /// point rather than a no-op.
    pub fn sleep(&mut self, id: TaskId, priority: Priority, nanos: u64) {
        self.push_sleeper(id, priority, nanos, false);
    }

    /// Sleep that a signal may not end - Linux's `TASK_UNINTERRUPTIBLE`.
    ///
    /// The caller is the one that must keep signals pending and act on them
    /// after its in-flight operation retires (`block_until_uninterruptible`'s
    /// header says why a transfer cannot unwind); this function only records
    /// the state, so that the load average can count it the way Linux's
    /// `nr_uninterruptible` does. Measured on the host
    /// (the p.c probe): the three averages include a task that is
    /// in `D`, and a kernel that counted only `R` would report less load than
    /// Linux while a disk was busy.
    pub fn sleep_uninterruptible(&mut self, id: TaskId, priority: Priority, nanos: u64) {
        self.push_sleeper(id, priority, nanos, true);
    }

    fn push_sleeper(&mut self, id: TaskId, priority: Priority, nanos: u64, uninterruptible: bool) {
        // One sleep entry per task, the same invariant the ready queue keeps:
        // `advance` and `wake` pop one entry and push the task ready, so a
        // second entry makes one wake fire twice - and, with the ready queue's
        // own set rule, an entry that waits for a wake that already happened.
        if self.sleeping.iter().any(|sleeper| sleeper.0.id == id) {
            let mut kept = BinaryHeap::new();
            while let Some(Reverse(sleeper)) = self.sleeping.pop() {
                if sleeper.id != id {
                    kept.push(Reverse(sleeper));
                }
            }
            self.sleeping = kept;
        }
        self.sleeping.push(Reverse(Sleeper {
            // Saturating so u64::MAX is "until someone wakes me": a plain add
            // would wrap the deadline into the past.
            deadline: self.now.saturating_add(nanos),
            priority,
            id,
            uninterruptible,
        }));
    }

    /// How many sleepers are in an uninterruptible wait right now.
    ///
    /// Walked rather than counted on every park: the queue is short (one entry
    /// per task at most) and this is asked once per five seconds by the tick
    /// that takes the load-average sample, so the walk costs two comparisons
    /// per sleeping task per five seconds and buys a counter that cannot drift.
    pub fn uninterruptible_count(&self) -> usize {
        self.sleeping
            .iter()
            .filter(|sleeper| sleeper.0.uninterruptible)
            .count()
    }

    /// How many uninterruptible sleepers the predicate accepts.
    ///
    /// The runtime asks "does this core own one?" from the task table (a
    /// waiter's `home_core` is the core whose idle time Linux charges to
    /// `iowait`); the policy stays free of task fields, so the predicate is the
    /// seam. Called once per tick from the tick handler, so it walks the sleep
    /// heap and nothing else.
    pub fn uninterruptible_matching(&self, mut f: impl FnMut(TaskId) -> bool) -> usize {
        self.sleeping
            .iter()
            .filter(|sleeper| sleeper.0.uninterruptible && f(sleeper.0.id))
            .count()
    }

    /// Take a task out of the ready queues without touching its sleep entry.
    ///
    /// A park is the one place a task blocks on a *record* rather than a
    /// condition: it must not come back until somebody clears the record, so it
    /// cannot be left looking runnable. The ordinary [`sleep`](Self::sleep) is
    /// not enough on its own, because a task can be in both queues at once - a
    /// `kill` that queues a stop signal wakes its target out of `nanosleep`
    /// first, and the stop itself is then delivered at that task's own syscall
    /// exit, by which time the target is in the ready queue again. Sleeping
    /// while still runnable lets the picker take the ready entry, the park
    /// returns immediately, and a process the user suspended runs on with its
    /// stop still recorded. Measured on the gate's own aarch64 lane as
    /// `a detach leaves a stop the user asked for alone (state "", collected
    /// true)` (`docs/notes/` §6.88).
    pub fn leave_ready(&mut self, id: TaskId) {
        for band in self.ready.iter_mut() {
            band.retain(|queued| *queued != id);
        }
        self.clear_queued(id);
    }

    /// The earliest deadline in the sleep queue, in the clock's own unit.
    ///
    /// The runtime asks for this after every turn to decide whether to arm the
    /// machine's one-shot wake-up: a deadline inside the coming tick is one the
    /// periodic clock cannot serve on time (`docs/notes/` §10.7).
    pub fn next_deadline(&self) -> Option<u64> {
        self.sleeping
            .peek()
            .map(|Reverse(sleeper)| sleeper.deadline)
    }

    /// Pull a task out of the sleep queue and make it ready now.
    ///
    /// Returns whether it was asleep. Every other answer is a no-op by design:
    /// a running or ready task will look at its condition again on its own, and
    /// a task that has exited is gone. This is the "you have a message" half of
    /// blocking I/O - the condition's owner calls it after making the condition
    /// true, and a lost wake would mean a lost update in the caller's own state.
    pub fn wake(&mut self, id: TaskId) -> bool {
        // BinaryHeap cannot remove an arbitrary element, so rebuild around it.
        // The sleep queue holds at most one entry per task and stays small.
        let mut woken = None;
        let mut rebuilt = BinaryHeap::new();
        while let Some(Reverse(sleeper)) = self.sleeping.pop() {
            if woken.is_none() && sleeper.id == id {
                woken = Some(sleeper);
            } else {
                rebuilt.push(Reverse(sleeper));
            }
        }
        self.sleeping = rebuilt;
        match woken {
            Some(sleeper) => {
                self.push_ready(id, sleeper.priority);
                true
            }
            None => false,
        }
    }

    /// Whether `id` is in an uninterruptible sleep right now.
    pub fn sleeper_uninterruptible(&self, id: TaskId) -> bool {
        self.sleeping
            .iter()
            .any(|Reverse(sleeper)| sleeper.id == id && sleeper.uninterruptible)
    }

    /// Move the clock to `now` and re-queue everything whose deadline has passed,
    /// each on the preferred core recorded for it.
    /// Returns how many tasks woke, so the runtime can tell whether the tick
    /// changed the set of runnable tasks at all. `now` is in the same unit as a
    /// sleeper's deadline - nanoseconds since boot.
    pub fn advance(&mut self, now: u64) -> usize {
        self.advance_with(now, |_, _| {})
    }

    /// [`advance`](Self::advance), reporting each woken task and whether its
    /// sleep was uninterruptible.
    ///
    /// The runtime charges the tick that ends such a park to `iowait`: the
    /// sleeper is already out of the heap when the tick looks, but the interval
    /// the core spent idle was the waiter's. The seam is a callback for the
    /// same reason [`uninterruptible_matching`](Self::uninterruptible_matching)'s
    /// is: the policy does not know a task's `home_core`.
    pub fn advance_with(&mut self, now: u64, mut woke: impl FnMut(TaskId, bool)) -> usize {
        debug_assert!(
            now >= self.now,
            "the clock went backwards from {} to {now}",
            self.now
        );
        self.now = now;

        let mut woken = 0;
        while self
            .sleeping
            .peek()
            .is_some_and(|Reverse(next)| next.deadline <= now)
        {
            let Reverse(sleeper) = self.sleeping.pop().expect("peeked");
            self.push_ready(sleeper.id, sleeper.priority);
            woke(sleeper.id, sleeper.uninterruptible);
            woken += 1;
        }
        woken
    }
}

impl Default for Scheduler {
    fn default() -> Scheduler {
        Scheduler::new()
    }
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    fn task(n: usize) -> TaskId {
        TaskId(n)
    }

    /// The load average's `active` counts a `D`-state sleeper and nothing else
    /// does: an ordinary sleep is `S`, and `ps` distinguishes them. Measured on
    /// the host (the p.c probe): the three averages include tasks
    /// in an uninterruptible wait, so the queue must be able to name them.
    #[test]
    fn an_uninterruptible_sleeper_is_counted_apart_from_an_interruptible_one() {
        let mut sched = Scheduler::new();
        sched.sleep(task(1), Priority::NORMAL, 100);
        sched.sleep_uninterruptible(task(2), Priority::NORMAL, u64::MAX);
        sched.sleep_uninterruptible(task(3), Priority::LOW, 100);

        assert_eq!(sched.sleeping_count(), 3);
        assert_eq!(sched.uninterruptible_count(), 2);

        // A wake takes the task out of the queue, and the count follows it.
        assert!(sched.wake(task(2)));
        assert_eq!(sched.uninterruptible_count(), 1);

        // The clock expiring the last one is the other way out.
        sched.advance(100);
        assert_eq!(sched.sleeping_count(), 0);
        assert_eq!(sched.uninterruptible_count(), 0);
    }

    /// The clock's wake says which sleepers were uninterruptible, so the
    /// runtime can charge the tick that ended their park to `iowait` even
    /// though the heap no longer holds them.
    #[test]
    fn advance_reports_the_uninterruptible_wakes_it_ends() {
        let mut sched = Scheduler::new();
        sched.sleep(task(1), Priority::NORMAL, 10);
        sched.sleep_uninterruptible(task(2), Priority::NORMAL, 10);
        sched.sleep_uninterruptible(task(3), Priority::LOW, 20);
        let mut woke = Vec::new();
        assert_eq!(
            sched.advance_with(10, |id, uninterruptible| {
                woke.push((id.0, uninterruptible));
            }),
            2
        );
        woke.sort();
        assert_eq!(woke, vec![(1, false), (2, true)]);
        assert!(!sched.sleeper_uninterruptible(task(1)));
        assert!(sched.sleeper_uninterruptible(task(3)));
    }

    /// The three states a stall's dump asks about - ready, asleep (with the
    /// deadline), and the one a core is running - are answered from the queue
    /// itself, not from a copy that could disagree with it.
    #[test]
    fn the_state_readers_find_what_the_queues_hold() {
        let mut sched = Scheduler::new();
        let (ready, asleep, waking) = (task(1), task(2), task(3));
        sched.push_ready(ready, Priority::NORMAL);
        sched.sleep(asleep, Priority::NORMAL, 100);
        sched.sleep(waking, Priority::NORMAL, 200);

        assert!(sched.is_ready(ready));
        assert!(!sched.is_ready(asleep));
        assert!(sched.is_sleeping(asleep));
        assert_eq!(sched.sleeping_deadline(asleep), Some(100));
        assert_eq!(sched.sleeping_deadline(ready), None);
        // A deadline that has come and gone is still readable while the entry
        // is queued: a reader must be able to see the tick missed it.
        sched.advance(150);
        assert!(!sched.is_sleeping(asleep));
        assert!(sched.is_ready(asleep));
        assert_eq!(sched.sleeping_deadline(asleep), None);
        assert_eq!(sched.sleeping_deadline(waking), Some(200));
    }

    #[test]
    fn round_robin_cycles_within_a_band() {
        let (a, b, c) = (task(0), task(1), task(2));
        let mut sched = Scheduler::new();
        for id in [a, b, c] {
            sched.push_ready(id, Priority::NORMAL);
        }

        // `pick` only pops; re-queueing a task that gave up the CPU is the
        // runtime's job, so do it here to model a task yielding seven times.
        let mut order = Vec::new();
        for _ in 0..7 {
            let id = sched.pick().expect("queue ran dry");
            sched.push_ready(id, Priority::NORMAL);
            order.push(id);
        }
        assert_eq!(order, vec![a, b, c, a, b, c, a]);
    }

    #[test]
    fn asking_whether_work_is_queued_leaves_the_queue_alone() {
        let mut s = Scheduler::new();
        s.push_ready(task(1), Priority::NORMAL);
        s.push_ready(task(2), Priority::NORMAL);
        assert!(s.has_matching(|id| id == task(2)));
        assert!(!s.has_matching(|id| id == task(3)));
        // Both are still where they were, in the order they were pushed.
        assert_eq!(s.pick(), Some(task(1)));
        assert_eq!(s.pick(), Some(task(2)));
        assert_eq!(s.pick(), None);
    }

    /// A task is runnable **once**. Two entries run it twice per rotation with
    /// no other turn in between - measured on a six-lane x86_64 sweep as
    /// `[0, 0, 1, 1, …]`, and as a user task the wake door pushed while it was
    /// already queued (`docs/notes/` §17-smp-deferral).
    #[test]
    fn a_task_is_queued_once() {
        let (a, b) = (task(0), task(1));
        let mut sched = Scheduler::new();
        sched.push_ready(a, Priority::NORMAL);
        // The second push is the shape a wake over an already-ready task makes.
        sched.push_ready(a, Priority::NORMAL);
        sched.push_ready(b, Priority::NORMAL);
        assert_eq!(sched.pick(), Some(a));
        assert_eq!(sched.pick(), Some(b));
        assert_eq!(sched.pick(), None, "a second turn for {a:?} was queued");
    }

    /// A task sleeps **once**. `advance` and `wake` pop one entry and push the
    /// task ready, so a second entry for one task is a second wake - and, with
    /// the ready queue's set rule, an entry nobody can consume.
    #[test]
    fn a_task_sleeps_once() {
        let id = task(3);
        let mut sched = Scheduler::new();
        sched.sleep(id, Priority::NORMAL, 10);
        sched.sleep(id, Priority::NORMAL, 10);
        assert_eq!(sched.advance(10), 1, "one task, one wake");
        assert_eq!(sched.pick(), Some(id));
        assert_eq!(sched.pick(), None, "a second wake entry was queued");
        assert_eq!(sched.sleeping_count(), 0);
    }

    /// The stop-park path leaves a ready entry beside a sleep entry on purpose;
    /// a wake of that task pulls it out of sleep and must not add a second turn.
    #[test]
    fn a_wake_of_a_ready_sleeper_keeps_one_turn() {
        let id = task(4);
        let mut sched = Scheduler::new();
        sched.push_ready(id, Priority::NORMAL);
        sched.sleep(id, Priority::NORMAL, 100);
        assert!(sched.wake(id), "the sleep entry was there to wake");
        let mut seen = Vec::new();
        while let Some(picked) = sched.pick() {
            seen.push(picked);
        }
        assert_eq!(seen, vec![id], "a woken-but-ready task ran twice");
    }

    #[test]
    fn a_higher_band_runs_before_a_lower_one() {
        let (low, critical) = (task(0), task(1));
        let mut sched = Scheduler::new();

        // Queued last but runs first: the bands are drained top down, so arrival
        // order across bands means nothing.
        sched.push_ready(low, Priority::LOW);
        sched.push_ready(critical, Priority::CRITICAL);
        assert_eq!(sched.pick(), Some(critical));

        // And it keeps running first, which is the starvation this policy accepts.
        for _ in 0..3 {
            sched.push_ready(critical, Priority::CRITICAL);
            assert_eq!(sched.pick(), Some(critical));
        }
        assert_eq!(sched.pick(), Some(low));
    }

    #[test]
    fn a_task_wakes_on_the_tick_it_asked_for() {
        let id = task(7);
        let mut sched = Scheduler::new();
        sched.advance(10);
        sched.sleep(id, Priority::NORMAL, 5);

        sched.advance(14);
        assert!(!sched.has_ready(), "woke a tick early");
        sched.advance(15);
        assert_eq!(sched.pick(), Some(id));
    }

    #[test]

    /// A wake may only name a core the picker will accept, for both arms.
    ///
    /// Measured as the shape that strands a task: with the `home_core` stopgap
    /// an unexpressed task's wake used the online set, so an idle core that
    /// `may_run_within` refuses was woken while the home core - the only one
    /// that would take it - was not.  The two doors now answer from one
    /// predicate.
    #[test]
    fn a_wake_names_only_cores_the_picker_accepts() {
        let online = 0b1111u64;
        let idle = 0b1110u64; // every core but this one is parked
        for (affinity, home) in [(u64::MAX, 2u32), (0b0011u64, 2u32)] {
            let mask = wake_mask(affinity, home, 0, online, idle);
            assert_ne!(mask, 0, "a ready task must name some core");
            for slot in 0..64 {
                if mask & (1u64 << slot) != 0 {
                    assert!(
                        may_run_within(affinity, home, slot, online),
                        "woke slot {slot}, which the picker refuses (affinity {affinity:#x})"
                    );
                }
            }
        }
    }

    /// Unexpressed affinity: every online core is a placement, so every idle
    /// one is named beside this core and the task's home.
    #[test]
    fn an_unexpressed_wake_names_every_idle_core() {
        let mask = wake_mask(u64::MAX, 2, 0, 0b1111, 0b1110);
        assert_eq!(mask, 0b1111, "every idle core may run it");
    }

    fn wake_order_follows_deadlines() {
        let (early, middle, late) = (task(0), task(1), task(2));
        let mut sched = Scheduler::new();

        // Queued out of order on purpose: the heap, not insertion, decides.
        sched.sleep(late, Priority::NORMAL, 30);
        sched.sleep(early, Priority::NORMAL, 10);
        sched.sleep(middle, Priority::NORMAL, 20);

        assert_eq!(sched.advance(100), 3);
        let order: Vec<TaskId> = (0..3)
            .map(|_| sched.pick().expect("queue ran dry"))
            .collect();
        assert_eq!(order, vec![early, middle, late]);
    }

    #[test]
    fn a_tie_breaks_on_priority_then_id() {
        let mut sched = Scheduler::new();
        // All three wake on the same tick, so the order they are re-queued in is
        // entirely the tie-break rule.
        sched.sleep(task(5), Priority::LOW, 1);
        sched.sleep(task(3), Priority::LOW, 1);
        sched.sleep(task(9), Priority::HIGH, 1);
        sched.advance(1);

        assert_eq!(sched.pick(), Some(task(9)), "the HIGH task should lead");
        assert_eq!(sched.pick(), Some(task(3)), "then the lower id");
        assert_eq!(sched.pick(), Some(task(5)));
    }

    #[test]
    fn sleeping_zero_ticks_still_waits_for_the_clock() {
        let id = task(1);
        let mut sched = Scheduler::new();
        sched.advance(4);
        sched.sleep(id, Priority::NORMAL, 0);

        assert_eq!(sched.pick(), None, "a zero-tick sleep ran without yielding");
        assert_eq!(sched.advance(5), 1, "the next tick brings it back");
        assert_eq!(sched.pick(), Some(id));
    }

    #[test]
    fn ready_and_empty_answer_different_questions() {
        let mut sched = Scheduler::new();
        assert!(!sched.has_ready());
        assert!(sched.is_empty());

        sched.push_ready(task(0), Priority::NORMAL);
        assert!(sched.has_ready());
        assert!(!sched.is_empty());
        sched.pick();
        assert!(!sched.has_ready(), "a popped task is no longer queued");
        assert!(sched.is_empty());

        sched.sleep(task(1), Priority::NORMAL, 5);
        assert!(!sched.has_ready());
        assert!(
            !sched.is_empty(),
            "sleepers are work the clock will bring back"
        );
        sched.advance(5);
        assert!(sched.has_ready());
        sched.pick();
        assert!(sched.is_empty());
    }

    #[test]
    fn waking_a_sleeper_pulls_it_out_of_the_sleep_queue() {
        let (a, b) = (task(0), task(1));
        let mut sched = Scheduler::new();
        sched.push_ready(b, Priority::NORMAL);
        sched.sleep(a, Priority::NORMAL, 20);

        sched.advance(3);
        assert!(sched.wake(a), "the sleeper was there to wake");
        // Wake appends, so `b` keeps its place ahead of the newly ready task.
        assert_eq!(sched.pick(), Some(b));
        assert_eq!(sched.pick(), Some(a));
        // The deadline entry is gone, so the clock brings nothing back.
        assert_eq!(sched.advance(100), 0);
        // And a ready task has nothing to wake.
        assert!(!sched.wake(a));
    }

    #[test]
    fn a_woken_sleeper_rejoins_its_own_band() {
        let mut sched = Scheduler::new();
        sched.push_ready(task(0), Priority::NORMAL);
        sched.sleep(task(1), Priority::LOW, 10);

        assert!(sched.wake(task(1)));
        assert_eq!(sched.pick(), Some(task(0)), "LOW does not jump NORMAL");
        assert_eq!(sched.pick(), Some(task(1)));
    }

    #[test]
    fn waking_a_task_that_is_not_sleeping_reports_failure() {
        let mut sched = Scheduler::new();
        let a = task(0);
        // Running (picked), ready, and never-added are all already accounted for.
        sched.push_ready(a, Priority::NORMAL);
        assert!(!sched.wake(a));
        assert!(!sched.wake(a));
        let picked = sched.pick();
        assert_eq!(picked, Some(a));
        assert!(!sched.wake(a));
    }

    /// A queue entry is not a delivery. A core with nothing to do parks with no
    /// timer of its own, so the only thing that can bring it back is a wake-up
    /// addressed to it - and the runtime can only send one if it is told *what*
    /// became runnable. Every door that makes a task ready therefore has to
    /// record it here, and a door that forgets is a task nobody ever runs.
    ///
    /// Measured as a hang: a thread pinned to core 1 by `sched_setaffinity` and
    /// woken by a futex on core 0 stayed parked for the rest of the program's
    /// budget (`t-tlb-shared`, `docs/notes/` §6.210).
    #[test]
    fn every_door_that_makes_a_task_ready_reports_it() {
        let (a, b, c) = (task(0), task(1), task(2));
        let mut sched = Scheduler::new();
        let mut told = Vec::new();

        // The three doors that make a task ready: a fresh queue entry, the
        // clock reaching a deadline, and a condition's owner waking a sleeper.
        sched.push_ready(a, Priority::NORMAL);
        sched.sleep(b, Priority::NORMAL, 10);
        sched.advance(10);
        sched.sleep(c, Priority::LOW, u64::MAX);
        assert!(sched.wake(c), "c is parked until woken");

        sched.drain_recently_ready(|id| told.push(id));
        told.sort_by_key(|id| id.0);
        assert_eq!(told, vec![a, b, c], "every new ready id is named once");

        // Drained, not merely read: a second pass has nothing left to send.
        let mut again = Vec::new();
        sched.drain_recently_ready(|id| again.push(id));
        assert!(again.is_empty());

        // The one door that must *not* report is a task requeueing itself: its
        // registers are still live until the switch away from it has run.
        sched.push_ready_deferred(a, Priority::NORMAL);
        let mut none = Vec::new();
        sched.drain_recently_ready(|id| none.push(id));
        assert!(none.is_empty(), "a yield is handed over, not woken");
    }

    #[test]
    fn sleep_saturates_so_u64_max_means_until_woken() {
        let id = task(0);
        let mut sched = Scheduler::new();
        sched.advance(u64::MAX / 2);
        sched.sleep(id, Priority::NORMAL, u64::MAX);
        // The deadline saturated to u64::MAX, so every earlier tick leaves it
        // asleep and a plain add would have wrapped it into the past.
        sched.advance(u64::MAX - 1);
        assert_eq!(sched.pick(), None);
        assert!(sched.wake(id));
        assert_eq!(sched.pick(), Some(id));
    }
}

#[cfg(test)]
mod placement_tests {
    use super::{may_run_within, wake_mask};

    /// A task's wake is a hint that never costs it a core: an idle processor
    /// that may run it is woken even when the task would have preferred its
    /// home core. Before per-core accounting this door named only home and the
    /// waker, so a busy home core left the task queued while a core slept.
    #[test]
    fn an_idle_core_that_may_run_the_task_is_woken() {
        let online = 0b1111;
        // Never expressed: every online core may run it, so an idle core is
        // named beside the waker and the home core instead of being refused.
        assert_eq!(wake_mask(u64::MAX, 0, 0, online, 1 << 2), 0b0101);
        assert_eq!(wake_mask(u64::MAX, 0, 1, online, 0), 0b0011);
        // An expressed mask names every permitted core, idle or not, and
        // idleness does not widen it beyond the mask.
        assert_eq!(wake_mask(0b0110, 0, 1, online, 1 << 2), 0b0110);
        assert_eq!(wake_mask(0b0100, 0, 1, online, 1 << 3), 0b0100);
    }

    /// A task that never called `sched_setaffinity` runs on every online core.
    #[test]
    fn unexpressed_affinity_runs_on_every_online_core() {
        for slot in [0usize, 1, 2, 3] {
            assert!(may_run_within(u64::MAX, 2, slot, 0b1111), "slot {slot}");
        }
        // A core that is not online is not a placement: the answer follows the
        // machine's online set, not the born core.
        assert!(!may_run_within(u64::MAX, 1, 4, 0b1111));
        assert!(!may_run_within(u64::MAX, 1, 1, 0b1101));
        assert!(may_run_within(u64::MAX, 1, 2, 0b1101));
    }

    /// An expressed mask stays the only answer: not widened by the online set,
    /// not overridden by where the task was born.
    #[test]
    fn an_expressed_mask_is_the_only_answer() {
        assert!(!may_run_within(0b0100, 0, 0, 0b1111));
        assert!(may_run_within(0b0100, 0, 2, 0b1111));
        // Not intersected with the online set: Linux keeps a mask bit for a
        // core that is offline, so it is honoured when that core comes up.
        assert!(may_run_within(0b0100, 0, 2, 0b0011));
    }
    #[test]
    fn a_mask_that_drops_the_running_core_displaces_that_core_only() {
        let online = 0b1111;
        // Running on core 0, and 0 leaves the mask: core 0 has to reschedule.
        assert_eq!(super::displaced_by(0b0010, 0, Some(0), online), Some(0));
        // Still named: nobody is displaced, so no core is poked.
        assert_eq!(super::displaced_by(0b0011, 0, Some(0), online), None);
        // Not running anywhere: a queued or sleeping task needs no poke.
        assert_eq!(super::displaced_by(0b0010, 0, None, online), None);
        // Running on a core the machine does not have is not a mask question.
        assert_eq!(super::displaced_by(0b0010, 0, Some(5), online), Some(5));
    }
}

#[cfg(test)]
mod per_core_queue_tests {
    use super::{Priority, Scheduler, TaskId};

    fn task(n: usize) -> TaskId {
        TaskId(n)
    }

    /// A push names a core and lands there; only that core's picker sees it.
    #[test]
    fn a_push_lands_in_the_named_cores_queue() {
        let mut sched = Scheduler::new();
        sched.push_ready_on(1, task(1), Priority::NORMAL);
        assert_eq!(sched.ready_on(0), 0);
        assert_eq!(sched.ready_on(1), 1);
        assert!(sched.is_ready(task(1)));
        assert_eq!(sched.pick_on(0), None);
        assert_eq!(sched.pick_on(1), Some(task(1)));
        assert!(!sched.is_ready(task(1)));
    }

    /// A core with an empty queue takes the front of another core's queue - the
    /// balancer's own question - and the donor keeps the rest in order.
    #[test]
    fn an_idle_core_steals_from_another_cores_queue() {
        let (a, b) = (task(1), task(2));
        let mut sched = Scheduler::new();
        sched.push_ready_on(0, a, Priority::NORMAL);
        sched.push_ready_on(0, b, Priority::NORMAL);

        assert_eq!(sched.steal_matching(1, |_| true), Some(a));
        assert_eq!(sched.ready_on(0), 1);
        assert_eq!(sched.ready_on(1), 0);
        assert_eq!(sched.pick_on(0), Some(b), "the donor keeps its order");
    }

    /// A steal is still bound by the caller's predicate: a task this core may
    /// not run is left for the core that owns it.
    #[test]
    fn a_steal_respects_the_predicate() {
        let (a, b) = (task(1), task(2));
        let mut sched = Scheduler::new();
        sched.push_ready_on(0, a, Priority::NORMAL);
        sched.push_ready_on(0, b, Priority::NORMAL);

        assert_eq!(sched.steal_matching(1, |id| id == b), Some(b));
        assert!(sched.is_ready(a), "the rejected task stayed queued");
        assert_eq!(sched.pick_on(0), Some(a));
    }

    /// The highest band wins across queues, not the first donor visited.
    #[test]
    fn a_steal_takes_the_highest_band_on_the_machine() {
        let (low, critical) = (task(1), task(2));
        let mut sched = Scheduler::new();
        sched.push_ready_on(2, low, Priority::LOW);
        sched.push_ready_on(3, critical, Priority::CRITICAL);
        assert_eq!(sched.steal_matching(0, |_| true), Some(critical));
        assert_eq!(sched.pick_on(2), Some(low));
    }

    /// A wake and an expiring sleep put a task back in the queue of the core
    /// it last ran on.
    #[test]
    fn a_woken_task_returns_to_the_core_it_last_ran_on() {
        let a = task(1);
        let mut sched = Scheduler::new();
        sched.note_core(a, 2);
        sched.sleep(a, Priority::NORMAL, u64::MAX);
        assert!(sched.wake(a));
        assert_eq!(sched.ready_on(2), 1);
        assert_eq!(sched.pick_on(2), Some(a));
    }

    /// One task is runnable once however many cores it may run on: a second
    /// push does not duplicate it into another queue.
    #[test]
    fn a_task_is_queued_once_across_cores() {
        let a = task(1);
        let mut sched = Scheduler::new();
        sched.push_ready_on(0, a, Priority::NORMAL);
        sched.push_ready_on(1, a, Priority::NORMAL);
        assert_eq!(sched.ready_count(), 1);
        assert_eq!(sched.ready_on(0), 1);
        assert_eq!(sched.ready_on(1), 0);
    }

    /// A stop-park's `leave_ready` removes the task from every core's queue,
    /// not only the one it happened to be in.
    #[test]
    fn leave_ready_removes_the_task_from_every_queue() {
        let (a, b) = (task(1), task(2));
        let mut sched = Scheduler::new();
        sched.push_ready_on(0, a, Priority::NORMAL);
        sched.push_ready_on(1, b, Priority::NORMAL);
        sched.leave_ready(a);
        assert!(!sched.is_ready(a));
        assert_eq!(sched.ready_on(0), 0);
        assert_eq!(sched.pick_on(1), Some(b));
    }
}
