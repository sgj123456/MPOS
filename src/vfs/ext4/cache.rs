//! The block cache behind every ext4 read and write.
//!
//! Four-way set-associative with least-recently-used victim selection, over a
//! lazily-allocated slot per way.
//!
//! It was a direct-mapped array of [`CACHE_SLOTS`] slots indexed by
//! `block % CACHE_SLOTS`, and the first fix to it was size: 32 slots (128 KiB)
//! was small enough that an ordinary `ls` re-read the inode table repeatedly, so
//! it grew to 512 (2 MiB) and the hot metadata stayed resident.
//!
//! Size cannot fix what is left, because collision is a separate problem: any
//! two blocks a whole slot-count apart want the same slot, and a working set of
//! four such blocks - four groups' inode tables, say - makes every access evict
//! what the next one wants. Measured, with the counting device in this file's
//! tests: 4096 device reads for 4096 accesses, which is a cache that is not
//! there. Ways are the cure for that, and four of them cost nothing but slots,
//! so each set got four slots instead of one.
//!
//! Capacity is the *other* half, and the 512 sets chosen for directory scans
//! (8 MiB) were too small once a real compiler became the workload: a Rust
//! build keeps `librustc_driver` (39 MiB) and the `cargo` binary (45 MiB) hot
//! at the same time, and a cold ext4 fault costs a device transfer when its
//! block is not retained. Measured in the four-core KVM guest: a clean
//! `cargo r` of hello-world read 361-382 MB from the device and took 2.84 s
//! with 8 MiB; with 256 MiB (16384 sets x 4 ways) it read 92 MB and took
//! 1.66 s, then 12 MB and 1.28 s on the same boot, and a second
//! `rustc --version` fell from 0.21 s and 36 MiB to 0.05 s and no device reads.
//! Slots still take their buffer lazily, so the larger table costs only its
//! empty metadata until blocks are actually cached.
//!
//! Slots are no longer allocated up front: a slot takes its 4 KiB buffer the
//! first time it holds a block. That is what makes [`CACHE_SLOTS`] affordable -
//! a filesystem that touches a few hundred blocks pays for a few hundred, not
//! for all 8 MiB - and it also removes a fixed cost that every mount used to pay
//! whether or not anything was read.
//!
//! **The cache does not hold its borrow across a device call.** A miss is a
//! *claim* now: the caller takes a slot out of eviction's reach, takes the
//! scratch the transfer reads into, releases the cache, parks on the device,
//! and lands the bytes back under a fresh borrow. The shape exists because the
//! device transfer parks its task - a borrow held across it is the
//! `RefCell already borrowed` the first parking transfer died of (measured,
//! 2026-10-25) - and because a second task asking for the same block while the
//! first is in flight must *wait for it* rather than read the device twice:
//! that is a buffer lock, Linux's `BH_Lock`, carried by the slot's own claim
//! state. The two scratch buffers - one fill, one run - are claimed the same
//! way, because they are cache-owned state a second claimant would clobber.
//!
//! Purely a size/latency trade either way: correctness does not depend on any of
//! it, so an undersized cache is slow, not wrong. Every change here is measured
//! by device read count rather than by a clock, which is why the numbers above
//! are stable enough to write down.

use super::*;
use crate::sched::TaskId;

/// Ways per set. Four is the smallest associativity that survives the aliasing
/// pattern the tests pin (three blocks colliding plus the hot one), and the
/// smallest that is worth the bookkeeping.
pub(crate) const CACHE_WAYS: usize = 4;

/// Sets, and so the number of distinct slots a block can be indexed to: 16384
/// sets times four ways is 65536 slots, 256 MiB of blocks at most. The number
/// came from the Rust toolchain's working set (39 MiB driver + 45 MiB cargo)
/// rather than from the directory scan that chose 512; see the module comment
/// for the before/after read counts and times.
#[cfg(not(miri))]
pub(crate) const CACHE_SETS: usize = 16384;

/// Under Miri the interpreter charges for every slot visited, so the same
/// set/way semantics run with fewer sets; the tests derive their aliasing
/// blocks from this constant, so they keep testing the same rules.
#[cfg(miri)]
pub(crate) const CACHE_SETS: usize = 32;

/// Total slots - what the old flat `CACHE_SLOTS` named, and exactly the places
/// a block may live.
pub(crate) const CACHE_SLOTS: usize = CACHE_SETS * CACHE_WAYS;

pub(crate) const NO_BLOCK: u64 = u64::MAX;

/// What a refused run does next: see [`Cache::run_refusal`].
pub(crate) enum RunRefusal {
    /// A way of the span is dirty: write it back and retry.
    Flush,
    /// Nothing of the span is dirty: some way of it is claimed, so wait.
    Wait,
}

/// The most blocks one run fetch may cover, and so the width of the scratch
/// buffer a run needs: 16 × 4 KiB = **64 KiB**, allocated once per mount when a
/// run first asks for it (§10's rule-4 discipline - the caller steers neither the
/// count nor the width, and the buffer is the cache's, not the request's).
///
/// Sixteen is also what the device's own figure usually allows: `src/drivers/ahci.rs`
/// answers `max_transfer` = 128 KiB, so this is the tighter of the two bounds
/// there, while a driver at the default (`PAGE_SIZE`) never reaches it.
pub(crate) const RUN_BLOCKS: usize = 16;

pub(crate) struct Slot {
    block: u64,
    /// The buffer, empty until this slot is first used. A slot that has never
    /// held a block costs nothing but its entry.
    bytes: Vec<u8>,
    /// When this slot's block was last asked for, on the cache's own access
    /// counter. Least-recently-used is then a comparison, not a list.
    stamp: u64,
    /// A claim, not a content state: this slot has been picked for `block` and
    /// its device transfer is in flight; `bytes` holds nothing usable until it
    /// ends. Eviction skips it, so the transfer lands where it was aimed, and
    /// a second task asking for the same block finds the claim and waits
    /// instead of reading the device twice - the buffer lock Linux carries as
    /// `BH_Lock`, in the only form a `RefCell` cache can serve it.
    ///
    /// A **write** claim is the same word for the same reason: from the edit's
    /// first byte until the device has the block, no other task may read the
    /// block (a fill would load the old disk bytes over the edit) or edit it
    /// (two writers' copies could reach the device in the wrong order, and the
    /// older one would put back an entry the newer one removed - measured on
    /// the image as a directory entry naming a freed and reused inode,
    /// `docs/notes/` §3.34). [`Cache::begin_write`] sets it, [`Cache::end_write`]
    /// clears it and wakes the slot's waiters.
    loading: bool,
    /// Bytes the cache holds that the device does not: the block was edited
    /// and not yet written back. A dirty slot is authoritative - a fill must
    /// never load the old disk bytes over it, and an eviction must not reuse
    /// it - so both of those skip it, and the one thing that clears the flag
    /// is a write-back ([`Cache::take_dirty`] then [`Cache::end_flush`]).
    /// Write-back is bounded: [`Cache::dirty_len`] is the watermark the
    /// filesystem flushes at, and a set with no clean way asks for a flush
    /// instead of parking waiting for a claim that will never end.
    dirty: bool,
    /// Tasks parked on this slot's claim, in arrival order. Drained - and
    /// woken outside every lock - by whoever ends the claim. The list's bound
    /// is the task table's own: a task registers once per wait, and the table
    /// is the kernel's bound on tasks.
    waiters: Vec<TaskId>,
}

/// A one-block claim: the slot it will land in and the scratch the transfer
/// reads into. The scratch moves with the claim so the transfer happens with
/// no borrow of the cache anywhere in the caller's frame.
pub(crate) struct FillClaim {
    at: usize,
    offset: u64,
    scratch: Vec<u8>,
}

impl FillClaim {
    /// The way this claim marked `loading` - the cache records it so a claim whose
    /// holder dies can be given back whole.
    pub(crate) fn at(&self) -> usize {
        self.at
    }
}

impl RunClaim {
    /// The ways this claim marked `loading`, for the same give-back.
    pub(crate) fn places(&self) -> &[usize] {
        &self.places[..self.width]
    }
}

/// A run claim: `width` consecutive blocks, the slot each will land in, and
/// the run scratch the one transfer reads into. Every slot of the span is
/// claimed for the transfer's duration, ready ones included - a slot left
/// serving hits could be evicted before the scatter, and the bytes would
/// land on a stranger.
pub(crate) struct RunClaim {
    first: u64,
    width: usize,
    block_size: usize,
    offset: u64,
    /// The slot claimed for each block of the run.
    places: [usize; RUN_BLOCKS],
    scratch: Vec<u8>,
}

const NO_WAY: usize = usize::MAX;

/// Who holds a claim: the slot **and** the generation it had when the claim was
/// taken.
///
/// A `TaskId` is a slot index, and the table hands the first free slot to the
/// next tenant (`Table::alloc_slot`), so a claim recorded against a bare id
/// names *whichever task took that slot after the one that took the claim*. Two
/// failures follow from that, in opposite directions, and both are the class
/// `AGENTS.md` §5 records for pids and pidfds (`docs/notes/` §6.90):
///
/// * the holder died and its slot was reused, so the record reads **alive** - the
///   claim is never given back, every later reader of the block parks for ever,
///   and the transferred bytes land in a way a second claimant now owns;
/// * the holder died and its slot is still empty - the claim *is* given back, to
///   a task that is not the one the record meant.
///
/// Carrying the generation is the fix the tree already worked out once, for a
/// `CLOCK_THREAD_CPUTIME_ID` timer whose creating thread exits (`TimerClock`'s
/// `Thread` arm): the record carries the number it was made with and every read
/// compares.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClaimOwner {
    slot: TaskId,
    generation: u64,
}

impl ClaimOwner {
    /// The owner a claim is recorded against: the slot and the generation it has
    /// now, which together are the **tenant** rather than the number a later
    /// tenant would inherit.
    ///
    /// `generation` is `sched::current_generation`'s answer, `None` only for a
    /// slot index the table does not have - unreachable for a running task, since
    /// the table hands out exactly the indices it can answer for. A zero never
    /// matches the table's starting generation of 1, so a claim with no
    /// generation reads as abandoned at the next door rather than as held for
    /// ever.
    ///
    /// Both the taker and the reader live on the machine (and in the tests, which
    /// drive them directly); the host library build has no scheduler to take a
    /// claim by.
    #[cfg(any(target_os = "none", test))]
    pub(crate) fn of(id: TaskId, generation: Option<u64>) -> ClaimOwner {
        ClaimOwner {
            slot: id,
            generation: generation.unwrap_or(0),
        }
    }

    /// The owner a claim is taken by on a build with no scheduler: one fixed
    /// identity, because there is no second tenant to confuse it with.
    #[cfg(not(target_os = "none"))]
    pub(crate) const PLACEHOLDER: ClaimOwner = ClaimOwner {
        slot: TaskId(0),
        generation: 0,
    };

    /// The slot this owner sits in - what the heartbeat's mirror prints.
    pub(crate) fn slot(&self) -> usize {
        self.slot.0
    }

    /// Whether this owner still holds its claim, given what the task table says
    /// about its slot **now**: the generation the slot has, and whether its
    /// tenant is still running. Both halves are the question, and asking the
    /// slot alone is the bug this struct exists for - a reused slot answers
    /// "alive" for a claim whose task is a corpse.
    ///
    /// Host-compiled and host-tested: the rule is arithmetic over two numbers,
    /// and the host build has no table to break it with, so a test here is the
    /// only place it can be pinned.
    #[cfg(any(target_os = "none", test))]
    pub(crate) fn still_holds(self, generation: u64, alive: bool) -> bool {
        alive && self.generation == generation
    }
}

/// Whether a claim's holder may still give the scratch back. The measured leak is
/// a task that exits inside the transfer arm (`fill-owner=slot 6 ... alive=false
/// exited=true` in the heartbeat, syscall 231 = `exit_group`), so an exited holder
/// cannot be coming back for its claim.
fn holder_alive(owner: Option<ClaimOwner>) -> bool {
    match owner {
        // Unrecorded: the instant between taking a claim and naming itself, or a
        // host test driving the cache directly. Only a *known* dead owner frees.
        None => true,
        Some(owner) => {
            #[cfg(target_os = "none")]
            return match crate::sched::slot_tenant(owner.slot) {
                Some((generation, alive)) => owner.still_holds(generation, alive),
                // The slot holds nobody: the claim's task is gone.
                None => false,
            };
            #[cfg(not(target_os = "none"))]
            {
                let _ = owner;
                true
            }
        }
    }
}

/// Set-associative, write-through block cache: `block % CACHE_SETS` picks a set,
/// a miss takes a claim whose transfer the *caller* makes outside every borrow,
/// and every modification is pushed straight back.
pub(crate) struct Cache {
    slots: Vec<Slot>,
    /// The access counter the `stamp`s are drawn from. Wrapping is fine and
    /// unreachable: it would take 2^64 block accesses to revisit a value.
    clock: u64,
    /// How many slots hold a block the device has not seen: the number the
    /// filesystem's watermark is compared against.
    dirty: usize,
    /// Where a wide run lands before it is scattered into slots, so one device
    /// call can serve a run. Empty until the first run; then
    /// `RUN_BLOCKS * block_size` at most. Claimed by [`Cache::begin_run`]
    /// until its [`Cache::end_run`].
    run: Vec<u8>,
    /// Whether the run scratch is out with a claim.
    run_busy: bool,
    /// The task that took the run scratch and the ways it marked.
    run_owner: Option<ClaimOwner>,
    run_places: [usize; RUN_BLOCKS],
    run_places_len: usize,
    /// Where a single-block fill lands while the device works - claimed like
    /// the run scratch, for the same reason: it is cache-owned state a second
    /// claimant would clobber.
    fill: Vec<u8>,
    fill_busy: bool,
    /// The task that took the fill scratch and the way it marked `loading`.
    fill_owner: Option<ClaimOwner>,
    fill_at: Option<usize>,
    /// The **write** claims open right now, one per (slot, owner). A list
    /// rather than one slot because two tasks may be writing two different
    /// blocks at once - each with its own claim - and the give-back a dead
    /// owner needs is per claim, not per cache. Bounded by the task table,
    /// because a task can hold at most one at a time.
    write_claims: Vec<(usize, ClaimOwner)>,
    /// Tasks a **give-back** released, waiting to be woken.
    ///
    /// Every other end of a claim hands its waiters straight to the caller
    /// that is about to wake them; a give-back (`forget_abandoned`) runs inside
    /// a borrow nobody can wake under, so it parks them here and the caller
    /// drains this with [`Cache::take_released`] after the borrow. A give-back
    /// whose waiters were never woken is a hang: their conditions are already
    /// true, and an asleep task is woken by a hand-back, not by re-reading one
    /// (`docs/notes/03-filesystem.md` §3.40).
    released: Vec<TaskId>,
    /// Tasks parked on a claim they are **not** a slot of: the fill scratch,
    /// the run scratch, or a set whose every way is in flight. Drained - and
    /// woken outside every lock - by whichever claim ends, together with the
    /// slots' own waiters.
    ///
    /// This list exists because its absence was a deadlock, measured: a task
    /// that found the fill scratch out registered nowhere (the slot lists only
    /// cover tasks waiting on *that block*), so when the scratch's owner ended
    /// its fill it woke the slot's waiters and nobody else, and the scratch
    /// waiter slept with no deadline to end it. Two background children that
    /// `exec` a binary off this filesystem at once - each wanting a *different*
    /// block - hung that way, every one of them in state `S` and no transfer in
    /// flight; one child at a time was fine, which is why nothing had caught it
    /// (`docs/notes/` §7 R.9). Waking them all on any claim's end is cheap and
    /// correct: each re-checks its own condition and at most re-parks.
    claim_waiters: Vec<TaskId>,
}

impl Cache {
    pub(crate) fn new() -> Cache {
        Cache {
            slots: (0..CACHE_SLOTS)
                .map(|_| Slot {
                    block: NO_BLOCK,
                    bytes: Vec::new(),
                    stamp: 0,
                    loading: false,
                    dirty: false,
                    waiters: Vec::new(),
                })
                .collect(),
            clock: 0,
            dirty: 0,
            run: Vec::new(),
            run_busy: false,
            run_owner: None,
            run_places: [NO_WAY; RUN_BLOCKS],
            run_places_len: 0,
            released: Vec::new(),
            fill: Vec::new(),
            fill_busy: false,
            fill_owner: None,
            fill_at: None,
            write_claims: Vec::new(),
            claim_waiters: Vec::new(),
        }
    }

    /// The way of `block`'s set that holds it **ready** - a hit. A slot whose
    /// claim is still in flight names the block but holds no bytes yet, and a
    /// hit it is not.
    pub(crate) fn ready(&self, block: u64) -> Option<usize> {
        self.set_of(block)
            .find(|&at| self.slots[at].block == block && !self.slots[at].loading)
    }

    /// The way whose in-flight claim is exactly this block, if any: the slot a
    /// second asker of the same block parks on.
    pub(crate) fn loading(&self, block: u64) -> Option<usize> {
        self.set_of(block)
            .find(|&at| self.slots[at].block == block && self.slots[at].loading)
    }

    /// Whether any way of `block`'s set has a claim in flight - the answer a
    /// claimant gets when its set has no free way at all, and the condition
    /// it then waits on.
    pub(crate) fn set_in_flight(&self, block: u64) -> bool {
        self.set_of(block).any(|at| self.slots[at].loading)
    }

    /// Whether any way of any set in the `width`-block span is in flight -
    /// [`Cache::set_in_flight`] for the span a run asks about.
    ///
    /// A run is refused for **any** of its sets, so this is the only condition
    /// its wait can sleep on. Waiting on the head block's own set instead is a
    /// spin, measured on the machine: the `ensure_run` loop took
    /// `span_blocked_by_dirty` (sixteen sets wide) and `flush_blocking` (the
    /// run's own width) as two different questions, so a dirty way inside the
    /// first and outside the second made the flush claim nothing, and the wait
    /// then asked a set three blocks behind the blocker and returned at once -
    /// a loop with the interrupts off for most of every iteration, which is a
    /// machine that stops printing and burns a core (`docs/notes/`
    /// §3.41: gdb named `take_dirty_blocking` inside `ensure_run` as the pc).
    pub(crate) fn span_in_flight(&self, first: u64, width: usize) -> bool {
        (0..width).any(|i| self.set_in_flight(first + i as u64))
    }

    /// What a door does when [`Cache::begin_run`] refused the span: flush the
    /// blocks that are in the way, or wait for the claims that are.
    ///
    /// One door rather than two questions at the call site, because the two
    /// questions have to be asked about **the same span** and the livelock
    /// §3.41 measured is exactly what happens when they are not: the arm asked
    /// `span_blocked_by_dirty` sixteen blocks wide and `flush_blocking` the
    /// run's own four, so a dirty way inside the first and outside the second
    /// took the flush arm, the flush claimed nothing, and the wait then asked
    /// only the head block's own set - which was idle - and returned at once.
    /// The loop then re-derived into the same two answers with the interrupts
    /// off for most of every turn: a machine that stops printing and burns a
    /// core.
    pub(crate) fn run_refusal(&self, first: u64, width: usize) -> RunRefusal {
        if self.span_blocked_by_dirty(first, width) {
            RunRefusal::Flush
        } else {
            RunRefusal::Wait
        }
    }

    /// Whether the fill scratch is out with a claim.
    pub(crate) fn fill_busy(&self) -> bool {
        self.fill_busy && holder_alive(self.fill_owner)
    }

    /// Whether the run scratch is out with a claim.
    pub(crate) fn run_busy(&self) -> bool {
        self.run_busy && holder_alive(self.run_owner)
    }

    /// Date a hit: without this, "least recently used" would be "first loaded"
    /// and the hot block would lose to a scan.
    pub(crate) fn touch(&mut self, at: usize) {
        self.clock = self.clock.wrapping_add(1);
        self.slots[at].stamp = self.clock;
    }

    /// A ready slot's bytes, for the caller that has just re-checked
    /// [`Cache::ready`] - the copy-out half of a read.
    pub(crate) fn page(&self, at: usize) -> &[u8] {
        &self.slots[at].bytes
    }

    /// A ready slot's bytes, mutable, for the write-back edit: `f` runs on
    /// this under the borrow and the slot is marked dirty afterwards, so the
    /// bytes reach the device in a later flush rather than here (§3.37).
    pub(crate) fn page_mut(&mut self, at: usize) -> &mut [u8] {
        &mut self.slots[at].bytes
    }

    /// Park `me` on the claim at `at`. The caller found the slot through
    /// [`Cache::loading`]; whoever ends the claim drains the list and wakes
    /// it, outside every lock.
    pub(crate) fn wait_on(&mut self, at: usize, me: TaskId) {
        self.slots[at].waiters.push(me);
    }

    /// Record `me` as the fill scratch's holder and the way its claim marked.
    pub(crate) fn own_fill(&mut self, me: ClaimOwner, at: usize) {
        self.fill_owner = Some(me);
        self.fill_at = Some(at);
    }

    /// Record `me` as the run scratch's holder and the ways its claim marked.
    pub(crate) fn own_run(&mut self, me: ClaimOwner, places: &[usize]) {
        self.run_owner = Some(me);
        let n = places.len().min(RUN_BLOCKS);
        self.run_places[..n].copy_from_slice(&places[..n]);
        self.run_places_len = n;
    }

    /// Give back every claim whose holder has gone, in full: the flags, the
    /// owners, the ways the claims marked `loading` - and **the tasks parked on
    /// them**, which is the half whose absence is a hang rather than a slow
    /// recovery.
    ///
    /// A give-back is the same event an `end_*` is, seen from the waiters' side:
    /// the condition each of them sleeps on (`!fill_busy()`, `!loading(block)`,
    /// `!set_in_flight(block)`) becomes true the moment the claim goes back, and
    /// an asleep task is woken by a hand-back, not by re-reading a condition. The
    /// end of every claim drains `claim_waiters` and the claimed slots' own
    /// lists; a give-back that drained neither would take a claim away from
    /// waiters who can never be woken again, because the one task that would have
    /// ended it is dead - and they sleep with no deadline (`sched`'s
    /// uninterruptible park, `u64::MAX`), so the leak lasts the boot
    /// (`docs/notes/03-filesystem.md` §3.40).
    pub(crate) fn forget_abandoned(&mut self) -> bool {
        self.reclaim(&|owner| !holder_alive(Some(owner)))
    }

    /// [`Cache::forget_abandoned`] with the liveness question passed in.
    ///
    /// The host build has no scheduler, so `holder_alive` answers "alive" for
    /// every owner there and the give-back is unreachable - and with it the rule
    /// that a give-back hands its waiters back. Tests drive this door with their
    /// own answer instead, which is the only way that rule can be pinned off the
    /// machine (`a_claim_given_back_hands_its_waiters_back`).
    pub(crate) fn reclaim(&mut self, gone: &dyn Fn(ClaimOwner) -> bool) -> bool {
        let mut gave_back = false;
        let mut released: Vec<TaskId> = Vec::new();
        if self.fill_busy && self.fill_owner.is_some_and(gone) {
            if let Some(at) = self.fill_at.take() {
                self.slots[at].loading = false;
                released.append(&mut self.slots[at].waiters);
            }
            self.fill_busy = false;
            self.fill_owner = None;
            gave_back = true;
        }
        if !self.write_claims.is_empty() {
            let mut i = 0;
            while i < self.write_claims.len() {
                let (at, owner) = self.write_claims[i];
                if gone(owner) {
                    self.slots[at].loading = false;
                    released.append(&mut self.slots[at].waiters);
                    self.write_claims.swap_remove(i);
                    gave_back = true;
                } else {
                    i += 1;
                }
            }
        }
        if self.run_busy && self.run_owner.is_some_and(gone) {
            for i in 0..self.run_places_len {
                let at = self.run_places[i];
                if at != NO_WAY {
                    self.slots[at].loading = false;
                    released.append(&mut self.slots[at].waiters);
                }
            }
            self.run_places_len = 0;
            self.run_busy = false;
            self.run_owner = None;
            gave_back = true;
        }
        if gave_back {
            // The scratch and set waiters go too, and by the same rule the claim
            // ends already follow: every one of them re-checks its own condition
            // and at most re-parks, so draining the whole list is cheap and
            // correct where guessing the released subset is neither.
            released.append(&mut self.claim_waiters);
            self.released.append(&mut released);
        }
        gave_back
    }

    /// The tasks a give-back released, for the caller to wake **outside every
    /// borrow** - the same rule every claim's end follows, because waking takes
    /// the task table.
    ///
    /// Counted here rather than at the give-back, because a hand-back is counted
    /// exactly once: the other drain is a claim's end, which counts the list it
    /// takes. Counting both ends would make the heartbeat's
    /// `registrations`/`handed-back` pair disagree for a reason that is not a
    /// lost wake (`docs/notes/` §7 R.9 reads that pair).
    pub(crate) fn take_released(&mut self) -> Vec<TaskId> {
        let released = core::mem::take(&mut self.released);
        if !released.is_empty() {
            super::note_claim_wake(released.len());
        }
        released
    }

    /// The two scratch flags as the cache holds them right now, for the
    /// heartbeat's mirror. A give-back changes them without any claim ending, so
    /// a mirror written only by the take/end paths would go on printing a claim
    /// that was given back (`docs/notes/` §7 R.9's readings are only worth
    /// anything while these two agree with the cache).
    pub(crate) fn scratch_out(&self) -> (bool, bool) {
        (self.fill_busy, self.run_busy)
    }

    /// The slots the two scratches' holders sit in, for the same mirror.
    pub(crate) fn scratch_owner_slots(&self) -> (Option<usize>, Option<usize>) {
        (
            self.fill_owner.map(|owner| owner.slot()),
            self.run_owner.map(|owner| owner.slot()),
        )
    }

    /// Park `me` on the claims in general - the scratch, or a set with no
    /// free way - as opposed to [`Cache::wait_on`]'s per-slot list. Whoever
    /// ends any claim wakes this list, and the waiter re-checks its own
    /// condition from the top.
    pub(crate) fn wait_for_claim(&mut self, me: TaskId) {
        self.claim_waiters.push(me);
        // Counted at the funnel, not at the call sites: every registration goes
        // through here, and the heartbeat's pair is only meaningful if both
        // halves count the same list (`docs/notes/` §7 R.9).
        super::note_claim_registration();
    }

    /// Claim a miss of one `block`: pick a way no claim uses, mark it, take
    /// the fill scratch out, and hand the whole claim back. `None` answers
    /// "not now" - the set has no free way, or the scratch is out - and the
    /// caller re-derives from the top after waiting on whichever it was.
    pub(crate) fn begin_fill(&mut self, block: u64, block_size: usize) -> Option<FillClaim> {
        self.forget_abandoned();
        if self.fill_busy() {
            return None;
        }
        let base = (block % CACHE_SETS as u64) as usize * CACHE_WAYS;
        let at = self.victim(base)?;
        self.clock = self.clock.wrapping_add(1);
        let slot = &mut self.slots[at];
        if slot.bytes.len() != block_size {
            slot.bytes = vec![0; block_size];
        }
        slot.block = block;
        slot.loading = true;
        if self.fill.len() < block_size {
            self.fill = vec![0; block_size];
        }
        self.fill_busy = true;
        Some(FillClaim {
            at,
            offset: block * block_size as u64,
            scratch: core::mem::take(&mut self.fill),
        })
    }

    /// The claim's transfer is done: land the scratch's bytes in the slot it
    /// was aimed at, end the claim, put the scratch back, and hand back the
    /// tasks parked on the claim - the caller wakes them outside every lock.
    pub(crate) fn end_fill(&mut self, claim: FillClaim) -> Vec<TaskId> {
        // The read came first and the block number is recorded with the bytes:
        // a slot must never name a block it has not actually loaded.
        self.clock = self.clock.wrapping_add(1);
        // Taken before the slot borrow: a scratch/set waiter is woken by the
        // end of *any* claim, and the fill is one.
        let mut woken = core::mem::take(&mut self.released);
        woken.append(&mut core::mem::take(&mut self.claim_waiters));
        super::note_claim_wake(woken.len());
        let slot = &mut self.slots[claim.at];
        debug_assert!(slot.loading, "a fill ended on a slot nobody claimed");
        slot.bytes.copy_from_slice(&claim.scratch);
        slot.loading = false;
        slot.stamp = self.clock;
        self.fill = claim.scratch;
        self.fill_busy = false;
        self.fill_owner = None;
        self.fill_at = None;
        woken.append(&mut slot.waiters);
        woken
    }

    /// [`Cache::end_fill`] for a freshly allocated block whose contents are
    /// zero: the slot lands without any device read. An allocator's block is
    /// logically empty, so the previous owner's bytes are not a base to load;
    /// reading them only to overwrite the whole block is a device round trip
    /// per 4 KiB written.
    pub(crate) fn end_fill_zero(&mut self, mut claim: FillClaim) -> Vec<TaskId> {
        claim.scratch.fill(0);
        self.end_fill(claim)
    }

    /// Claim `at` - a slot this block is **ready** in - for an edit and the
    /// write-through that follows it. `false` when the slot is already claimed
    /// (a fill, a run, or another writer): the caller re-derives and waits,
    /// exactly as [`Cache::begin_fill`]'s refusals are handled.
    ///
    /// The claim is what serialises the read-modify-write of one block across
    /// the device call. Without it, two writers edit the same cache page under
    /// separate borrows and copy their bytes out; the device transfers finish in
    /// whichever order the two tasks are scheduled, and the **older** copy can
    /// land last - putting back a directory entry the newer writer removed while
    /// the inode it named is freed and its number reused. That shape was found
    /// on the image under a parallel `rustup` (a `toolchains` entry naming a
    /// 5324-byte file it had never been, `docs/notes/` §3.34), and a `fill`
    /// racing the write has the same effect from the other side: it would load
    /// the old disk bytes over the edit.
    pub(crate) fn begin_write(&mut self, at: usize, me: ClaimOwner) -> bool {
        self.forget_abandoned();
        if self.slots[at].loading {
            return false;
        }
        self.slots[at].loading = true;
        self.write_claims.push((at, me));
        true
    }

    /// The write claim is done and the device has the block: clear the claim,
    /// date the slot, and hand back the tasks parked on it - the caller wakes
    /// them outside every lock, as every claim's end does.
    pub(crate) fn end_write(&mut self, at: usize) -> Vec<TaskId> {
        self.clock = self.clock.wrapping_add(1);
        let mut woken = core::mem::take(&mut self.released);
        woken.append(&mut core::mem::take(&mut self.claim_waiters));
        super::note_claim_wake(woken.len());
        let slot = &mut self.slots[at];
        debug_assert!(slot.loading, "a write claim ended on a slot nobody claimed");
        slot.loading = false;
        slot.stamp = self.clock;
        if let Some(i) = self
            .write_claims
            .iter()
            .position(|(claimed, _)| *claimed == at)
        {
            self.write_claims.swap_remove(i);
        }
        woken.append(&mut slot.waiters);
        woken
    }

    /// [`Cache::begin_fill`] for a caller that knows it is reading **onward**:
    /// the block, and up to `want` consecutive device blocks with it, in one
    /// transfer. `None` answers "not now": some block of the run's span has no
    /// free way, or the run scratch is out - the caller waits and re-derives.
    ///
    /// This is a *demand* run and not a readahead, and the distinction is the
    /// whole design. `want` is what the caller's own request is about to touch -
    /// `ext4`'s file-read loop counts the run of contiguous blocks its extent
    /// lookup just found - so a random read of one block asks for one block and
    /// pays nothing for the privilege. A readahead *past* the request is the
    /// other design (Linux's `file_ra_state`, with sequential detection and a
    /// growing window); it is not this one because the cost it adds - device
    /// reads a random pattern never wanted - is invisible to §10.5's instrument,
    /// which measures one sequential pass.
    ///
    /// The width is bounded twice and neither bound is the caller's to steer:
    /// the device's [`BlockDev::max_transfer`] (its promise that the run is one
    /// command) and [`RUN_BLOCKS`].
    pub(crate) fn begin_run(
        &mut self,
        dev: &dyn BlockDev,
        block: u64,
        want: usize,
        block_size: usize,
    ) -> Option<RunClaim> {
        let width = self.run_width(dev, want, block_size);
        let need = width * block_size;
        if self.run.len() < need {
            self.run = vec![0; need];
        }
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        // Where each block of the run goes, decided before anything moves: the
        // run's blocks are *consecutive*, so they land in consecutive sets and
        // no two of them can choose the same way - which is what lets this be a
        // decision and not a search.
        let mut places = [NO_WAY; RUN_BLOCKS];
        for (i, place) in places[..width].iter_mut().enumerate() {
            let at = block + i as u64;
            *place = match self.ready(at) {
                // A ready slot whose bytes are dirty must **not** be scattered
                // over: the device still holds the old block, so the run's
                // scratch would put pre-edit bytes back into the cache. The
                // block is already resident and authoritative, which is what
                // the caller wanted; it is simply not part of the transfer.
                Some(bit) if self.slots[bit].dirty => NO_WAY,
                Some(bit) => bit,
                None => {
                    // A block whose resident copy is under a **flush** claim
                    // is the same case as a ready dirty one: the claimed
                    // bytes are the authoritative copy, and opening a second
                    // way for the block would let the run load the old device
                    // image beside them. Whichever copy a later edit landed
                    // on, a flush of the other would write the pre-edit block
                    // back - the rollback the poweroff probe caught in
                    // §3.38. The block is already resident and `cached_block`
                    // waits for the claim, so the run skips it.
                    if self.loading(at).is_some_and(|bit| self.slots[bit].dirty) {
                        NO_WAY
                    } else {
                        self.victim((at % CACHE_SETS as u64) as usize * CACHE_WAYS)?
                    }
                }
            };
        }
        let scratch = core::mem::take(&mut self.run);
        self.run_busy = true;
        // Mark every slot the run will land in, ready ones included: a slot
        // left serving hits could be evicted by another task's claim before
        // the scatter, and the transfer's bytes would land on a stranger.
        // Claiming it costs a hit for the transfer's own latency - the same
        // wait a second asker of a claimed block takes - and nothing else.
        for (i, &at) in places[..width].iter().enumerate() {
            // A dirty block already resident is not part of this transfer, and
            // `NO_WAY` is not a slot: skip it exactly as the scatter does.
            if at == NO_WAY {
                continue;
            }
            let slot = &mut self.slots[at];
            if slot.bytes.len() != block_size {
                slot.bytes = vec![0; block_size];
            }
            slot.block = block + i as u64;
            slot.loading = true;
            // The block that was asked for is the most recent; the run's tail is
            // older by its distance from it, so an eviction takes the tail first.
            slot.stamp = stamp.saturating_sub(i as u64);
        }
        Some(RunClaim {
            first: block,
            width,
            block_size,
            offset: block * block_size as u64,
            places,
            scratch,
        })
    }

    /// The run's transfer is done: scatter the scratch into the claimed
    /// slots, end their claims, put the scratch back, and hand back everyone
    /// who parked on any of them.
    pub(crate) fn end_run(&mut self, claim: RunClaim) -> Vec<TaskId> {
        let mut woken = core::mem::take(&mut self.released);
        woken.append(&mut core::mem::take(&mut self.claim_waiters));
        super::note_claim_wake(woken.len());
        for (i, &at) in claim.places[..claim.width].iter().enumerate() {
            // A skipped place (a dirty block already resident) is not this
            // transfer's to overwrite.
            if at == NO_WAY {
                continue;
            }
            let slot = &mut self.slots[at];
            debug_assert!(slot.loading, "a run landed on a slot nobody claimed");
            debug_assert_eq!(slot.block, claim.first + i as u64);
            let from = i * claim.block_size;
            slot.bytes
                .copy_from_slice(&claim.scratch[from..from + claim.block_size]);
            slot.loading = false;
            woken.append(&mut slot.waiters);
        }
        self.run = claim.scratch;
        self.run_busy = false;
        self.run_owner = None;
        self.run_places_len = 0;
        woken
    }

    /// How many blocks a run from `block` may cover: the caller's demand,
    /// clamped by what the device moves in one transfer and by [`RUN_BLOCKS`].
    /// Public to the filesystem because the read loop asks the *same* question
    /// before it decides how far to look ahead - a run longer than this would be
    /// loaded in pieces, and the loop would rather ask once for the width it will
    /// actually get.
    pub(crate) fn run_width(&self, dev: &dyn BlockDev, want: usize, block_size: usize) -> usize {
        let by_device = (dev.max_transfer() / block_size).max(1);
        want.max(1).min(by_device).min(RUN_BLOCKS)
    }

    /// The `CACHE_WAYS` slots of `block`'s set.
    fn set_of(&self, block: u64) -> impl Iterator<Item = usize> {
        let base = (block % CACHE_SETS as u64) as usize * CACHE_WAYS;
        base..base + CACHE_WAYS
    }

    /// Mark the slot's bytes as not on the device. Called under the edit's
    /// write claim, so no other task can be reading or evicting the slot; the
    /// flag outlives the claim (that is the point - the device write it used
    /// to wait for is now a write-back).
    pub(crate) fn mark_dirty(&mut self, at: usize) {
        debug_assert!(
            self.slots[at].block != NO_BLOCK,
            "a blank slot cannot be dirty"
        );
        if !self.slots[at].dirty {
            self.slots[at].dirty = true;
            self.dirty += 1;
        }
    }

    /// How many slots hold bytes the device has not received: the figure the
    /// filesystem compares against its flush watermark.
    pub(crate) fn dirty_len(&self) -> usize {
        self.dirty
    }

    /// Whether `block`'s set is waiting on a write-back rather than on a
    /// claim: every way either dirty or in flight. A caller that finds no free
    /// way asks this before parking, because a dirty way's owner is not coming
    /// back to wake anyone - the flush it needs may be the caller's own.
    pub(crate) fn set_blocked_by_dirty(&self, block: u64) -> bool {
        let set = self.set_of(block);
        let mut any_dirty = false;
        for at in set {
            if self.slots[at].dirty {
                any_dirty = true;
            }
        }
        any_dirty
    }

    /// Whether any set in the `width`-block span is blocked by a dirty way.
    /// The run's blocks are consecutive and so land in consecutive sets; one
    /// dirty set is enough to make the whole run unplaceable.
    ///
    /// `width` must be the **run's own** span, the one `begin_run` refused and
    /// [`Cache::take_dirty_blocking`] will claim back. Passing a wider window
    /// than the flush is asked about is the livelock §3.41 measured: the arm
    /// took `NeedsFlush` for a set the flush was never going to touch.
    pub(crate) fn span_blocked_by_dirty(&self, first: u64, width: usize) -> bool {
        (0..width).any(|i| self.set_blocked_by_dirty(first + i as u64))
    }

    /// Claim up to `limit` dirty slots for one write-back pass and hand back
    /// their block numbers and bytes. The claims are ordinary write claims
    /// ([`Cache::write_claims`]), so a flusher that dies has them given back
    /// like any other holder; the dirty flag clears only in
    /// [`Cache::end_flush`], after the device has the bytes - a flush that
    /// dies leaves the slot dirty and the bytes still cached, which is the
    /// safe side of the trade.
    pub(crate) fn take_dirty(
        &mut self,
        limit: usize,
        me: ClaimOwner,
    ) -> Vec<(usize, u64, Vec<u8>)> {
        let mut out = Vec::new();
        if limit == 0 {
            return out;
        }
        for at in 0..CACHE_SLOTS {
            if out.len() >= limit {
                break;
            }
            let slot = &mut self.slots[at];
            if !slot.dirty || slot.loading || slot.block == NO_BLOCK {
                continue;
            }
            slot.loading = true;
            self.write_claims.push((at, me));
            out.push((at, slot.block, slot.bytes.clone()));
        }
        out
    }

    /// Claim the dirty slots that stand between a caller and a span: the ones
    /// whose blocks share a cache set with `first..first+width`. That is
    /// exactly what `begin_fill`/`begin_run` refused the span for, so flushing
    /// it is what makes their retry succeed.
    ///
    /// [`Cache::take_dirty`] answers a different question - "the first `limit`
    /// dirty slots" - and using it here meant a miss in *one* set could push a
    /// megabyte of unrelated write-back to the device, which is the
    /// read-driven flush amplification §3.39 measured.
    pub(crate) fn take_dirty_blocking(
        &mut self,
        first: u64,
        width: usize,
        me: ClaimOwner,
    ) -> Vec<(usize, u64, Vec<u8>)> {
        let width = width.min(RUN_BLOCKS);
        let mut sets = [0usize; RUN_BLOCKS];
        for (i, set) in sets[..width].iter_mut().enumerate() {
            *set = ((first + i as u64) % CACHE_SETS as u64) as usize;
        }
        let sets = &sets[..width];
        let mut out = Vec::new();
        for at in 0..CACHE_SLOTS {
            let (dirty, loading, block) = {
                let slot = &self.slots[at];
                (slot.dirty, slot.loading, slot.block)
            };
            if !dirty || loading || block == NO_BLOCK {
                continue;
            }
            if !sets.contains(&((block % CACHE_SETS as u64) as usize)) {
                continue;
            }
            let bytes = {
                let slot = &mut self.slots[at];
                slot.loading = true;
                slot.bytes.clone()
            };
            self.write_claims.push((at, me));
            out.push((at, block, bytes));
        }
        out
    }

    /// One flushed block's bytes are on the device: clear the claim and the
    /// dirty flag, date the slot, and hand back the tasks parked on it.
    pub(crate) fn end_flush(&mut self, at: usize) -> Vec<TaskId> {
        self.clock = self.clock.wrapping_add(1);
        let mut woken = core::mem::take(&mut self.released);
        woken.append(&mut core::mem::take(&mut self.claim_waiters));
        super::note_claim_wake(woken.len());
        let slot = &mut self.slots[at];
        debug_assert!(slot.loading, "a flush ended on a slot nobody claimed");
        slot.loading = false;
        if slot.dirty {
            slot.dirty = false;
            self.dirty -= 1;
        }
        slot.stamp = self.clock;
        if let Some(i) = self
            .write_claims
            .iter()
            .position(|(claimed, _)| *claimed == at)
        {
            self.write_claims.swap_remove(i);
        }
        woken.append(&mut slot.waiters);
        woken
    }

    /// Put committed bytes into the resident way of `block`, if this cache
    /// holds one: the home-write half of a journal transaction's settlement,
    /// which replaces forgetting the block and making the next syscall read
    /// the same bytes back from the device. A way still loading is the
    /// caller's to wait for; this only answers the ready one.
    pub(crate) fn install_resident(&mut self, block: u64, bytes: &[u8]) {
        let Some(at) = self.ready(block) else {
            return;
        };
        if self.slots[at].bytes.len() != bytes.len() {
            return;
        }
        self.clock = self.clock.wrapping_add(1);
        let slot = &mut self.slots[at];
        slot.bytes.copy_from_slice(bytes);
        slot.stamp = self.clock;
        if slot.dirty {
            slot.dirty = false;
            self.dirty -= 1;
        }
    }

    /// Test-only: make `block`'s way a victim without a fill, the state a
    /// miss on another core leaves in the ensure-to-copy-out gap.
    #[cfg(test)]
    pub(crate) fn evict_for_test(&mut self, block: u64) {
        if let Some(at) = self.ready(block) {
            self.slots[at].block = NO_BLOCK;
            self.slots[at].loading = false;
        }
    }

    /// Which way of this set loses its block: one that has never held one, or
    /// else the one whose block was asked for longest ago - and never a way
    /// whose claim is in flight, because a transfer's bytes must land where
    /// they were aimed. `None`: every way of the set is in flight, and the
    /// claimant waits for one to end.
    fn victim(&self, base: usize) -> Option<usize> {
        for way in 0..CACHE_WAYS {
            if self.slots[base + way].block == NO_BLOCK {
                return Some(base + way);
            }
        }
        let mut victim = None;
        for way in 0..CACHE_WAYS {
            let at = base + way;
            if self.slots[at].loading || self.slots[at].dirty {
                continue;
            }
            victim = match victim {
                None => Some(at),
                Some(best) if self.slots[at].stamp < self.slots[best].stamp => Some(at),
                other => other,
            };
        }
        victim
    }
}

impl FillClaim {
    /// Where the transfer reads from: the block's own byte offset on the
    /// device.
    pub(crate) fn offset(&self) -> u64 {
        self.offset
    }

    /// The buffer the transfer reads into. It belongs to the cache; the claim
    /// holds it so the device works on memory no borrow names.
    pub(crate) fn scratch_mut(&mut self) -> &mut [u8] {
        &mut self.scratch
    }
}

impl RunClaim {
    /// Where the one transfer reads from: the run's first byte.
    pub(crate) fn offset(&self) -> u64 {
        self.offset
    }

    /// The scratch the transfer reads into.
    pub(crate) fn scratch_mut(&mut self) -> &mut [u8] {
        &mut self.scratch
    }
}
#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    #[cfg(not(miri))]
    const BLOCK: usize = 4096;
    #[cfg(miri)]
    const BLOCK: usize = 16;

    /// How many blocks the long-scan tests walk: full length on the host,
    /// enough to cycle every way of every set under Miri.
    #[cfg(not(miri))]
    const SCAN: u64 = 2048;
    #[cfg(miri)]
    const SCAN: u64 = 128;

    /// A claim's owner for a test: slot `slot`, generation `generation`. The
    /// generation is what makes a claim the *tenant's* rather than the slot's.
    fn owner(slot: usize, generation: u64) -> ClaimOwner {
        ClaimOwner {
            slot: TaskId(slot),
            generation,
        }
    }

    /// A device that answers with a block-shaped pattern and counts the reads
    /// per block.
    ///
    /// The count is the measurement, and the reason a cache can be tested at
    /// all without a clock: a cache's whole job is to make the device read
    /// count smaller, and unlike a timing that number is the same on every
    /// run, on every machine, under TCG or KVM. A cache that is subtly wrong
    /// also shows up here as *content*, not as slowness - the pattern carries
    /// the block number so a slot handed back for the wrong block is caught.
    struct Counting {
        reads: Vec<AtomicU64>,
        total: AtomicU64,
    }

    impl Counting {
        fn new(blocks: u64) -> Counting {
            let blocks = if cfg!(miri) { blocks.min(2048) } else { blocks };
            Counting {
                reads: (0..blocks).map(|_| AtomicU64::new(0)).collect(),
                total: AtomicU64::new(0),
            }
        }

        fn reads_of(&self, block: u64) -> u64 {
            self.reads[block as usize].load(Ordering::Relaxed)
        }

        fn total(&self) -> u64 {
            self.total.load(Ordering::Relaxed)
        }
    }

    impl BlockDev for Counting {
        fn capacity_sectors(&self) -> u64 {
            self.reads.len() as u64 * (BLOCK as u64 / 512)
        }

        /// A mock that genuinely serves a wide buffer - it fills every byte of
        /// one - so it may honestly claim a run. `16 * BLOCK` is what the real
        /// width turns out to be (`RUN_BLOCKS`, and the AHCI disk's 128 KiB is
        /// the looser of the two bounds), which is what lets the run's own test
        /// below ask for the width rather than hard-code one.
        fn max_transfer(&self) -> usize {
            RUN_BLOCKS * BLOCK
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) {
            let first = offset / BLOCK as u64;
            // **Every block the call covers** is counted, not just the one at the
            // offset: a call that moves a run transfers each of its blocks once,
            // and the per-block counters are what the tests read.
            self.total.fetch_add(1, Ordering::Relaxed);
            for i in 0..buf.len().div_ceil(BLOCK) {
                self.reads[(first + i as u64) as usize].fetch_add(1, Ordering::Relaxed);
            }
            // Every byte of the block is derived from its number, so a slot
            // holding the wrong block cannot pass by luck.
            for (i, byte) in buf.iter_mut().enumerate() {
                let block = first + (i / BLOCK) as u64;
                *byte = (block as u8) ^ ((i % BLOCK) as u8);
            }
        }

        fn write_at(&self, _offset: u64, _buf: &[u8]) {}
    }

    /// A cache over a device big enough for the traces below.
    fn cache_and_device(blocks: u64) -> (Cache, Counting) {
        (Cache::new(), Counting::new(blocks))
    }

    /// One demand of a single block, the shape the filesystem runs it: a hit
    /// is dated and answered; a miss takes a claim, reads the device into the
    /// claim's scratch **outside the cache**, and lands the bytes. The slot
    /// index the block is ready at comes back.
    fn demand(cache: &mut Cache, dev: &Counting, block: u64) -> usize {
        if let Some(at) = cache.ready(block) {
            cache.touch(at);
            return at;
        }
        let mut claim = cache.begin_fill(block, BLOCK).expect("the fill claims");
        dev.read_at(claim.offset(), claim.scratch_mut());
        cache.end_fill(claim);
        cache.ready(block).expect("the fill left the block ready")
    }

    /// One demand of a run: the head block, plus as many of its successors as
    /// one transfer covers - a hit answers at once, a single-block width
    /// falls to [`demand`], and a real run is one device call whose scratch
    /// is scattered back under a fresh borrow.
    fn demand_run(cache: &mut Cache, dev: &Counting, block: u64, want: usize) -> usize {
        if let Some(at) = cache.ready(block) {
            cache.touch(at);
            return at;
        }
        if cache.run_width(dev, want, BLOCK) <= 1 {
            return demand(cache, dev, block);
        }
        let claim = cache
            .begin_run(dev, block, want, BLOCK)
            .expect("the run claims");
        let mut claim = claim;
        dev.read_at(claim.offset(), claim.scratch_mut());
        cache.end_run(claim);
        cache.ready(block).expect("the run left the block ready")
    }

    #[test]
    fn a_hit_returns_the_blocks_own_bytes() {
        let (mut cache, dev) = cache_and_device(4096);
        let want: Vec<u8> = (0..BLOCK).map(|i| (7u8) ^ (i as u8)).collect();
        demand(&mut cache, &dev, 7);
        let at = demand(&mut cache, &dev, 7);
        let got = cache.page(at);
        assert_eq!(got, &want[..], "a second read of block 7");
        assert_eq!(dev.total(), 1, "block 7 was read from the device twice");
    }

    /// The trace the ways exist for, and the one a direct-mapped cache cannot
    /// serve at all: a working set of four blocks a whole *set-count* apart, so
    /// every one of them is indexed to the same set.
    ///
    /// Four groups' inode tables land here. Accessed in turn, the direct-mapped
    /// cache read the device 4096 times for 4096 accesses - each access evicting
    /// what the next one wanted - and the four ways make it four reads.
    #[test]
    fn a_working_set_that_aliases_is_served_from_the_cache() {
        let (mut cache, dev) = cache_and_device(4 * CACHE_SETS as u64);
        let working_set: [u64; 4] = [
            0,
            CACHE_SETS as u64,
            2 * CACHE_SETS as u64,
            3 * CACHE_SETS as u64,
        ];
        let rounds = if cfg!(miri) { 64 } else { 1024 };
        for _ in 0..rounds {
            for block in working_set {
                demand(&mut cache, &dev, block);
            }
        }
        assert_eq!(
            dev.total(),
            working_set.len() as u64,
            "a four-block working set read from the device {} times over {} accesses",
            dev.total(),
            rounds * working_set.len() as u64,
        );
    }

    /// The working set a compiler startup keeps hot, and the reason the cache
    /// is not 8 MiB any more: a Rust build holds `librustc_driver` (about
    /// 39 MiB) and `cargo` (about 45 MiB) across processes. A 40 MiB working
    /// set is 10240 blocks - more than the old 2048-slot cache could hold - and
    /// a second pass over it must reach the device for none of them.
    #[test]
    fn a_compiler_sized_working_set_is_not_reread() {
        let blocks: u64 = if cfg!(miri) { 64 } else { 10240 };
        let (mut cache, dev) = cache_and_device(blocks);
        for block in 0..blocks {
            demand(&mut cache, &dev, block);
        }
        assert_eq!(dev.total(), blocks, "the first pass is one read a block");
        for block in 0..blocks {
            demand(&mut cache, &dev, block);
        }
        assert_eq!(
            dev.total(),
            blocks,
            "a second pass over a 40 MiB working set re-read from the device",
        );
    }

    /// A sequential scan has no reuse to exploit, so the cache must not be
    /// *asked* to help: every block is read once, and a rewrite that grew the
    /// cache must not have started re-reading anything.
    #[test]
    fn a_sequential_scan_reads_each_block_once() {
        let (mut cache, dev) = cache_and_device(8192);
        for block in 0..SCAN {
            demand(&mut cache, &dev, block);
        }
        assert_eq!(dev.total(), SCAN, "a {SCAN}-block scan");
    }

    /// The other half of the same problem, and the regression that matters
    /// most: a scan long enough to cycle every set must not carry the *hot*
    /// block away with it. This is the shape of every real workload here - an
    /// inode table or a group descriptor read between streams of directory or
    /// file blocks - and the ways are what keep it: the hot block sits in one
    /// way of its set while the scan cycles through the other three.
    #[test]
    fn a_hot_block_survives_a_long_scan() {
        const HOT: u64 = 7;
        let (mut cache, dev) = cache_and_device(8192);
        demand(&mut cache, &dev, HOT);
        for block in 100..100 + SCAN {
            demand(&mut cache, &dev, block);
            demand(&mut cache, &dev, HOT);
        }
        assert!(
            dev.reads_of(HOT) <= 5,
            "the hot block was read {} times across one {SCAN}-block scan",
            dev.reads_of(HOT),
        );
        assert_eq!(dev.total(), SCAN + dev.reads_of(HOT));
    }

    /// A sequential scan through **runs**: one device call per run of
    /// contiguous blocks, and every block still transferred exactly once.
    ///
    /// This is §10.5's change in the cache's own terms, and it is the
    /// regression pin for the two ways it could be wrong: a run that was one call
    /// but lost its tail would show as a block transferred twice (the second
    /// `demand_run` would miss), and a run that re-read what it already held
    /// would show as more calls than the scan has runs.
    #[test]
    fn a_sequential_scan_through_runs_costs_one_call_per_run() {
        let (mut cache, dev) = cache_and_device(8192);
        let width = cache.run_width(&dev, usize::MAX, BLOCK);
        assert!(width > 1, "a run of one is not a run: width {width}");
        for block in (0..SCAN).step_by(width) {
            demand_run(&mut cache, &dev, block, width);
        }
        assert_eq!(
            dev.total(),
            SCAN.div_ceil(width as u64),
            "a {SCAN}-block scan through runs of {width}",
        );
        for block in 0..SCAN {
            assert_eq!(
                dev.reads_of(block),
                1,
                "block {block} was transferred {} times",
                dev.reads_of(block),
            );
        }
    }

    /// A run's blocks are resident and hold **their own** bytes - the run is
    /// scattered into per-block slots, so a copy that shifted by one would read
    /// as content rather than as slowness.
    #[test]
    fn every_block_of_a_run_holds_its_own_bytes() {
        let (mut cache, dev) = cache_and_device(8192);
        let width = cache.run_width(&dev, usize::MAX, BLOCK);
        demand_run(&mut cache, &dev, 100, width);
        assert_eq!(dev.total(), 1, "the run itself");
        for i in 0..width as u64 {
            let want: Vec<u8> = (0..BLOCK).map(|b| ((100 + i) as u8) ^ (b as u8)).collect();
            assert_eq!(
                cache.page(cache.ready(100 + i).expect("the run's block is ready")),
                &want[..],
                "block {} after the run",
                100 + i,
            );
        }
        assert_eq!(dev.total(), 1, "the run was re-read through its slots");
    }

    /// A **demand** run is not a prefetch: asking for one block loads one block.
    /// This is the whole reason the width comes from the caller and not from a
    /// heuristic - a random read must not drag a run of its neighbours in, and
    /// the instrument §10.5 measures could not see that cost.
    #[test]
    fn asking_for_one_block_loads_one_block() {
        let (mut cache, dev) = cache_and_device(8192);
        demand_run(&mut cache, &dev, 500, 1);
        assert_eq!(dev.total(), 1, "a one-block demand");
        assert_eq!(dev.reads_of(500), 1);
        assert_eq!(dev.reads_of(501), 0, "a neighbour was loaded unasked");
    }

    /// A one-block **demand** is one block read, whatever the device could move:
    /// `run_width` answers the caller's own figure when it is the smaller one, so
    /// a random read of a block does not drag its neighbours in. (The device's
    /// *default* - a driver that answers no `max_transfer` at all - is pinned
    /// where the default lives, in `crates/blk`.)
    #[test]
    fn a_one_block_demand_never_forms_a_run() {
        let (mut cache, dev) = cache_and_device(8192);
        assert_eq!(cache.run_width(&dev, 1, BLOCK), 1);
        for block in 0..8u64 {
            demand_run(&mut cache, &dev, block, 1);
        }
        assert_eq!(dev.total(), 8, "eight one-block demands");
        assert_eq!(dev.reads_of(0), 1);
    }

    /// The ways have to be chosen, not guessed at: with four blocks of a set
    /// live and a fifth arriving, the one that loses is the one asked for
    /// longest ago, and the four that stay are still hits.
    #[test]
    fn the_way_that_loses_is_the_least_recently_used_one() {
        let (mut cache, dev) = cache_and_device(5 * CACHE_SETS as u64);
        let set: Vec<u64> = (0..5).map(|i| i * CACHE_SETS as u64).collect();

        // Fill all four ways with the first four.
        for &block in &set[..4] {
            demand(&mut cache, &dev, block);
        }
        // Touch the last three again, so the first is the least recent.
        for &block in &set[1..4] {
            demand(&mut cache, &dev, block);
        }
        let before = dev.total();

        // The fifth block of the set takes exactly one way, and it takes the
        // first block's.
        demand(&mut cache, &dev, set[4]);
        assert_eq!(dev.total(), before + 1, "the fifth block's own load");
        assert_eq!(dev.reads_of(set[0]), 1, "the evicted block is re-read once");
        for &block in &set[1..4] {
            assert_eq!(dev.reads_of(block), 1, "a block that stayed is re-read");
        }
    }

    // ---- the claim machinery itself ----
    //
    // The claims exist so the device call can run with no borrow of the cache
    // anywhere in the caller's frame - the shape a *parking* transfer needs -
    // and so a second asker of the same block waits for the claim instead of
    // reading the device twice. These tests hold claims open across calls the
    // way a parked transfer would.

    /// A claim in flight is not a hit: a `ready` for its block answers
    /// nothing until the claim ends, and a second asker finds the claim
    /// through `loading` and can park on it. The claim is for a block
    /// nobody holds - which is the only claim the ensure loops take, a miss
    /// being their only reason to claim.
    #[test]
    fn a_claim_in_flight_is_not_a_hit() {
        let (mut cache, dev) = cache_and_device(8192);
        let claim = cache.begin_fill(7, BLOCK).expect("the fill claims");
        assert!(
            cache.ready(7).is_none(),
            "an in-flight claim answered as a hit"
        );
        assert_eq!(
            cache.loading(7),
            Some(claim.at),
            "the claim is not findable"
        );
        cache.end_fill(claim);
        assert!(
            cache.ready(7).is_some(),
            "the claim's own block, after it ends"
        );
        assert_eq!(
            dev.total(),
            0,
            "the claims themselves asked the device for nothing"
        );
    }

    /// The fill scratch is one: a second claim while the first is open is
    /// refused, and the refused claimant re-derives once the scratch is back.
    #[test]
    fn the_fill_scratch_serves_one_claim_at_a_time() {
        let (mut cache, dev) = cache_and_device(8192);
        let claim = cache.begin_fill(7, BLOCK).expect("the first claim");
        assert!(
            cache.fill_busy(),
            "the scratch did not go out with its claim"
        );
        assert!(
            cache.begin_fill(8, BLOCK).is_none(),
            "a second claim took the scratch the first is holding"
        );
        cache.end_fill(claim);
        assert!(!cache.fill_busy(), "the scratch did not come back");
        assert!(
            cache.begin_fill(8, BLOCK).is_some(),
            "the refused claimant, re-derived"
        );
        dev.total();
    }

    /// A task that arrives while another's claim is in flight registers on
    /// the claim, and the claim's end hands the waiters back - the
    /// buffer-lock half of the shape, in the list the waker walks.
    #[test]
    fn a_waiter_on_a_claim_is_released_by_its_end() {
        let (mut cache, dev) = cache_and_device(8192);
        let claim = cache.begin_fill(7, BLOCK).expect("the claim");
        // The second asker finds the claim in flight, not a hit, and parks.
        assert!(cache.ready(7).is_none());
        let at = cache.loading(7).expect("the claim is findable");
        cache.wait_on(at, TaskId(42));
        let woken = cache.end_fill(claim);
        assert_eq!(
            woken,
            alloc::vec![TaskId(42)],
            "the parked task, handed back"
        );
        assert_eq!(
            dev.total(),
            0,
            "the waiter's arrival asked the device for nothing"
        );
    }

    /// A write claim takes the block out of service until the device has it:
    /// no hit, no second writer, and the slot's waiters are handed back when it
    /// ends. This is the serialisation the read-modify-write of a directory
    /// block depends on (`docs/notes/` §3.34).
    #[test]
    fn a_write_claim_locks_the_block_until_it_ends() {
        let (mut cache, dev) = cache_and_device(8192);
        demand(&mut cache, &dev, 7);
        let at = cache.ready(7).expect("the demand left it ready");

        assert!(cache.begin_write(at, owner(1, 1)), "the write claim");
        assert!(
            cache.ready(7).is_none(),
            "a block under a write claim answered as a hit"
        );
        assert_eq!(cache.loading(7), Some(at), "the claim is not findable");
        assert!(
            !cache.begin_write(at, owner(2, 1)),
            "a second writer took the claim"
        );

        cache.wait_on(at, TaskId(3));
        let woken = cache.end_write(at);
        assert!(
            woken.contains(&TaskId(3)),
            "the waiter on the write claim was not handed back"
        );
        assert!(cache.ready(7).is_some(), "the block after its write");
        assert!(
            cache.begin_write(at, owner(2, 1)),
            "the next writer, after the first ended"
        );
        cache.end_write(at);
    }

    /// A claim whose holder is gone must be handed back **to its waiters**, not
    /// only released. They are asleep on a condition the give-back makes true,
    /// and an asleep task is woken by a hand-back rather than by re-reading the
    /// condition - so a give-back that drained nobody left them asleep with
    /// `u64::MAX` as their deadline, for the rest of the boot
    /// (`docs/notes/03-filesystem.md` §3.40).
    ///
    /// The counterfactual is the shape this replaced: `forget_abandoned` cleared
    /// the flag, the owner and the way, answered `true`, and woke nobody - the
    /// two claims below would leave tasks 9/10 and 11 parked for ever.
    #[test]
    fn a_claim_given_back_hands_its_waiters_back() {
        let (mut cache, dev) = cache_and_device(8192);
        let dead = owner(6, 3);

        let claim = cache.begin_fill(7, BLOCK).expect("the claim");
        cache.own_fill(dead, claim.at());
        // A second asker of the same block parks on the claim's own list, and a
        // third wants a different block, so the scratch is what it waits on.
        cache.wait_on(claim.at(), TaskId(9));
        cache.wait_for_claim(TaskId(10));

        assert!(
            cache.reclaim(&|o| o == dead),
            "the fill claim was not given back"
        );
        let mut woken = cache.take_released();
        woken.sort_by_key(|id| id.0);
        assert_eq!(
            woken,
            alloc::vec![TaskId(9), TaskId(10)],
            "the waiters the give-back released were left asleep"
        );
        assert!(!cache.fill_busy(), "the scratch, after the give-back");

        // The write claim is the other list a give-back walks, and the same
        // rule holds for it.
        let at = demand(&mut cache, &dev, 12);
        assert!(cache.begin_write(at, dead), "the write claim");
        cache.wait_on(at, TaskId(11));
        assert!(
            cache.reclaim(&|o| o == dead),
            "the write claim was not given back"
        );
        assert_eq!(
            cache.take_released(),
            alloc::vec![TaskId(11)],
            "the waiter on the given-back write claim was left asleep"
        );
    }

    /// The owner a claim records is the **tenant** that took it, not the slot it
    /// sat in: the table hands a freed slot to the next task, so a claim that
    /// asked only the slot answered "alive" for its own corpse - which keeps the
    /// claim out of every give-back for the new tenant's lifetime (`AGENTS.md`
    /// §5's recyclable-id trap, `docs/notes/` §6.90).
    ///
    /// The counterfactual is the old slot-only answer (`sched::task_alive`):
    /// `still_holds(4, true)` would be **true** there, which is the second claim
    /// below.
    #[test]
    fn a_claim_belongs_to_the_tenant_that_took_it_not_to_its_slot() {
        let first = owner(6, 3);
        assert!(first.still_holds(3, true), "the tenant that took it");
        assert!(
            !first.still_holds(4, true),
            "a reuse of the slot was read as the claim's owner"
        );
        assert!(
            !first.still_holds(3, false),
            "an exited tenant was read as alive"
        );
        assert_eq!(first.slot(), 6, "the slot the heartbeat's mirror prints");
    }

    /// A task waiting for the **scratch** - not for any one block - is handed
    /// back by the end of the claim that held it. Without this it sleeps with
    /// no deadline to end it: measured on the desktop image, two background
    /// children `exec`ing at once hung that way, every one of them in state
    /// `S` with no transfer in flight (`docs/notes/` §7 R.9).
    #[test]
    fn a_waiter_for_the_scratch_is_released_by_a_claims_end() {
        let (mut cache, dev) = cache_and_device(8192);
        let claim = cache.begin_fill(7, BLOCK).expect("the claim");
        assert!(cache.fill_busy());
        // A second asker wants a *different* block, so it has no slot to park
        // on - the scratch is what it waits for.
        cache.wait_for_claim(TaskId(43));
        assert_eq!(
            cache.end_fill(claim),
            alloc::vec![TaskId(43)],
            "the scratch waiter, handed back by the fill's end"
        );
        // The run scratch's half of the same rule.
        let run = cache.begin_run(&dev, 0, 4, BLOCK).expect("the run claim");
        cache.wait_for_claim(TaskId(44));
        assert!(
            cache.end_run(run).contains(&TaskId(44)),
            "the run scratch waiter, handed back by the run's end"
        );
        assert_eq!(dev.total(), 0, "the waiters asked the device for nothing");
    }

    /// The victim search must never hand out a way whose claim is in flight:
    /// a transfer's bytes have to land where they were aimed. A run claims
    /// the ways beside an open fill claim, and its slot for that set is a
    /// different way.
    #[test]
    fn a_claim_takes_its_way_out_of_the_victims_reach() {
        let (mut cache, dev) = cache_and_device(8192);
        let fill = cache.begin_fill(7, BLOCK).expect("the fill claim");
        let width = cache.run_width(&dev, usize::MAX, BLOCK);
        let run = cache
            .begin_run(&dev, 7, width, BLOCK)
            .expect("the run claims");
        assert_ne!(
            run.places[0], fill.at,
            "the run's way for block 7 is the fill claim's own way"
        );
        cache.end_run(run);
        cache.end_fill(fill);
    }

    /// The span a run is refused for and the span it flushes are **one**
    /// question, and so is the span its wait sleeps on. Asking a sixteen-block
    /// window while flushing the run's own four blocks is the livelock measured
    /// on the machine (`docs/notes/` §3.41): the flush claims nothing, and a
    /// wait on the head block's own set returns at once because the blocker is
    /// three sets further on - a loop with the interrupts off for most of every
    /// iteration, which is a machine that stops printing and burns a core.
    ///
    /// The counterfactual is the pair of calls the old arm made:
    /// `span_blocked_by_dirty(100, RUN_BLOCKS)` **true** with
    /// `set_in_flight(100)` **false** is "flush, then do not wait", and the
    /// loop re-derives into the same two answers for ever.
    #[test]
    fn a_run_waits_on_the_span_it_was_refused_for() {
        let (mut cache, dev) = cache_and_device(8192);
        // A dirty way eight blocks past the head: inside `RUN_BLOCKS`, outside a
        // four-block run - so the sixteen-block window sees it and the run's own
        // span does not.
        demand(&mut cache, &dev, 108);
        let at = cache.ready(108).expect("the demand left it ready");
        assert!(cache.begin_write(at, owner(1, 1)), "the write claim");
        cache.page_mut(at)[0] ^= 0x5A;
        cache.end_write(at);
        cache.mark_dirty(at);
        // The claim that actually refused the run, on its second block.
        let second = cache.begin_fill(101, BLOCK).expect("the in-flight claim");

        assert!(
            matches!(cache.run_refusal(100, 4), RunRefusal::Wait),
            "the run's own span took the flush arm for a block outside it"
        );
        assert!(
            cache.span_blocked_by_dirty(100, RUN_BLOCKS),
            "the run's sixteen-block window does not see the dirty way at 108"
        );
        assert!(
            !cache.span_blocked_by_dirty(100, 4),
            "the run's own span is blocked by a block outside it"
        );
        assert!(
            cache.span_in_flight(100, 4),
            "the run's own span does not carry the claim that refused it"
        );
        assert!(
            !cache.set_in_flight(100),
            "the head block's own set carries the claim, so the test is not the one it claims"
        );
        cache.end_fill(second);
    }

    /// A run must not open a second way for a block the **flush** has
    /// claimed: the claimed bytes are the cache's authoritative copy, and an
    /// old device image loaded beside them lets a later edit land on the
    /// stale copy, whose write-back then rolls the newer block's bytes back
    /// (`docs/notes/` §3.38's poweroff evidence: the group descriptor's
    /// counted frees reappeared).
    /// A flush asked for by a miss must take the dirty blocks that *block the
    /// span* - the members of its cache sets - and leave every other dirty
    /// block alone. The counterfactual is `take_dirty`, whose scan order makes
    /// one small read push unrelated write-back to the device (the amplification
    /// §3.39 measured): with this test as the only change, the answer for the
    /// span 20..22 would be whichever slots the scan reached first.
    #[test]
    fn a_blocking_flush_takes_only_the_sets_it_was_asked_about() {
        let (mut cache, dev) = cache_and_device(8192);
        for block in [20u64, 21, 100, 1000, 2000] {
            let at = demand(&mut cache, &dev, block);
            assert!(cache.begin_write(at, owner(1, 1)), "the write claim");
            cache.page_mut(at)[0] ^= 0x5A;
            cache.end_write(at);
            cache.mark_dirty(at);
        }
        assert_eq!(cache.dirty_len(), 5, "five dirty blocks");

        let claimed = cache.take_dirty_blocking(20, 2, owner(1, 1));
        let mut blocks: Vec<u64> = claimed.iter().map(|(_, block, _)| *block).collect();
        blocks.sort_unstable();
        assert_eq!(
            blocks,
            Vec::from([20u64, 21]),
            "the flush took blocks outside the span's sets"
        );
        assert_eq!(
            cache.dirty_len(),
            5,
            "the dirty count is the flush's to clear"
        );

        for (at, _, _) in &claimed {
            cache.end_flush(*at);
        }
        assert_eq!(cache.dirty_len(), 3, "only the claimed slots cleared");
    }

    #[test]
    fn a_run_does_not_place_a_block_a_flush_has_claimed() {
        let (mut cache, dev) = cache_and_device(8192);
        for block in 20..24 {
            demand(&mut cache, &dev, block);
        }
        let at = cache.ready(21).expect("the demand left it ready");
        assert!(cache.begin_write(at, owner(1, 1)), "the write claim");
        cache.page_mut(at)[7] = 0xAB;
        cache.end_write(at);
        cache.mark_dirty(at);
        assert_eq!(cache.dirty_len(), 1);

        let claimed = cache.take_dirty(8, owner(1, 1));
        assert_eq!(claimed.len(), 1, "the flush claims the one dirty slot");
        assert_eq!(claimed[0].1, 21, "the claimed block");

        let run = cache.begin_run(&dev, 20, 4, BLOCK).expect("the run claims");
        assert_eq!(
            run.places()[1],
            NO_WAY,
            "the run opened a second way for a block the flush holds"
        );
        assert!(
            cache.ready(21).is_none(),
            "the flushing block answered as resident"
        );
        cache.end_run(run);
        cache.end_flush(at);
        assert!(cache.ready(21).is_some(), "the block after its flush ended");
    }

    /// A run claims **every** way its span touches for its own duration -
    /// one left serving hits could be evicted before the scatter, and the
    /// transfer's bytes would land on a stranger.
    #[test]
    fn a_run_claims_every_way_its_span_touches() {
        let (mut cache, dev) = cache_and_device(8192);
        let width = cache.run_width(&dev, usize::MAX, BLOCK);
        demand(&mut cache, &dev, 101);
        let run = cache
            .begin_run(&dev, 100, width, BLOCK)
            .expect("the run claims");
        for i in 0..width as u64 {
            assert!(
                cache.ready(100 + i).is_none(),
                "block {} answered as a hit under the run's claim",
                100 + i
            );
            assert!(
                cache.loading(100 + i).is_some(),
                "block {} is not out of eviction's reach",
                100 + i
            );
        }
        cache.end_run(run);
        for i in 0..width as u64 {
            assert!(
                cache.ready(100 + i).is_some(),
                "block {} after the run",
                100 + i
            );
        }
        // One read: the demand for 101 the test itself made. The claim and
        // the scatter are cache work alone.
        assert_eq!(
            dev.total(),
            1,
            "the claims themselves asked the device for nothing"
        );
    }
}
