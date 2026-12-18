//! The ext4 filesystem, read and write - and the ext2 one it grew out of,
//! which this same driver mounts by the rules ext4 lays down: an image
//! without the `extents` feature is a block-map filesystem, and one with
//! it is a tree, decided image by image and inode by inode.
//!
//! Everything runs through one design choice: the block cache is
//! *write-back*, bounded at [`DIRTY_WATERMARK`]. Every modification is an edit
//! to a cached block; a pass hands the dirty blocks to the device, and an
//! `fsync`-shaped caller asks the device to make them durable. On a volume
//! with a journal (which is what the build lays down, `assets/configs/
//! rootfs.toml`) a syscall-sized operation is one committed transaction
//! ([`Core::begin_operation`]/[`Core::end_operation`]), so a crash between two
//! metadata writes replays to one end of the operation instead of leaving the
//! name and the inode apart (`docs/notes/03-filesystem.md` §3.84-§3.88,
//! §3.127). A volume without one keeps the older trade: the edits reach the
//! device in write-back order, and the crash window is the one §3.53 measured.
//!
//! Allocation is first-fit: scan the group descriptors for a group with free
//! blocks or inodes, scan that group's bitmap for a zero bit, set it, and
//! push the decremented free counts back to disk at once. Correct on-disk
//! bookkeeping after every operation means the image stays inspectable with
//! the host's own ext2 tools after a run.
//!
//! Block mapping covers both shapes the format has. The old one is direct,
//! single-indirect and double-indirect; a file that would need triple gets
//! [`VfsError::FileTooBig`] rather than silent truncation. The new one is
//! ext4's extent tree, where a file is a handful of runs instead of a list of
//! blocks: four extents fit in the inode, and past that the tree moves into
//! blocks and splits, which is why that half of this module is recursive.
//! Removal is the mirror of both. What is deliberately absent: permission
//! checks (there is no identity to check against) and timestamps (preserved
//! when an inode is rewritten, never updated).
//!
//! An ext4 image is mounted when its features allow it. They are sorted into
//! three answers rather than two - features this driver can maintain,
//! features it can read but must not write (checksums it cannot recompute, an
//! unrecovered journal), and features it refuses outright because they change
//! what a block *means* - and the second kind costs a read-only mount instead
//! of a failed one: an image worth reading is worth reading.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use crate::sync::spin::RefLock;

use crate::blk::BlockDev;

use super::{FS_INLINE_DATA_FL, FileSystem, Ino, Inode, Metadata, NodeKind, VfsError, VfsResult};
use mpos_ext4::inode::NodeKind as InodeKind;

/// What a format-level `i_mode` type means to the VFS.
///
/// The two enums are deliberately apart. The crate's is the *format's* - the
/// four shapes `i_mode`'s type bits can describe - and it exists so a tool with
/// no VFS can classify an inode. The VFS's carries cases the format has no
/// opinion about (a socket, a block device, an anonymous fd), and it is what
/// every caller above this driver speaks. A `From` impl would say the
/// conversion is total and obvious; it is neither, so it is a named function
/// and the `Other` arm is written out where a reader can see what it decides.
///
/// It is asked of the whole record, not just [`InodeKind`], because the format
/// folds a character and a block device into one `Other`: the distinction is
/// in the mode's type bits, and a caller that only saw `Other` would describe
/// a block device as a character one.
fn vfs_kind(data: &InodeData) -> NodeKind {
    match data.kind() {
        InodeKind::File => NodeKind::File,
        InodeKind::Dir => NodeKind::Dir,
        InodeKind::Symlink => NodeKind::Symlink,
        InodeKind::Other => match data.mode & S_IFMT {
            S_IFBLK => NodeKind::BlockDev,
            _ => NodeKind::CharDev,
        },
    }
}

/// How many dirty blocks may sit in the cache before an edit pays a write-back
/// pass. 256 x 4 KiB = **1 MiB**: small enough that a machine losing power
/// loses a bounded slice of its recent writes, large enough that a create's
/// six or seven metadata edits (bitmap, group descriptor, inode, directory
/// block, parent inode) coalesce with the next create's and the transfer cost
/// is paid once per block instead of once per edit. The measurement behind the
/// number is `docs/notes/` §3.37.
pub(crate) const DIRTY_WATERMARK: usize = 256;

/// How many bytes one operation's edit map may hold before the operation is
/// split into several committed transactions.
///
/// The map is the one store in this file a single syscall can grow without a
/// natural ceiling: freeing a large file edits one bitmap block per allocation
/// group and every extent-tree leaf it can reach, so a big enough `unlink`
/// would hold tens of megabytes of block images in the heap - and the global
/// allocator panics on OOM (`AGENTS.md` §3). A committed **prefix** of the
/// operation is the crash-safe half (every writer records its blocks in an
/// order where a prefix names only what exists), so passing this ceiling
/// commits what is there and starts the map again rather than failing the
/// call. 4 MiB is four times the cache's own dirty window at 4 KiB blocks and
/// bounded by the same order of magnitude (`DIRTY_WATERMARK`).
const OPERATION_MAP_MAX: usize = 4 * 1024 * 1024;

/// One operation's collected edits, in the order the writers recorded them.
///
/// A block number and the bytes the operation left in it. The order is the
/// crash-safe one: a committed prefix names only what exists, which is what
/// lets an operation that outgrows the map or the log commit in pieces.
type OperationEdits = Vec<(u64, Vec<u8>)>;

/// How many hidden attribute inodes one mount remembers for sharing.
///
/// Linux keeps the same index in memory (`s_ea_inode_cache`) and hands a
/// second attribute the inode whose bytes it already holds; the format has no
/// on-disk place for that index, and a user can steer how many values exist,
/// so this list is bounded rather than grown to fit (`docs/notes/` §3.75).
const MAX_CACHED_EA_INODES: usize = 64;

/// The superblock magic a test writes; a reader takes it from the crate.
#[cfg(test)]
const MAGIC: u16 = mpos_ext4::inode::MAGIC;
const ROOT_INO: u32 = 2;
/// The superblock is a fixed 1024 bytes at byte 1024, whatever the block size.
const SUPERBLOCK_AT: u64 = 1024;
const SUPERBLOCK_BYTES: usize = 1024;
/// A descriptor's size on disk, for the tests' hand-built images.
#[cfg(test)]
const GROUP_DESC_BYTES: usize = mpos_ext4::superblock::GROUP_DESC_BYTES;
/// The most of a descriptor this driver reads: the `64bit` layout is the
/// 32-byte ext2 one with the high halves appended, and nothing past that
/// changes how a block or an inode is found.
const GROUP_DESC_BYTES_MAX: usize = 64;

mod cache;
mod dir;
mod dx;
mod mapping;
// The format itself - superblock, inode record, extent tree, directory entry,
// hash, checksum - is `mpos-ext4`, a `no_std` crate with its own host tests,
// fuzz surface and doctests. It is a crate for the same reason `blk` and `err`
// are: it is a *format*, it names no hardware and no task, and a tool that
// inspects an image without mounting it should be able to depend on it. This
// driver is one caller; the re-exports below keep every kernel path spelled the
// way it was (`crate::vfs::ext4::InodeData`), so the split is invisible here.
use mpos_ext4::{csum, dirent};
// The module files keep the names the split planned. `super` and `alloc` are
// words a `mod` declaration cannot bind - one reserved, the other shadowing
// the crate every `use alloc::` path starts from - so these two declarations
// reach the files under different names.
#[path = "alloc.rs"]
mod allocation;

pub(crate) use self::cache::Cache;
#[cfg(all(test, not(miri)))]
pub(crate) use mpos_ext4::dirent::dir_walk;
pub(crate) use mpos_ext4::dirent::{
    DIRENT_HEADER, dir_find, dir_init, dir_take, dir_try_insert, dir_walk_at, dirent_len,
    entry_name, entry_rec, trim_dir_tail, write_dirent,
};
pub(crate) use mpos_ext4::extent::{
    EXTENT_ENTRY, EXTENT_HEADER, EXTENT_INIT_MAX, EXTENT_MAX_DEPTH, EXTENT_ROOT_BYTES, ExtInsert,
    ExtSplit, ext_depth, ext_entries, ext_index, ext_init_header, ext_insert, ext_leaf, ext_len,
    ext_max, ext_ok, ext_put_root, ext_raw_len, ext_root, ext_set_entries, ext_write_index,
    ext_write_leaf,
};
pub(crate) use mpos_ext4::hash::dx_hash_name;
pub(crate) use mpos_ext4::inode::{
    DIRECT_BLOCKS, FAST_SYMLINK_MAX, FT_CHRDEV, FT_DIR, FT_REG, FT_SYMLINK, INODE_EXTENTS_FL,
    INODE_HUGE_FILE_FL, INODE_INDEX_FL, INODE_PARSED, InodeData, S_IFBLK, S_IFCHR, S_IFDIR,
    S_IFLNK, S_IFMT, S_IFREG,
};
pub(crate) use mpos_ext4::superblock::{
    GROUP_BLOCK_UNINIT, GROUP_INODE_UNINIT, GROUP_INODE_ZEROED, Group, INCOMPAT_RECOVER, Super,
};
pub(crate) use mpos_ext4::util::{bits_set, le16, le32, set16, set32};

/// The wall clock, in unix seconds - what an inode timestamp is written in.
///
/// The format crate takes this as a `mpos_ext4::Clock` parameter rather than
/// owning one, because a `static` clock in a `no_std` library is a decision its
/// dependents cannot override. This is the kernel's answer, and it is
/// [`crate::vfs::now_seconds`]'s - one body for the filesystem, the syscalls and
/// `/proc`, so a file's `mtime` and `clock_gettime` cannot answer two clocks.
pub(crate) fn now() -> u32 {
    crate::vfs::now_seconds() as u32
}
// The tests name these directly; no kernel path uses the bindings,
// so they are re-exported for the test build only.
#[cfg(all(test, not(miri)))]
pub(crate) use self::dx::dx_root_limit;
#[cfg(all(test, not(miri)))]
pub(crate) use mpos_ext4::extent::EXTENT_MAGIC;
#[cfg(all(test, not(miri)))]
pub(crate) use mpos_ext4::inode::INODE_SIZE_HIGH;
#[cfg(all(test, not(miri)))]
pub(crate) use mpos_ext4::superblock::{
    COMPAT_HAS_JOURNAL, COMPAT_ORPHAN_FILE, INCOMPAT_64BIT, INCOMPAT_EXTENTS, INCOMPAT_FILETYPE,
    ROCOMPAT_METADATA_CSUM, STATE_VALID_FS,
};

/// The parking half of a claim, split the way this tree's other
/// host-compiled waiters are split (`eventfd`'s, `mqueue`'s): on the
/// machine, a claim's wait is the scheduler's uninterruptible park, the
/// identity is the waiting task's, and a claim's end wakes the tasks
/// parked on it. On the host there is no scheduler and no second task,
/// so no claim is ever in flight behind another, and the doors answer
/// the degenerate forms - a wait whose condition holds on the first
/// look, a placeholder identity, a wake with nobody to wake.
/// The three places a reader parks on an ext4 claim, as `PARK_SITES` ids:
/// a slot's own claim, the fill/run scratch, and a set with no free way.
/// `/proc/<pid>/wchan` prints the number (`docs/notes/` §7 R.9).
pub(crate) const SLOT_WAIT: u8 = 7;
pub(crate) const SCRATCH_WAIT: u8 = 8;
pub(crate) const SET_WAIT: u8 = 9;

/// A reader that is waiting for the scratch **while it is itself inside a
/// claim's transfer** - the signature of the cache being re-entered from the
/// code path that holds it (a nested claim that can never be satisfied). It
/// is a park site of its own so one `wchan` answers "re-entry" instead of
/// leaving it to be inferred from a boot (`docs/notes/` §7 R.9).
pub(crate) const REENTRY_WAIT: u8 = 10;

/// A task waiting its turn to commit a journal transaction: the log is a ring
/// with one head, so two transactions at once would overwrite each other's
/// descriptors. It is a park site of its own for the same reason the others
/// are: `/proc/<pid>/wchan` says which wait a quiet machine is in.
pub(crate) const JOURNAL_WAIT: u8 = 11;

/// Whether each task slot is inside a claim's device transfer right now, read
/// by the scratch wait to tell re-entry from ordinary contention. Machine-only:
/// the host build has no task table and never transfers.
#[cfg(target_os = "none")]
static IN_TRANSFER: [core::sync::atomic::AtomicBool; crate::sched::MAX_TASKS] =
    [const { core::sync::atomic::AtomicBool::new(false) }; crate::sched::MAX_TASKS];

#[cfg(target_os = "none")]
fn set_in_transfer(id: crate::sched::policy::TaskId, inside: bool) {
    if let Some(slot) = IN_TRANSFER.get(id.0) {
        slot.store(inside, core::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(target_os = "none")]
fn in_transfer(id: crate::sched::policy::TaskId) -> bool {
    IN_TRANSFER
        .get(id.0)
        .map(|slot| slot.load(core::sync::atomic::Ordering::Relaxed))
        .unwrap_or(false)
}

#[cfg(not(target_os = "none"))]
fn set_in_transfer(_id: crate::sched::policy::TaskId, _inside: bool) {}

#[cfg(not(target_os = "none"))]
fn in_transfer(_id: crate::sched::policy::TaskId) -> bool {
    false
}

/// Count a registration on the cache's claim-waiter list, for the heartbeat.
fn note_claim_registration() {
    #[cfg(target_os = "none")]
    crate::sched::note_claim_registration();
}

/// Count waiters handed back by a claim's end.
fn note_claim_wake(n: usize) {
    #[cfg(target_os = "none")]
    crate::sched::note_claim_wake(n);
    #[cfg(not(target_os = "none"))]
    let _ = n;
}

/// Count a fill claim taken / given back, for the heartbeat's lifecycle pair.
fn note_fill_begin() {
    #[cfg(target_os = "none")]
    {
        let me = claim_park::me();
        crate::sched::note_fill_begin(me.0, crate::sched::last_syscall(me.0));
    }
}
fn note_fill_end() {
    #[cfg(target_os = "none")]
    crate::sched::note_fill_end();
}
/// How many multi-block demand runs the read path *planned* - host tests only.
///
/// A plan is `contiguous_run`'s walk of up to sixteen extents, and it is an
/// answer about a **fetch**. Counting it rather than a clock is what lets a
/// host test say "a resident block is copied, not planned" without a timer
/// (`§10.18`).
#[cfg(not(target_os = "none"))]
pub(crate) static RUN_PLANS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn note_run_plan() {
    #[cfg(not(target_os = "none"))]
    RUN_PLANS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

/// [`note_fill_begin`] for the run scratch.
fn note_run_begin() {
    #[cfg(target_os = "none")]
    crate::sched::note_run_begin();
}
fn note_run_end() {
    #[cfg(target_os = "none")]
    crate::sched::note_run_end();
}

/// Mirror both scratch flags into the scheduler's statics for the heartbeat,
/// called with the cache's answer after every take and every give-back.
fn mirror_scratch(fill: bool, run: bool) {
    #[cfg(target_os = "none")]
    crate::sched::note_ext4_scratch(fill, run);
    #[cfg(not(target_os = "none"))]
    {
        let _ = (fill, run);
    }
}

/// Record (or clear) the ext4 fill scratch's holder in the scheduler's two
/// statics, so the hung-boot heartbeat can name it (`docs/notes/` §7 R.9).
fn note_fill_owner(slot: Option<usize>) {
    #[cfg(target_os = "none")]
    crate::sched::note_fill_owner(slot);
    #[cfg(not(target_os = "none"))]
    let _ = slot;
}

/// [`note_fill_owner`] for the run scratch.
fn note_run_owner(slot: Option<usize>) {
    #[cfg(target_os = "none")]
    crate::sched::note_run_owner(slot);
    #[cfg(not(target_os = "none"))]
    let _ = slot;
}

/// Mirror the cache's scratch state into the scheduler's heartbeat statics.
///
/// Called after a **give-back**: that path changes the two flags and the two
/// owners without any claim ending, so the writes the take/end arms make cannot
/// be the only ones - a heartbeat reading them would go on naming a claim that
/// has already been released, which is the reading `docs/notes/` §7 R.9's whole
/// investigation stood on.
fn mirror_from(cache: &cache::Cache) {
    let (fill, run) = cache.scratch_out();
    mirror_scratch(fill, run);
    let (fill_owner, run_owner) = cache.scratch_owner_slots();
    note_fill_owner(fill_owner);
    note_run_owner(run_owner);
}

/// The park site a scratch wait should carry: [`REENTRY_WAIT`] when the waiter
/// is itself mid-transfer, [`SCRATCH_WAIT`] otherwise.
fn scratch_site() -> u8 {
    if in_transfer(claim_park::me()) {
        REENTRY_WAIT
    } else {
        SCRATCH_WAIT
    }
}

mod claim_park {
    // `TaskId` is the claim's currency on both builds; the `sched` paths
    // exist only on the machine, and the bodies name them in full so the
    // host build imports nothing it cannot use.
    use crate::sched::policy::TaskId;

    pub(super) fn me() -> TaskId {
        #[cfg(target_os = "none")]
        return crate::sched::current();
        #[cfg(not(target_os = "none"))]
        return TaskId(0);
    }

    /// The owner a claim is recorded against: this task's slot **and** the
    /// generation it has now, so a claim outlives its task only in the sense the
    /// text says - as a record of a tenant, not of a slot number a later tenant
    /// inherits (`cache::ClaimOwner`, `AGENTS.md` §5).
    pub(super) fn owner() -> super::cache::ClaimOwner {
        #[cfg(target_os = "none")]
        return super::cache::ClaimOwner::of(
            crate::sched::current(),
            crate::sched::current_generation(),
        );
        #[cfg(not(target_os = "none"))]
        return super::cache::ClaimOwner::PLACEHOLDER;
    }

    /// Wait for a claim to end. Uninterruptible on the machine for the
    /// reason every claim wait is: the task that would end it cannot be
    /// interrupted mid-transfer either, so the wait has no other end.
    ///
    /// `arm` runs **before every sleep**, not once: a waiter that is woken and
    /// sent back to sleep (a second claim took the scratch between its wake and
    /// its re-check) must be on the next drain's list too, or that drain's wake
    /// finds nobody. The boot measured exactly that - every claim wake hit, and
    /// the waiter slept again unregistered (`docs/notes/` §7 R.9).
    pub(super) fn wait(site: u8, cond: impl Fn() -> bool, arm: impl Fn()) {
        #[cfg(target_os = "none")]
        // The registration covers "woken, and a second claim took the scratch
        // before the re-check"; the deadline covers the other measured loss -
        // "the drain's wake was delivered and this task stayed asleep" (the
        // aarch64 sweep's idle machine with a task asleep on a claim while the
        // clock moved, `docs/notes/` §7 R.9). A `u64::MAX` park has no end, so
        // this one carries the clock and asks the claim again every 4 ms.
        while !cond() {
            let deadline = crate::hal::since_boot_nanos() + 4_000_000;
            crate::sched::block_until_uninterruptible_armed_until(site, &cond, &arm, deadline);
        }
        #[cfg(not(target_os = "none"))]
        {
            let _ = site;
            arm();
            while !cond() {
                core::hint::spin_loop();
            }
        }
    }

    pub(super) fn wake(ids: alloc::vec::Vec<TaskId>) {
        for id in ids {
            #[cfg(target_os = "none")]
            {
                let hit = crate::sched::wake(id);
                crate::sched::note_claim_wake_result(hit);
            }
            #[cfg(not(target_os = "none"))]
            let _ = id;
        }
    }
}

/// One journal transaction at a time, with a park instead of a spin.
///
/// The log is a ring with a single head: a transaction writes its descriptor,
/// data, commit and the journal superblock at fixed positions from `s_first`,
/// so two tasks committing at once would interleave those blocks and commit
/// each other's data under the wrong sequence. The driver had no such lock
/// while no image carried a journal (`begin_operation` refused on every real
/// volume); enabling the journal on the installed roots is what makes the
/// omission reachable on four cores, and `docs/notes/03-filesystem.md` §3.127
/// measures the pair of transactions the old shape could merge.
///
/// It is a **sleeping** lock, not a `Reentrant`: a transaction parks on the
/// device, so a spin here would burn a core for a transfer's whole latency.
/// Worse, a task preempted on a core holding it would leave every other
/// core spinning for ever. The owner is the running task's slot (`0` is
/// nobody, so the token is offset by one); a waiter registers itself before
/// every sleep and re-asks after each wake, the same shape every claim wait in
/// this file takes.
struct JournalGate {
    owner: core::sync::atomic::AtomicUsize,
    /// How many times the owner has entered without leaving. Only the owner
    /// writes it, which is what makes a plain atomic enough: an operation
    /// that asks its own drain to run (a fill's blocking flush) must not park
    /// against itself, and the transaction's own re-entry is the same fact.
    depth: core::sync::atomic::AtomicUsize,
    waiters: RefLock<Vec<crate::sched::policy::TaskId>>,
}

impl JournalGate {
    const fn new() -> Self {
        Self {
            owner: core::sync::atomic::AtomicUsize::new(0),
            depth: core::sync::atomic::AtomicUsize::new(0),
            waiters: RefLock::new(Vec::new()),
        }
    }

    /// Whether the running task is the one that holds the log.
    ///
    /// A nested flush asked from there must go straight to the device: its
    /// blocks are the transaction's own, and putting them through a second
    /// transaction would log the log.
    fn owned_by_current(&self) -> bool {
        self.owner.load(Ordering::SeqCst) == claim_park::me().0 + 1
    }

    /// How deep the current owner is. Meaningful only while
    /// [`JournalGate::owned_by_current`] holds; the host build and the
    /// machine both read it from the task that owns the gate.
    fn depth(&self) -> usize {
        self.depth.load(Ordering::SeqCst)
    }

    /// Take the gate and hold it until [`JournalGate::leave`].
    ///
    /// Re-entrant for its owner, so an operation that spans several calls
    /// (the syscall's `begin`..`end`) and a flush asked from inside it share
    /// one hold rather than deadlocking on each other.
    fn enter(&self) {
        let token = claim_park::me().0 + 1;
        loop {
            match self.owner.load(Ordering::Acquire) {
                0 => {
                    if self
                        .owner
                        .compare_exchange(0, token, Ordering::Acquire, Ordering::Relaxed)
                        .is_ok()
                    {
                        self.depth.store(1, Ordering::Release);
                        return;
                    }
                }
                held if held == token => {
                    self.depth.fetch_add(1, Ordering::AcqRel);
                    return;
                }
                _ => {}
            }
            claim_park::wait(
                JOURNAL_WAIT,
                || self.owner.load(Ordering::Acquire) == 0,
                || {
                    let me = claim_park::me();
                    crate::sync::irq::with(|cs| {
                        let mut waiters = self.waiters.borrow(cs).borrow_mut();
                        if !waiters.contains(&me) {
                            waiters.push(me);
                        }
                    });
                },
            );
        }
    }

    /// Leave one hold. The outermost one releases the gate and wakes every
    /// task parked on it.
    fn leave(&self) {
        if !self.owned_by_current() {
            return;
        }
        if self.depth.fetch_sub(1, Ordering::AcqRel) > 1 {
            return;
        }
        self.owner.store(0, Ordering::Release);
        let woken = crate::sync::irq::with(|cs| {
            core::mem::take(&mut *self.waiters.borrow(cs).borrow_mut())
        });
        claim_park::wake(woken);
    }

    fn acquire(&self) -> JournalGuard<'_> {
        self.enter();
        JournalGuard { gate: self }
    }
}

struct JournalGuard<'a> {
    gate: &'a JournalGate,
}

impl Drop for JournalGuard<'_> {
    fn drop(&mut self) {
        self.gate.leave();
    }
}

/// The journal superblock block (logical journal block 0) and its parsed
/// fields, held by the mount between transactions.
///
/// Every transaction reads the head, names itself in it and clears it again.
/// Going to the device for those three reads made each transaction pay a
/// device round trip per phase for bytes this mount itself was the last to
/// write; the gate is held across a transaction, so the cached copy cannot
/// drift from another writer.
struct JournalHead {
    block: alloc::vec::Vec<u8>,
    /// The journal superblock as it is on the device.
    superblock: mpos_ext4::journal::Super,
    /// The next free logical block of the log ring, and the sequence number
    /// the next appended transaction carries.
    next_pos: usize,
    next_sequence: u32,
    /// The newest bytes of every block named by a committed transaction that
    /// has not been checkpointed home yet. A later transaction over the same
    /// block replaces its entry: checkpoint writes the final bytes once, and a
    /// read that misses the cache is served from here instead of the device's
    /// older home copy.
    pending_home: BTreeMap<u64, alloc::vec::Vec<u8>>,
    pending_bytes: usize,
}

/// How many bytes of deferred home blocks may accumulate in memory before a
/// checkpoint flushes them. Bounded so a long run of metadata transactions
/// cannot grow the journal's pending map without limit; the checkpoint also
/// coalesces repeated edits of one block into one home write.
const PENDING_HOME_MAX: usize = 1024 * 1024;

/// One block a transaction must write, with the bytes to write there.
///
/// `slot` names the cache way the bytes were claimed out of when they came
/// from a write-back pass, so the claim can be ended once the device has
/// them. An operation's own edits live in its map, not in a cache claim
/// ([`Core::update_block_in_operation`]), so their blocks carry `None` and
/// there is nothing to end after the transaction applies them.
struct Claim {
    slot: Option<usize>,
    block: u64,
    bytes: alloc::vec::Vec<u8>,
}

/// The filesystem state shared by every inode of one mount.
struct Core {
    dev: Arc<dyn BlockDev>,
    sb: Super,
    groups: u32,
    cache: RefLock<Cache>,
    // A `type` alias here would hide the `RefLock<..>` this tree's shared state
    // is *always* spelled with (AGENTS.md §3, "Never `spin::Mutex`"), which is
    // the one thing a reader of a `static` must not have to go and look up. It
    // is `RefLock`, not `critical_section::Mutex<RefCell<..>>`, because a user
    // task on an application processor reaches this mount from a second core,
    // which a critical section does not exclude (`docs/notes/` §13.16).
    #[allow(clippy::type_complexity)]
    inodes: RefLock<BTreeMap<(u32, u32), alloc::sync::Weak<dyn Inode>>>,
    /// The incarnation of every inode number this mount has handed out a
    /// handle for. A handle is `(ino, generation)`, and a lookup asks whether
    /// the number still holds the generation the handle was made with - which
    /// is the question a bare `(fs, ino)` could not answer.
    ///
    /// The need was measured, not designed: `unlink` puts an inode number
    /// straight back into the bitmap, so the next `create` of the same name
    /// gets it, and a descriptor still open from before then answers about the
    /// new file - `/proc/self/fd/<n>` read `/t-a.bin` instead of
    /// `/t-a.bin (deleted)`, and whether it did depended on allocation order
    /// (`docs/notes/` §6.71a). The generation is bumped on allocation, so a
    /// handle that outlived its name is refused instead of answering about its
    /// replacement.
    generations: RefLock<BTreeMap<u32, u32>>,
    /// The hidden attribute inodes this mount has seen, by value hash.
    ///
    /// Sharing is a cache question, not a format one: the format can carry a
    /// value in one inode named by two entries (`i_ctime`/`i_version` hold the
    /// count, `docs/notes/` §3.52d) and `e2fsck -fn` accepts it, but nothing
    /// on disk indexes those inodes by value. This is that index for one
    /// mount, bounded by `MAX_CACHED_EA_INODES`.
    ea_inodes: RefLock<BTreeMap<u32, u32>>,
    /// How many live mappings of each number exist, and which of those
    /// numbers have lost their last name while still being mapped.
    ///
    /// This is the orphan list, reduced to what a mapping needs. Linux keeps
    /// an unlinked-but-open inode's table entry and blocks until the last
    /// reference goes; this driver reads a mapping the same way a descriptor
    /// does, so it has to keep the same promise, and `unlink` alone cannot
    /// know whether it may: a private file mapping is filled a page at a time,
    /// so it asks for pages long after `mmap` returned. Freeing the number at
    /// `unlink` let the next `create` take it, and a page the mapping had
    /// never touched then answered `ESTALE` from the incarnation check -
    /// `SIGSEGV` where Linux serves the mapped bytes
    /// (`docs/notes/06-process-management.md` §6.200).
    ///
    /// `pinned` counts the mappings; `orphaned` is the subset whose link count
    /// reached zero while that count was not. `ready` is the hand-off between
    /// the two contexts that cannot be one: releasing a mapping happens in
    /// `Drop`, which may run inside a process exit under the task table's own
    /// critical section and therefore must not do block I/O, so it only
    /// records. The next allocator call - which is in task context by
    /// construction - drains `ready` and does the freeing.
    pinned: RefLock<BTreeMap<u32, u32>>,
    orphaned: RefLock<alloc::collections::BTreeSet<u32>>,
    ready: RefLock<alloc::collections::BTreeSet<u32>>,
    /// Whether this filesystem was mounted read-only. It lives here, on the
    /// one piece of state every inode of the mount shares, because "read-only"
    /// is a property of the mount and not of a file - and because it has to be
    /// the same answer for every path into it.
    read_only: core::sync::atomic::AtomicBool,
    /// Whether the mount found a journal it could not replay.
    ///
    /// That answer is not `Super::must_read_only`: the superblock is the
    /// disk's claim, and this is what *this* mount found when it opened the
    /// log. It has to outlive a `remount,rw`, because the log is still the
    /// one nobody applied - only a fresh mount retries it (§3.61).
    recovery_failed: core::sync::atomic::AtomicBool,
    orphan_failed: core::sync::atomic::AtomicBool,
    /// Whether the running task is inside the journal's own write path.
    ///
    /// The journal's blocks are written straight to the device
    /// ([`Core::journal_transaction`]), so they never become cache-dirty and
    /// no write-back pass can move them; but the *home* blocks replay applies
    /// go through [`Core::update_block`], and a nested flush from there must
    /// not open a second transaction over the first one's blocks. Replay sets
    /// it too, for the same reason: applying a committed log with the journal
    /// on would log the log (§3.62).
    journaling: core::sync::atomic::AtomicBool,
    /// The one transaction the log can commit at a time ([`JournalGate`]).
    journal_gate: JournalGate,
    /// The journal inode's parsed shape and its first block, read once at mount.
    ///
    /// The writer asks for it from inside a write-back batch, where the batch's
    /// own claims may include the inode-table block that carries the record:
    /// re-reading it there would park on a claim only this task can end. The
    /// driver never writes the journal inode, so its shape is the mount's
    /// constant (§3.62).
    journal_meta: RefLock<Option<(InodeData, u64)>>,
    /// The journal's superblock block and parsed fields, once read from the
    /// device and after every transaction this mount commits.
    journal_head: RefLock<Option<JournalHead>>,
    /// Whether an operation is open on this mount, for the write path's fast
    /// check: false costs one atomic load, and true means the map below may
    /// hold the block being asked about.
    operation: core::sync::atomic::AtomicBool,
    /// The blocks one syscall operation edited, with the bytes it left there,
    /// in first-edit order, while that operation is open (`begin_operation`);
    /// `None` otherwise.
    ///
    /// The store's send-off is a write-back batch (§3.54), and a batch is one
    /// journal transaction only if nothing flushes between the edits. A multi-
    /// block operation therefore has to hold its own edits until it is done and
    /// then hand exactly them to one transaction (`end_operation`), or a pass
    /// that runs between the edits splits them across transactions - the torn
    /// rename whose states §3.80 measured. This is that hold.
    ///
    /// The bytes live here rather than in the cache's dirty set because the
    /// set is scanned by *any* flush, while these bytes may not reach the
    /// medium before the transaction that names them (§3.127). The map is
    /// authoritative for the operation's own reads, which is what makes a
    /// second edit build on the first even if the cache way was evicted and
    /// refilled with the medium's older bytes in between; the commit forgets
    /// every way still holding those older bytes once the home blocks are
    /// durable.
    edits: RefLock<Option<OperationEdits>>,
}

impl Core {
    /// A handle to the incarnation of `ino` that is current now.
    ///
    /// `self: &Arc<Self>` because a handle holds the mount alive: the inode
    /// cache and the generation table are the mount's, and a handle that
    /// outlived them would be asking a table that no longer exists.
    fn handle(self: &Arc<Self>, ino: u32) -> Arc<dyn Inode> {
        crate::sync::irq::with(|cs| {
            let generation = self.generation_of_locked(cs, ino);
            let mut inodes = self.inodes.borrow(cs).borrow_mut();
            // The cache holds **weak** handles: every handle holds `Arc<Core>`
            // to keep the mount's tables alive, so a strong cache would be a
            // reference cycle and a dropped mount would leak itself. Dead
            // entries are swept here, which is what keeps the map bounded by
            // live handles.
            inodes.retain(|_, cached| cached.strong_count() > 0);
            if let Some(cached) = inodes
                .get(&(ino, generation))
                .and_then(|weak| weak.upgrade())
            {
                return cached;
            }
            // A superseded incarnation can never be handed out again: every
            // read through it is already refused by `data()`'s generation
            // gate, so the only thing keeping it alive is this map. Dropping
            // it here is what makes this a **cache** - one live incarnation
            // per number, bounded by the inode count of the volume - rather
            // than a log of every incarnation the mount has lived through,
            // bounded by nothing at all.
            //
            // The bound matters on the shape that made it visible: `apk
            // upgrade` creates, renames and unlinks thousands of files
            // through one mount, and every reuse of a number is a new
            // incarnation, so a mount that never forgot one grew by an entry
            // per file for the machine's whole life (`docs/notes/` §6.202).
            //
            // Dropping the entry only drops *the cache's* reference. A caller
            // still holding the old handle keeps it, and what that caller
            // reads is the refusal the gate above already answers - which is
            // exactly the contract `a_recycled_inode_number_refuses_the_old_
            // handle` pins.
            // Only this one number's entries are examined, not the whole
            // map: a mount with fifty thousand inodes would otherwise pay a
            // scan of all of them on every handle it mints, and the entries
            // that need forgetting are by construction the keys that share
            // this `ino`.
            let stale: alloc::vec::Vec<(u32, u32)> = inodes
                .range((ino, 0)..=(ino, u32::MAX))
                .map(|(&key, _)| key)
                .filter(|&(_, cached_generation)| cached_generation != generation)
                .collect();
            for key in stale {
                inodes.remove(&key);
            }
            let inode = Arc::new(Ext4Ino {
                xattrs: Ext4Xattrs {
                    fs: self.clone(),
                    ino,
                },
                fs: self.clone(),
                ino,
                generation,
                read_end: core::sync::atomic::AtomicU64::new(0),
            });
            inodes.insert(
                (ino, generation),
                Arc::downgrade(&inode) as alloc::sync::Weak<dyn Inode>,
            );
            inode
        })
    }

    /// The generation a fresh handle for `ino` carries.
    ///
    /// An inode the mount has never handed out starts at 0. There is no
    /// on-disk generation to read: ext2's inode records carry no such word
    /// (ext4's `i_version`/`i_generation` are not what this driver reads, and
    /// reading one would be a format change, not a rename), so the counter is
    /// the mount's own memory - which is exactly the lifetime the question
    /// needs, since a handle cannot outlive the mount that made it either.
    /// The generation `ino` is at now, for a handle asking whether it is still
    /// the current incarnation of its number.
    fn generation_of(&self, ino: u32) -> u32 {
        crate::sync::irq::with(|cs| self.generation_of_locked(cs, ino))
    }

    fn generation_of_locked(&self, cs: mpos_irq::Cs<'_>, ino: u32) -> u32 {
        let mut gens = self.generations.borrow(cs).borrow_mut();
        *gens.entry(ino).or_insert(0)
    }

    /// How many inode handles the mount is caching right now.
    ///
    /// Not used by the driver: it exists so a test can ask whether the cache
    /// is bounded, which is a question about what the mount holds rather than
    /// about any one read.
    #[cfg(test)]
    fn cached_handles(&self) -> usize {
        crate::sync::irq::with(|cs| {
            self.inodes
                .borrow(cs)
                .borrow()
                .values()
                .filter(|cached| cached.strong_count() > 0)
                .count()
        })
    }

    /// How many inode numbers the mount is remembering the incarnation of.
    #[cfg(test)]
    fn generation_entries(&self) -> usize {
        crate::sync::irq::with(|cs| self.generations.borrow(cs).borrow().len())
    }

    /// One more mapping of `ino` is alive; from now on `unlink` may not free
    /// the number.
    fn pin_number(&self, ino: u32) {
        crate::sync::irq::with(|cs| {
            let mut pinned = self.pinned.borrow(cs).borrow_mut();
            *pinned.entry(ino).or_insert(0) += 1;
        });
    }

    /// One mapping of `ino` went away. If no name was left and this was the
    /// last mapping, the number joins the ready set and the next allocator
    /// call frees it.
    ///
    /// Memory only, for the reason [`crate::vfs::Inode::release_number`] gives.
    fn unpin_number(&self, ino: u32) {
        crate::sync::irq::with(|cs| {
            let last = {
                let mut pinned = self.pinned.borrow(cs).borrow_mut();
                match pinned.get_mut(&ino) {
                    Some(count) => {
                        *count = count.saturating_sub(1);
                        if *count == 0 {
                            pinned.remove(&ino);
                            true
                        } else {
                            false
                        }
                    }
                    // An unpin without a pin is a defect in the caller, not a
                    // reason to free a number that somebody may still be
                    // reading: the conservative answer is to do nothing.
                    None => false,
                }
            };
            if !last {
                return;
            }
            let orphaned = self.orphaned.borrow(cs).borrow_mut();
            let was_orphaned = orphaned.contains(&ino);
            drop(orphaned);
            if was_orphaned {
                self.orphaned.borrow(cs).borrow_mut().remove(&ino);
                self.ready.borrow(cs).borrow_mut().insert(ino);
            }
        });
    }

    /// Free every number whose last mapping went while its last name was
    /// already gone.
    ///
    /// Called from the allocator, which is task context, so the block I/O this
    /// needs is legal here in a way it never was in `Drop`. Returns nothing:
    /// a caller that is about to allocate has no use for the list, and one
    /// that is not will simply try again next time.
    pub(crate) fn drain_ready(&self) {
        let pending: Vec<u32> = crate::sync::irq::with(|cs| {
            let mut ready = self.ready.borrow(cs).borrow_mut();
            if ready.is_empty() {
                return Vec::new();
            }
            core::mem::take(&mut *ready).into_iter().collect()
        });
        for ino in pending {
            self.free_inode(ino);
        }
    }

    /// Whether a mapping of `ino` still exists, which `unlink` asks before it
    /// frees.
    fn is_pinned(&self, ino: u32) -> bool {
        crate::sync::irq::with(|cs| self.pinned.borrow(cs).borrow().contains_key(&ino))
    }

    /// Note that `ino` has lost its last name while it is still held, so the
    /// free waits for the last holder.
    fn mark_orphaned(&self, ino: u32) {
        crate::sync::irq::with(|cs| {
            self.orphaned.borrow(cs).borrow_mut().insert(ino);
        });
    }

    /// The other half: `ino` has a name again, so its holder's release must not
    /// free it. [`crate::vfs::Inode::link`] calls this, which is Linux's
    /// `ext4_orphan_del`.
    ///
    /// The pair has to be exact or the release frees the wrong thing: a number
    /// noted here and not un-noted is an inode that stays allocated for ever
    /// once its last holder goes, and a number freed here while its entry still
    /// stands is an inode whose blocks are handed out under a live name.
    fn unnote_orphaned(&self, ino: u32) {
        crate::sync::irq::with(|cs| {
            self.orphaned.borrow(cs).borrow_mut().remove(&ino);
        });
    }

    /// Start a new incarnation of `ino`: called where an inode number is
    /// handed back to the allocator, so every handle made before this call is
    /// refused from now on.
    fn bump_generation(&self, ino: u32) {
        crate::sync::irq::with(|cs| {
            let mut gens = self.generations.borrow(cs).borrow_mut();
            let entry = gens.entry(ino).or_insert(0);
            // Wrapping at `u32::MAX` is not a practical hazard (it would take
            // four billion reuses of one number between two reads), but a
            // collision there would be the same defect again, so the counter
            // stops one short of the wrap and keeps counting from 1.
            *entry = if *entry == u32::MAX { 1 } else { *entry + 1 };
        });
    }

    /// Refuse a write to a filesystem mounted read-only.
    ///
    /// `mount -o ro` is a promise the filesystem keeps, not a hint: an
    /// initramfs mounts the root it has not yet trusted this way, and a
    /// kernel that accepted the flag and then wrote anyway would be lying
    /// about the one thing the caller asked for.
    fn writable(&self) -> VfsResult<()> {
        if self.read_only.load(core::sync::atomic::Ordering::Relaxed) {
            return Err(VfsError::ReadOnly);
        }
        Ok(())
    }

    fn set_read_only(&self, read_only: bool) {
        // A filesystem that must be read-only stays that way however it was
        // mounted: `mount -o remount,rw` cannot promise what the on-disk
        // format cannot keep - and a log this mount could not replay is the
        // same promise, for this mount's lifetime.
        // A successful replay retires the `needs_recovery` half of the
        // format's claim, so the mode recomputes from what a write can no
        // longer fix: the inline-data conversion this driver does not write,
        // a superblock checksum it cannot trust, and a log this mount could
        // not replay (§3.61).
        self.read_only.store(
            read_only
                || !self.sb.metadata_csum_ok
                || self
                    .recovery_failed
                    .load(core::sync::atomic::Ordering::Relaxed)
                || self
                    .orphan_failed
                    .load(core::sync::atomic::Ordering::Relaxed),
            core::sync::atomic::Ordering::Relaxed,
        );
    }

    fn mount(dev: Arc<dyn BlockDev>) -> Result<Core, &'static str> {
        // The superblock sits at byte 1024 and is 1024 bytes long, so a device
        // shorter than two KiB cannot hold one - and reading past the end of a
        // real disk is a request the block driver answers by refusing the
        // mount loudly rather than quietly. Ask the question before the read.
        if dev.capacity_sectors() * 512 < SUPERBLOCK_AT + SUPERBLOCK_BYTES as u64 {
            return Err("device is too small to hold a filesystem");
        }
        // The superblock is read before the cache exists: the cache's slot
        // size is one of the things it decides.
        let mut bytes = [0u8; SUPERBLOCK_BYTES];
        dev.read_at(SUPERBLOCK_AT, &mut bytes);
        let sb = Super::parse(&bytes)?;
        // The format has just decided the mount's mode; if the journal is
        // dirty the mount below replays it before the volume is handed out.
        // A journal this driver could not replay stays read-only, and says so
        // there - the mode the caller asked for is decided after the attempt.
        let block_size = 1024usize << sb.log_block_size;
        // The device decides how large a filesystem may be. `s_blocks_count` is
        // disk data, and it is the bound every later block number is believed
        // against - so a volume claiming more blocks than the disk holds would
        // not just be lying about itself, it would quietly make every pointer
        // inside it pass a check that had stopped meaning anything. Linux
        // refuses at mount for the same reason.
        //
        // `SECTOR` is the unit `BlockDev` speaks in: the trait's offsets are
        // multiples of 512 bytes, whatever a device's own geometry says.
        const SECTOR: u64 = 512;
        sb.blocks_count
            .checked_mul(block_size as u64)
            .filter(|claimed| *claimed <= dev.capacity_sectors() * SECTOR)
            .ok_or("ext4 is larger than the device it sits on")?;
        // A volume that ends at or before its own first data block holds
        // nothing, and the group count below subtracts it.
        if sb.blocks_count <= u64::from(sb.first_data_block) {
            return Err("ext4 ends before its first data block");
        }
        let groups =
            (sb.blocks_count - sb.first_data_block as u64).div_ceil(sb.blocks_per_group as u64);
        let groups = u32::try_from(groups)
            .map_err(|_| "ext4 has more groups than this driver can address")?;
        let core = Core {
            // The mount starts in the mode the format can honour: a journal
            // nobody maintains and a volume that never recorded a clean
            // unmount are both readable, and a caller that asked for
            // read-write gets told no by the first write rather than by a
            // mount that refuses to see the disk.
            read_only: core::sync::atomic::AtomicBool::new(sb.must_read_only),
            recovery_failed: core::sync::atomic::AtomicBool::new(false),
            orphan_failed: core::sync::atomic::AtomicBool::new(false),
            journaling: core::sync::atomic::AtomicBool::new(false),
            journal_gate: JournalGate::new(),
            journal_meta: RefLock::new(None),
            journal_head: RefLock::new(None),
            operation: core::sync::atomic::AtomicBool::new(false),
            edits: RefLock::new(None),
            dev,
            sb,
            groups,
            cache: RefLock::new(Cache::new()),
            inodes: RefLock::new(BTreeMap::new()),
            generations: RefLock::new(BTreeMap::new()),
            ea_inodes: RefLock::new(BTreeMap::new()),
            pinned: RefLock::new(BTreeMap::new()),
            orphaned: RefLock::new(alloc::collections::BTreeSet::new()),
            ready: RefLock::new(alloc::collections::BTreeSet::new()),
        };
        // Checksummed volumes are verified at mount, the way the kernel's
        // initial-group-descriptor check is: a descriptor table whose own
        // numbers do not add up means the disk is not what it claims to be,
        // and no later read of a block pointer can be trusted through it.
        // (A descriptor or bitmap half left at zero is treated as
        // "not yet filled in" - lazy forms of `mke2fs` leave exactly that,
        // and every tool exempts it.) The free counts are checked even on a
        // volume with no checksums at all: they are plain fields, and a
        // count that disagrees with its bitmap is the state a crash between
        // two writes leaves - e2fsck calls it `组 #0 的可用 inode 计数错误`
        // (§3.67).
        core.verify_group_descriptors()?;
        // A journal whose `s_start` is not zero holds committed transactions
        // the volume's owner asked to survive a crash. Replay runs before the
        // mount is handed out: a volume that needs it is only writable once
        // it has been done, and a replay this driver cannot read leaves the
        // volume readonly - answering EROFS is honest; writing over a log
        // nobody applied is not (§3.61).
        if core.sb.has_journal {
            if let Some(record) = core.inode_record(8) {
                let data = InodeData::parse(&record);
                if data.size > 0
                    && data.flags & INODE_EXTENTS_FL != 0
                    && let Some(first) = core.extent_lookup(&data, 0)
                {
                    crate::sync::irq::with(|cs| {
                        *core.journal_meta.borrow(cs).borrow_mut() = Some((data, first));
                    });
                }
            }
            // `replay_journal` takes the transaction gate and marks the task
            // as inside the log's write path itself.
            let replayed = core.replay_journal();
            match replayed {
                Ok(()) => {
                    let writable = core.sb.metadata_csum_ok;
                    core.read_only
                        .store(!writable, core::sync::atomic::Ordering::Relaxed);
                }
                Err(reason) => {
                    core.recovery_failed
                        .store(true, core::sync::atomic::Ordering::Relaxed);
                    core.read_only
                        .store(true, core::sync::atomic::Ordering::Relaxed);
                    #[cfg(target_os = "none")]
                    crate::console::print_args(format_args!(
                        "ext4: journal replay failed ({reason}); mounted read-only\n"
                    ));
                    #[cfg(not(target_os = "none"))]
                    let _ = reason;
                }
            }
        }
        // The classic orphan list (`s_last_orphan`) is the older shape of the
        // same job: one inode number in the superblock, each inode's `i_dtime`
        // naming the next. Released after the orphan file, and a list that
        // cannot be trusted keeps the volume read-only exactly as a failed
        // file cleanup does (§3.71).
        if core.sb.last_orphan != 0 {
            match core.clean_orphan_list() {
                Ok(()) => {}
                Err(_reason) => {
                    core.orphan_failed
                        .store(true, core::sync::atomic::Ordering::Relaxed);
                    core.read_only
                        .store(true, core::sync::atomic::Ordering::Relaxed);
                    #[cfg(target_os = "none")]
                    crate::console::print_args(format_args!(
                        "ext4: orphan-list cleanup failed; mounted read-only\n"
                    ));
                }
            }
        }
        // Orphan-file cleanup runs after any journal replay, the order Linux
        // mounts in: the log may be the transaction that left an inode on the
        // orphan file, and once it is applied every entry is releasable. A
        // volume whose orphan file cannot be read or whose entry names an
        // inode that is still linked keeps its entries and mounts read-only -
        // the same shape the journal's failed replay takes (§3.70).
        if core.sb.orphan_present {
            match core.clean_orphan_file() {
                Ok(()) => {}
                Err(_reason) => {
                    core.orphan_failed
                        .store(true, core::sync::atomic::Ordering::Relaxed);
                    core.read_only
                        .store(true, core::sync::atomic::Ordering::Relaxed);
                    #[cfg(target_os = "none")]
                    crate::console::print_args(format_args!(
                        "ext4: orphan-file cleanup failed; mounted read-only\n"
                    ));
                }
            }
        }
        Ok(core)
    }

    /// Release the classic orphan list: `s_last_orphan` names an inode, that
    /// inode's `i_dtime` names the next, and zero ends the list (§3.71).
    ///
    /// e2fsck's own repair is the referee: on a crafted chain naming two
    /// unlinked inodes it prints `正在清除孤立的 inode 13 (...)` / `14 (...)`,
    /// frees them (mode kept, links/size/blocks zero, deletion time set),
    /// clears `s_last_orphan` and exits 0. The same two refusals the file
    /// cleanup makes apply here - an entry that names a live inode, or a list
    /// that loops or leaves the volume, is a contradiction rather than a
    /// stale record, so the cleanup stops and the mount stays read-only.
    fn clean_orphan_list(&self) -> Result<(), &'static str> {
        let mut current = self.sb.last_orphan;
        let mut visited = alloc::collections::BTreeSet::new();
        while current != 0 {
            if current >= self.sb.inodes_count {
                return Err("the orphan list names an inode outside the volume");
            }
            if !visited.insert(current) {
                return Err("the orphan list loops");
            }
            let rec = self
                .inode_record(current)
                .ok_or("the orphan list names an inode that is not on the volume")?;
            let orphan = InodeData::parse(&rec);
            if orphan.mode == 0 {
                return Err("the orphan list names an inode that was never used");
            }
            if orphan.links != 0 {
                return Err("the orphan list names an inode that is still linked");
            }
            let next = orphan.dtime;
            self.free_inode(current);
            current = next;
        }
        let (sb_block, sb_off) = (self.sb.sb_block, self.sb.sb_off);
        let cleared = self.update_block(sb_block, |page| {
            set32(page, sb_off + 232, 0);
            if self.sb.has_metadata_csum {
                set32(
                    page,
                    sb_off + 1020,
                    csum::sb_csum(&page[sb_off..sb_off + 1020]),
                );
            }
            true
        });
        if !cleared {
            return Err("the orphan list's head word could not be cleared");
        }
        self.barrier();
        Ok(())
    }

    /// Release the inodes the orphan file names, clear its entries and clear
    /// the feature bit that said it was dirty (§3.70).
    ///
    /// The file is read block by block through the extent tree; each block
    /// must be well formed (magic, and the CRC the volume's checksum feature
    /// promises), each entry must name an inode of this volume that really is
    /// orphan-shaped - mode set, link count zero - and is freed through the
    /// ordinary `free_inode`, which also gives back its xattr storage. An
    /// entry naming a live inode refuses the whole cleanup: that is not a
    /// stale record but a contradiction, and freeing a linked inode would
    /// lose a name. Blocks are cleared after their entries are released, and
    /// the superblock's `orphan_present` is cleared last, so a crash mid-way
    /// leaves a smaller, still-true job for the next mount instead of a
    /// volume that looks clean while it is not.
    fn clean_orphan_file(&self) -> Result<(), &'static str> {
        const MAX_ORPHAN: u64 = 64 * 1024 * 1024;
        let ino = self.sb.orphan_file_ino;
        let record = self
            .inode_record(ino)
            .ok_or("the orphan file's inode is not on the volume")?;
        let data = InodeData::parse(&record);
        if data.size == 0 || data.size > MAX_ORPHAN {
            return Err("the orphan file's size is outside what this driver cleans");
        }
        if data.flags & INODE_EXTENTS_FL == 0 {
            return Err("the orphan file's inode is not extent-mapped");
        }
        if !self.extent_tree_ok(ino, &data) {
            return Err("the orphan file's extent tree does not match its checksums");
        }
        let block_size = self.block_size();
        let size = usize::try_from(data.size).map_err(|_| "the orphan file is too large")?;
        if size % block_size != 0 {
            return Err("the orphan file's size is not whole blocks");
        }
        let seed = if self.sb.has_metadata_csum {
            Some(self.sb.csum_seed)
        } else {
            None
        };
        let generation = data.generation;
        for logical in 0..(size / block_size) as u64 {
            let physical = self
                .extent_lookup(&data, logical)
                .ok_or("the orphan file has a hole")?;
            if !self.block_is_live(physical) {
                return Err("the orphan file names a block outside the filesystem");
            }
            let mut block = alloc::vec![0u8; block_size];
            self.read_bytes(physical, 0, &mut block);
            let mut entries = alloc::vec::Vec::new();
            if !mpos_ext4::orphan::inodes(&block, seed, ino, generation, physical, &mut entries) {
                return Err("the orphan file has a block that is not well formed");
            }
            for entry in entries {
                if entry == 0 || entry >= self.sb.inodes_count || entry == ino {
                    return Err("the orphan file names an inode outside itself");
                }
                let rec = self
                    .inode_record(entry)
                    .ok_or("the orphan file names an inode that is not on the volume")?;
                let orphan = InodeData::parse(&rec);
                if orphan.mode == 0 {
                    // Already released before a crash; the entry is stale and
                    // clearing it is all that is left.
                    continue;
                }
                if orphan.links != 0 {
                    return Err("the orphan file names an inode that is still linked");
                }
                self.free_inode(entry);
            }
            let cleared = self.update_block(physical, |page| {
                mpos_ext4::orphan::clear(page, seed, ino, generation, physical);
                true
            });
            if !cleared {
                return Err("the orphan file's block went away mid-cleanup");
            }
        }
        let (sb_block, sb_off) = (self.sb.sb_block, self.sb.sb_off);
        let cleared = self.update_block(sb_block, |page| {
            let ro = le32(page, sb_off + 100) & !mpos_ext4::superblock::ROCOMPAT_ORPHAN_PRESENT;
            set32(page, sb_off + 100, ro);
            if self.sb.has_metadata_csum {
                set32(
                    page,
                    sb_off + 1020,
                    csum::sb_csum(&page[sb_off..sb_off + 1020]),
                );
            }
            true
        });
        if !cleared {
            return Err("the superblock's orphan_present word could not be cleared");
        }
        self.barrier();
        Ok(())
    }

    /// The journal's bytes, read through inode 8's extent tree (§3.61).
    ///
    /// The journal is an ordinary extent-mapped file: its blocks are found
    /// exactly the way a program's are, and the block cache serves them.
    /// The size is capped because a corrupted `i_size` must not make the
    /// mount allocate until the allocator panics (AGENTS.md's worst-case
    /// rule), and the whole file is read here because replay needs the log in
    /// order, not the blocks in whatever order a cursor visits them.
    fn read_journal(&self) -> Result<(alloc::vec::Vec<u8>, InodeData), &'static str> {
        const MAX_JOURNAL: u64 = 64 * 1024 * 1024;
        let record = self
            .inode_record(8)
            .ok_or("the journal inode is not on the volume")?;
        let data = InodeData::parse(&record);
        if data.size == 0 || data.size > MAX_JOURNAL {
            return Err("the journal's size is outside what this driver replays");
        }
        if data.flags & INODE_EXTENTS_FL == 0 {
            return Err("the journal inode is not extent-mapped");
        }
        if !self.extent_tree_ok(8, &data) {
            return Err("the journal's extent tree does not match its checksums");
        }
        let block_size = self.block_size();
        let size = usize::try_from(data.size).map_err(|_| "the journal is too large")?;
        if size % block_size != 0 {
            return Err("the journal's size is not whole blocks");
        }
        let mut bytes = alloc::vec![0u8; size];
        for logical in 0..(size / block_size) as u64 {
            let physical = self
                .extent_lookup(&data, logical)
                .ok_or("the journal has a hole")?;
            if !self.block_is_live(physical) {
                return Err("the journal names a block outside the filesystem");
            }
            let at = logical as usize * block_size;
            self.read_bytes(physical, 0, &mut bytes[at..at + block_size]);
        }
        Ok((bytes, data))
    }

    /// Replay the journal's committed transactions, then checkpoint it.
    ///
    /// The order is the one the crash rule asks for (§3.53): each write is
    /// applied to its block, the batch reaches the device (`flush_all` plus
    /// the device's own flush), and only then is the journal's `s_start`
    /// cleared - so a crash between the writes and the checkpoint replays the
    /// same committed transactions again, which is idempotent, instead of
    /// losing them. The next `s_sequence` is the measured `+2` (what e2fsck
    /// writes; the derivation is not measured and is named, §3.60).
    fn replay_journal(&self) -> Result<(), &'static str> {
        // The mount is the first transaction the log sees, and it runs under
        // the same one-at-a-time rule the writer does: without the gate a
        // later transaction could overwrite the descriptor this replay is
        // walking. It also marks the replaying task as inside the log's own
        // write path, because its home-block writes go through the cache.
        let _gate = self.journal_gate.acquire();
        self.journaling.store(true, Ordering::SeqCst);
        let replayed = self.replay_journal_locked();
        // Replay writes the head through the block cache, so the parsed copy
        // taken while reading the log is stale from here on.
        crate::sync::irq::with(|cs| {
            *self.journal_head.borrow(cs).borrow_mut() = None;
        });
        self.journaling.store(false, Ordering::SeqCst);
        replayed
    }

    fn replay_journal_locked(&self) -> Result<(), &'static str> {
        // Read only the head first. `read_journal` allocates and reads the
        // whole log (up to 64 MiB), and a clean volume - every boot whose
        // last one ended in a checkpoint - has nothing for it. This is the
        // difference between a mount that reads one block and one that reads
        // sixteen thousand for nothing.
        let (data, superblock) = self.journal_shape()?;
        if superblock.start != 0 {
            let (bytes, _) = self.read_journal()?;
            let block_size = self.block_size();
            let blocks: alloc::vec::Vec<&[u8]> = bytes.chunks_exact(block_size).collect();
            let plan =
                mpos_ext4::journal::plan(&blocks, &superblock, &self.sb.uuid, self.sb.has_64bit)
                    .ok_or("the journal is not a log this driver can replay")?;
            let mut scratch = alloc::vec![0u8; block_size];
            let applied = mpos_ext4::journal::apply(&plan, &mut scratch, |block, data| {
                if data.len() > block_size || !self.block_is_live(block) {
                    return false;
                }
                self.update_block(block, |page| {
                    page[..data.len()].copy_from_slice(data);
                    true
                })
            });
            if !applied {
                return Err("a journal write could not be applied");
            }
            // The home blocks reach the medium before the log is declared
            // clean: the same phase order the writer takes (§3.127). Without
            // the device flush here, a crash could keep the checkpoint and
            // lose the very writes it checkpointed.
            self.flush_all();
            let _ = self.dev.flush();
            let start_block = self
                .extent_lookup(&data, 0)
                .ok_or("the journal has no first block")?;
            // Replay names the next transaction after every committed one it
            // walked (`plan.next_sequence`), plus the measured `+1` offset the
            // e2fsprogs replay leaves (a single transaction's `1` reads back
            // `3`).
            let next = plan.next_sequence.wrapping_add(1);
            self.update_block(start_block, |page| {
                page[24..28].copy_from_slice(&next.to_be_bytes());
                page[28..32].copy_from_slice(&0u32.to_be_bytes());
                true
            });
            self.flush_all();
            let _ = self.dev.flush();
        }
        // A `needs_recovery` bit with no transaction left to apply is the
        // state a completed recovery leaves behind: clear it, or a later
        // e2fsck looks for a log this mount has already checkpointed. It is
        // written after any replay, in the same batch as the checkpoint. A
        // volume whose checksum this driver cannot recompute is left alone -
        // it mounts read-only, and writing its superblock would be the guess
        // that mode exists to refuse.
        if self.sb.metadata_csum_ok {
            let cleared = self.update_block(self.sb.sb_block, |page| {
                let at = self.sb.sb_off;
                if at + 96 + 4 > page.len() {
                    return false;
                }
                let incompat = le32(page, at + 96);
                if incompat & INCOMPAT_RECOVER == 0 {
                    return false;
                }
                set32(page, at + 96, incompat & !INCOMPAT_RECOVER);
                if self.sb.has_metadata_csum {
                    let csum = csum::sb_csum(&page[at..at + 1020]);
                    set32(page, at + 1020, csum);
                }
                true
            });
            if cleared {
                self.flush_all();
            }
        }
        let _ = self.dev.flush();
        Ok(())
    }

    fn block_size(&self) -> usize {
        1024 << self.sb.log_block_size
    }

    /// How much `i_blocks` grows for one block. Everywhere in the format it is
    /// counted in 512-byte sectors, except on an inode marked `huge_file`,
    /// which counts filesystem blocks - the same quantity in a different unit,
    /// and the one mistake that makes `stat` report a file eight times its
    /// size on a 4 KiB filesystem.
    /// Whether `block` is a block this volume has.
    ///
    /// The one question every block number read off the disk has to answer
    /// before it is used, and the reason it is asked where the number is
    /// *decoded* rather than where it is consumed is that only the decoding
    /// site knows what to do about a refusal: a directory entry's answer is
    /// "no such file", an extent's is "this tree is corrupt", the allocator's
    /// is "not this group". By the time a number reaches the cache it has
    /// usually passed through code with no error channel at all.
    fn block_is_live(&self, block: u64) -> bool {
        block < self.sb.blocks_count
    }

    fn block_units(&self, flags: u32) -> u32 {
        // §3.89: on `bigalloc` every allocation is a whole cluster and
        // `i_blocks` is charged for the unit, not the blocks inside it - a
        // 15-byte file on a 16-block-cluster volume measured `Blockcount 32`
        // (512-byte sectors). A huge-file inode counts filesystem blocks
        // instead of sectors, so its cluster costs `ratio` there.
        let ratio = self.sb.blocks_per_cluster();
        if flags & INODE_HUGE_FILE_FL != 0 {
            ratio
        } else {
            ratio * (self.block_size() / 512) as u32
        }
    }

    /// Move an inode's `i_blocks` (at 28) by a signed count in the inode's own
    /// unit, refusing rather than underflowing. Every charge the xattr paths
    /// make - a block, a hidden inode's sectors - goes through here so the
    /// arithmetic has one shape.
    fn net_blocks(rec: &mut [u8], delta: i64) -> bool {
        let before = le32(rec, 28) as i64;
        let Some(after) = before.checked_add(delta) else {
            return false;
        };
        if after < 0 || after > u32::MAX as i64 {
            return false;
        }
        set32(rec, 28, after as u32);
        true
    }

    /// Whether an inode maps its data with an extent tree. It is the inode's
    /// own flag, not the filesystem's feature: an image converted from ext2
    /// can hold both shapes side by side, and the inode is the only thing
    /// that says which one it is.
    fn is_extent_mapped(&self, data: &InodeData) -> bool {
        data.flags & INODE_EXTENTS_FL != 0
    }

    // ---- cache primitives ----
    //
    // The rule every one of them keeps: **no borrow of the cache spans a
    // device call.** A transfer parks its task, and a borrow held across a
    // park is the `RefCell already borrowed` a second task dies of. A miss
    // is therefore a *claim*: the slot is taken out of eviction's reach, the
    // scratch is taken out of the cache, the borrow ends, the device works,
    // and the bytes land under a fresh borrow. A block someone else's claim
    // is already carrying is waited for, not read twice - the buffer lock
    // Linux carries as `BH_Lock`.

    /// Run `f` on `block`'s page, resident by the time it runs.
    ///
    /// [`Self::ensure_block`] is the whole of the work - the wait, the
    /// claim, the device call - and this is the copy-out under the borrow
    /// that follows it. On one core the block is where the ensure left it
    /// (nothing between the two yields); on several it is not, because every
    /// way of the set may be clean and ready and a miss on another core takes
    /// one as `victim` in the gap - hence the retry below
    /// (`docs/notes/` §3.124).
    fn cached_block<R>(&self, block: u64, f: impl FnOnce(&[u8]) -> R) -> R {
        // The operation owner reads its own uncommitted bytes first: they live
        // in its map, and the cache way may have been evicted and refilled with
        // the old bytes while the operation was open (§3.127). Every other
        // reader sees the committed state, which is what the gate is for.
        if self.editing_here() && self.has_operation_block(block) {
            let mut bytes = alloc::vec![0u8; self.block_size()];
            // The copy is the point, not the answer: `has_operation_block`
            // already answered true, so a false here would mean the map was
            // drained between the two questions - impossible while this task
            // owns the gate. The zero buffer is never a valid base for `f`:
            // asking the question inside a `debug_assert!` let a release
            // build strip the copy and zero every block an operation edited
            // (measured on the aarch64 root, §3.127).
            if self.read_operation_block(block, &mut bytes) {
                return f(&bytes);
            }
            // Fall through to the committed bytes rather than answer with a
            // block of zeros if that invariant is ever broken.
        }
        // `f` is `FnOnce` and runs exactly once, on a slot still holding
        // `block`: a retry did not copy anything out.
        enum Step<R> {
            Done(R),
            /// The block was evicted between `ensure_block` and this borrow.
            Retry,
        }
        let mut f = Some(f);
        loop {
            self.ensure_block(block);
            // Test-only: take the clean ready way out between the ensure and
            // the borrow, the state a miss on another core leaves when it
            // chooses this block's way as `victim`. The retry below must read
            // the block again instead of panicking (`docs/notes/` §3.124).
            #[cfg(test)]
            if take_evict_before_copy(block) {
                crate::sync::irq::with(|cs| {
                    self.cache.borrow(cs).borrow_mut().evict_for_test(block);
                });
            }
            let step = crate::sync::irq::with(|cs| {
                let mut cache = self.cache.borrow(cs).borrow_mut();
                // `ensure_block` returning does not make the block its caller's:
                // every way of the set may be clean and ready, and a miss on
                // **another core** for a different block of the same set takes
                // one as `victim` between the ensure's borrow and this one. One
                // core cannot see it (nothing between the two yields, which is
                // what the old `expect` was written from); four did - the live
                // panic `ensure_block left the block resident` while `rustup`
                // unpacked on the installed image (`docs/notes/` §3.124). The
                // write door has always re-derived here (`Retry` in
                // `write_block`); this is the read door catching up. The read
                // itself is inside this borrow, so nothing can evict the block
                // between the check and the copy-out.
                let Some(at) = cache.ready(block) else {
                    return Step::Retry;
                };
                // The hit is dated, or "least recently used" would be "first
                // loaded" and the hot block would lose to a scan - the read
                // count the cache's own tests pin starts with this line.
                cache.touch(at);
                let f = f.take().expect("the copy-out runs once");
                Step::Done(f(cache.page(at)))
            });
            match step {
                Step::Done(answer) => return answer,
                Step::Retry => continue,
            }
        }
    }

    /// Make `block` resident, whatever it takes. The wait conditions read
    /// the cache through their own borrow, which is the ordinary case.
    fn ensure_block(&self, block: u64) {
        self.ensure_block_mode(block, false);
    }

    /// Make `block` resident with a zero-filled slot and no device read: the
    /// state a block the allocator just handed out has, whose previous
    /// contents are not part of any file that maps it now.
    fn ensure_block_zeroed(&self, block: u64) {
        self.ensure_block_mode(block, true);
    }

    fn ensure_block_mode(&self, block: u64, zero: bool) {
        enum Step {
            Ready,
            /// Someone else's claim: park on it, naming the way it holds.
            Wait(usize),
            /// The fill scratch is out with another claim: park on that, with
            /// the site the reading needs (re-entry or plain contention).
            WaitScratch(u8),
            /// No free way in the block's set - every way is carrying a
            /// claim. Unreachable while the two scratches are all the claims
            /// there can be, and answered honestly anyway.
            WaitSet,
            /// No free way because the ways are **dirty**: the answer is a
            /// write-back, not a wait. A dirty way's owner is not a task that
            /// will wake anyone, so parking on the set would hang (§3.37).
            NeedsFlush,
            /// Our claim: read the device into it, outside every borrow.
            Go(cache::FillClaim),
        }
        loop {
            let mut released = Vec::new();
            let step = crate::sync::irq::with(|cs| {
                let mut cache = self.cache.borrow(cs).borrow_mut();
                if cache.forget_abandoned() {
                    // The heartbeat's mirror is written from the cache after a
                    // give-back, or the instrument goes on reporting a claim
                    // nobody holds (`docs/notes/` §7 R.9).
                    mirror_from(&cache);
                }
                released = cache.take_released();
                if cache.ready(block).is_some() {
                    return Step::Ready;
                }
                if let Some(at) = cache.loading(block) {
                    return Step::Wait(at);
                }
                if cache.fill_busy() {
                    return Step::WaitScratch(scratch_site());
                }
                match cache.begin_fill(block, self.block_size()) {
                    Some(claim) => {
                        cache.own_fill(claim_park::owner(), claim.at());
                        note_fill_begin();
                        Step::Go(claim)
                    }
                    None if cache.set_blocked_by_dirty(block) => Step::NeedsFlush,
                    None => Step::WaitSet,
                }
            });
            // Outside every lock, the way every wake is handed - the give-back's
            // waiters included, which is the half that makes a reclaim a recovery
            // rather than a leak (`docs/notes/03-filesystem.md` §3.40).
            claim_park::wake(released);
            match step {
                Step::Ready => return,
                Step::Wait(at) => {
                    claim_park::wait(
                        SLOT_WAIT,
                        || !self.with_cache(|cache| cache.loading(block).is_some()),
                        || self.with_cache_mut(|cache| cache.wait_on(at, claim_park::me())),
                    );
                }
                Step::WaitScratch(site) => {
                    claim_park::wait(
                        site,
                        || !self.with_cache(|cache| cache.fill_busy()),
                        || self.with_cache_mut(|cache| cache.wait_for_claim(claim_park::me())),
                    );
                }
                Step::NeedsFlush => {
                    if self.flush_blocking(block, 1) == 0 {
                        claim_park::wait(
                            SET_WAIT,
                            || !self.with_cache(|cache| cache.set_in_flight(block)),
                            || self.with_cache_mut(|cache| cache.wait_for_claim(claim_park::me())),
                        );
                    }
                }
                Step::WaitSet => {
                    claim_park::wait(
                        SET_WAIT,
                        || !self.with_cache(|cache| cache.set_in_flight(block)),
                        || self.with_cache_mut(|cache| cache.wait_for_claim(claim_park::me())),
                    );
                }
                Step::Go(mut claim) => {
                    let me = claim_park::me();
                    note_fill_owner(Some(me.0));
                    mirror_scratch(true, false);
                    if zero {
                        let woken = crate::sync::irq::with(|cs| {
                            let mut cache = self.cache.borrow(cs).borrow_mut();
                            cache.end_fill_zero(claim)
                        });
                        note_fill_end();
                        note_fill_owner(None);
                        mirror_scratch(false, false);
                        claim_park::wake(woken);
                        return;
                    }
                    // A block with a committed journal transaction not yet
                    // checkpointed home has newer bytes than the device holds:
                    // fill from that pending copy instead of reading the older
                    // home block back.
                    if let Some(bytes) = self.pending_block(block)
                        && bytes.len() == claim.scratch_mut().len()
                    {
                        claim.scratch_mut().copy_from_slice(&bytes);
                        let woken = crate::sync::irq::with(|cs| {
                            let mut cache = self.cache.borrow(cs).borrow_mut();
                            cache.end_fill(claim)
                        });
                        note_fill_end();
                        note_fill_owner(None);
                        mirror_scratch(false, false);
                        claim_park::wake(woken);
                        return;
                    }
                    set_in_transfer(me, true);
                    self.dev.read_at(claim.offset(), claim.scratch_mut());
                    set_in_transfer(me, false);
                    let woken = crate::sync::irq::with(|cs| {
                        let mut cache = self.cache.borrow(cs).borrow_mut();
                        cache.end_fill(claim)
                    });
                    note_fill_end();
                    note_fill_owner(None);
                    mirror_scratch(false, false);
                    // Outside every lock, the way every wake is handed.
                    claim_park::wake(woken);
                    return;
                }
            }
        }
    }

    /// Make the contiguous run starting at `block` resident in one device
    /// call where the width allows - [`Self::ensure_block`] for a run, with
    /// the same waits and the same rule. `want` is the caller's own demand;
    /// the width it names is clamped by the device and by the cache's
    /// scratch, and a clamped-to-one run *is* [`Self::ensure_block`].
    fn ensure_run(&self, block: u64, want: usize) {
        let width = self.with_cache(|cache| cache.run_width(&*self.dev, want, self.block_size()));
        if width <= 1 {
            self.ensure_block(block);
            return;
        }
        // A pending journal block's newest bytes live in memory, not on the
        // device: a run that spans one falls back to per-block fills, which
        // consult the pending map.
        if (0..width).any(|index| self.has_pending(block + index as u64)) {
            for index in 0..width {
                self.ensure_block(block + index as u64);
            }
            return;
        }
        enum Step {
            Ready,
            /// Someone else's claim on the head block: park on it.
            Wait(usize),
            /// The run scratch is out with another claim: park on that.
            WaitScratch(u8),
            /// Some way of one of the run's sets is in flight: no free way
            /// for the span. Unreachable while two scratches are all the
            /// claims there are, and answered anyway.
            WaitSet,
            /// A way of the span is dirty: flush rather than wait (§3.37).
            NeedsFlush,
            /// Our claim: one device call into its scratch, outside every
            /// borrow.
            Go(cache::RunClaim),
        }
        loop {
            let mut released = Vec::new();
            let step = crate::sync::irq::with(|cs| {
                let mut cache = self.cache.borrow(cs).borrow_mut();
                if cache.forget_abandoned() {
                    mirror_from(&cache);
                }
                released = cache.take_released();
                if cache.ready(block).is_some() {
                    return Step::Ready;
                }
                if let Some(at) = cache.loading(block) {
                    return Step::Wait(at);
                }
                if cache.run_busy() {
                    return Step::WaitScratch(scratch_site());
                }
                match cache.begin_run(&*self.dev, block, want, self.block_size()) {
                    Some(claim) => {
                        cache.own_run(claim_park::owner(), claim.places());
                        note_run_begin();
                        Step::Go(claim)
                    }
                    None => match cache.run_refusal(block, width) {
                        cache::RunRefusal::Flush => Step::NeedsFlush,
                        cache::RunRefusal::Wait => Step::WaitSet,
                    },
                }
            });
            claim_park::wake(released);
            match step {
                Step::Ready => return,
                Step::Wait(at) => {
                    claim_park::wait(
                        SLOT_WAIT,
                        || !self.with_cache(|cache| cache.loading(block).is_some()),
                        || self.with_cache_mut(|cache| cache.wait_on(at, claim_park::me())),
                    );
                }
                Step::WaitScratch(site) => {
                    claim_park::wait(
                        site,
                        || !self.with_cache(|cache| cache.run_busy()),
                        || self.with_cache_mut(|cache| cache.wait_for_claim(claim_park::me())),
                    );
                }
                Step::NeedsFlush => {
                    if self.flush_blocking(block, width) == 0 {
                        claim_park::wait(
                            SET_WAIT,
                            || !self.with_cache(|cache| cache.span_in_flight(block, width)),
                            || self.with_cache_mut(|cache| cache.wait_for_claim(claim_park::me())),
                        );
                    }
                }
                Step::WaitSet => {
                    claim_park::wait(
                        SET_WAIT,
                        || !self.with_cache(|cache| cache.span_in_flight(block, width)),
                        || self.with_cache_mut(|cache| cache.wait_for_claim(claim_park::me())),
                    );
                }
                Step::Go(mut claim) => {
                    let me = claim_park::me();
                    note_run_owner(Some(me.0));
                    mirror_scratch(false, true);
                    self.dev.read_at(claim.offset(), claim.scratch_mut());
                    let woken = crate::sync::irq::with(|cs| {
                        let mut cache = self.cache.borrow(cs).borrow_mut();
                        cache.end_run(claim)
                    });
                    note_run_end();
                    note_run_owner(None);
                    mirror_scratch(false, false);
                    // Outside every lock, the way every wake is handed.
                    claim_park::wake(woken);
                    return;
                }
            }
        }
    }

    /// Whether `block` is already resident in this mount's block cache.
    ///
    /// The read path asks this *before* it plans a run, because the plan is
    /// sixteen extent lookups (`contiguous_run`) whose answer only matters for
    /// a block that has to be fetched. A resident block needed none of them:
    /// a page-at-a-time reader paid ten microseconds of planning per page for
    /// a copy that costs three (`docs/notes/` §10.18).
    fn block_resident(&self, block: u64) -> bool {
        self.with_cache(|cache| cache.ready(block).is_some())
    }

    /// The cache, for a read-only question asked outside the claim loops.
    fn with_cache<R>(&self, f: impl FnOnce(&cache::Cache) -> R) -> R {
        crate::sync::irq::with(|cs| f(&self.cache.borrow(cs).borrow()))
    }

    fn with_cache_mut<R>(&self, f: impl FnOnce(&mut cache::Cache) -> R) -> R {
        crate::sync::irq::with(|cs| f(&mut self.cache.borrow(cs).borrow_mut()))
    }

    fn read_bytes(&self, block: u64, off: usize, dst: &mut [u8]) {
        let block_size = self.block_size();
        assert!(
            off + dst.len() <= block_size,
            "read of {} bytes at {} runs past block {}",
            dst.len(),
            off,
            block
        );
        // The net under every decoding site. A block number that got this far
        // and is past the end of the volume means somewhere above read a
        // pointer the disk invented, and the somewhere that knows what to do
        // about that has already had its chance: `bmap_lookup` answers "hole",
        // `ext_load` answers `Corrupt`, the allocator skips the group. What
        // must not happen is the machine going down over a number, which is
        // what an `assert!` here would be - the same mistake the block driver
        // below would make of it, with a bare I/O error for an answer.
        debug_assert!(
            self.block_is_live(block),
            "ext2 block {block} is past the end of the filesystem ({} blocks)",
            self.sb.blocks_count
        );
        if !self.block_is_live(block) {
            dst.fill(0);
            return;
        }
        self.cached_block(block, |page| {
            dst.copy_from_slice(&page[off..off + dst.len()]);
        });
    }

    /// Read `run` **contiguous device blocks** beginning at `block` into `dst`,
    /// whose first `block_size - in_block` bytes are the tail of the first block.
    ///
    /// One device call when the device allows a run that wide (§10.5: the read
    /// path's own copies are why this exists - `read_bytes` per block is one
    /// device command per 4 KiB, and a 64 MiB sequential read is 16384 of them).
    /// Every block of the run is left **resident in the cache**, which is what
    /// makes the caller's next request for one of them a hit rather than a
    /// second read: the run is the caller's own demand, so nothing is fetched
    /// that was not asked for.
    fn read_run(&self, block: u64, run: usize, in_block: usize, dst: &mut [u8]) {
        let block_size = self.block_size();
        let head = (block_size - in_block).min(dst.len());
        // The head block and the whole of the contiguous run it asks for, in
        // one device call where the width allows - the claim made, the device
        // worked and the scatter landed before any of this runs, so every
        // block below is a hit.
        self.ensure_run(block, run);
        self.cached_block(block, |page| {
            dst[..head].copy_from_slice(&page[in_block..in_block + head]);
        });
        // The rest of the run: resident already where the run covered it, and
        // a one-block demand past its width, exactly as before.
        let mut at = head;
        for i in 1..run {
            if at >= dst.len() {
                break;
            }
            let take = block_size.min(dst.len() - at);
            self.cached_block(block + i as u64, |page| {
                dst[at..at + take].copy_from_slice(&page[..take]);
            });
            at += take;
        }
    }

    /// How far the **contiguous device run** beginning at `logical` goes, up to
    /// `cap` blocks. A walk of the extent tree in memory - `bmap_lookup` per
    /// block, no device read - so it is the *mapping* that decides whether a run
    /// is worth one call, and a hole or a jump to a different physical block ends
    /// it. A run of one is the answer for a file stored in scattered blocks, and
    /// the caller then behaves exactly as it did before this existed.
    fn contiguous_run(&self, data: &InodeData, logical: u64, cap: usize) -> usize {
        let Some(first) = self.bmap_lookup(data, logical) else {
            return 0;
        };
        let mut run = 1;
        while run < cap {
            match self.bmap_lookup(data, logical + run as u64) {
                Some(next) if next == first + run as u64 => run += 1,
                _ => break,
            }
        }
        run
    }

    /// The widest run this filesystem's device will load in one call - asked
    /// through the cache, because the bound is the device's own
    /// [`crate::blk::BlockDev::max_transfer`] clamped by the cache's scratch.
    fn run_width(&self) -> usize {
        let block_size = self.block_size();
        crate::sync::irq::with(|cs| {
            self.cache
                .borrow(cs)
                .borrow()
                .run_width(&*self.dev, usize::MAX, block_size)
        })
    }

    /// Make the cache's resident copies hold the committed bytes a journal
    /// transaction just wrote, as one update under the cache's lock.
    ///
    /// A way whose fill is still in flight is waited for first: its transfer
    /// lands after this call otherwise, and would restore the old bytes over
    /// the committed ones. A block this mount does not hold resident is left
    /// alone - the next read loads the committed bytes from the medium.
    ///
    /// The whole claim set lands in one borrow so a reader on another core
    /// sees either the state before the transaction or the whole of it, never
    /// a directory whose entry is gone while its inode still has links, or an
    /// inode whose new link count lacks the name that justifies it.
    fn install_blocks(&self, claims: &[Claim]) {
        loop {
            let mut woken = Vec::new();
            let held = crate::sync::irq::with(|cs| {
                let mut cache = self.cache.borrow(cs).borrow_mut();
                if let Some((block, at)) = claims
                    .iter()
                    .find_map(|claim| cache.loading(claim.block).map(|at| (claim.block, at)))
                {
                    return Some((block, at));
                }
                for claim in claims {
                    cache.install_resident(claim.block, &claim.bytes);
                }
                woken = cache.take_released();
                None
            });
            claim_park::wake(woken);
            let Some((block, at)) = held else { return };
            claim_park::wait(
                SLOT_WAIT,
                || !self.with_cache(|cache| cache.loading(block).is_some()),
                || self.with_cache_mut(|cache| cache.wait_on(at, claim_park::me())),
            );
        }
    }

    /// Whether an operation is open on this mount, for the write path's fast
    /// check. The answer is only used to decide whether to look at the map, so
    /// the relaxed load is enough: a false that is one instruction stale costs
    /// nothing, and a true that is stale costs one locked lookup.
    fn operation_open(&self) -> bool {
        self.operation.load(Ordering::Relaxed)
    }

    /// Whether the operation that is open belongs to the running task.
    ///
    /// Only its own edits are in the map, and only it may see them as current:
    /// another task's edit must be built from the last committed bytes, never
    /// from a prefix this operation has not made durable yet (§3.127).
    fn editing_here(&self) -> bool {
        self.operation_open() && self.journal_gate.owned_by_current()
    }

    /// Whether the open operation has edited `block`.
    fn has_operation_block(&self, block: u64) -> bool {
        crate::sync::irq::with(|cs| {
            self.edits
                .borrow(cs)
                .borrow()
                .as_ref()
                .is_some_and(|edits| edits.iter().any(|(at, _)| *at == block))
        })
    }

    /// Copy the bytes the open operation left in `block` into `dst`.
    ///
    /// `dst` is the caller's buffer, sized and allocated before this call:
    /// cloning the map's entry here would allocate while the map's lock is
    /// held, which is the shape the lock rules forbid (`AGENTS.md` §3).
    /// Answers whether the operation had the block; `false` leaves `dst`
    /// untouched.
    fn read_operation_block(&self, block: u64, dst: &mut [u8]) -> bool {
        crate::sync::irq::with(|cs| {
            let edits = self.edits.borrow(cs).borrow();
            let Some(edits) = edits.as_ref() else {
                return false;
            };
            let Some((_, bytes)) = edits.iter().find(|(at, _)| *at == block) else {
                return false;
            };
            dst[..bytes.len()].copy_from_slice(bytes);
            true
        })
    }

    /// Record `block`'s bytes as part of the open operation's transaction,
    /// keeping the position of its first edit.
    ///
    /// The order is what makes a set that has to go out early a *prefix* of
    /// the operation rather than an arbitrary subset: every writer of these
    /// blocks writes them in a crash-safe order (a name is removed before the
    /// inode it named is freed, an inode is written before a name points at
    /// it), so a prefix is recoverable and the dangerous half - the later
    /// write without the earlier one - cannot be the map's own list.
    fn record_edit(&self, block: u64, bytes: alloc::vec::Vec<u8>) {
        crate::sync::irq::with(|cs| {
            let mut edits = self.edits.borrow(cs).borrow_mut();
            let Some(list) = edits.as_mut() else {
                return;
            };
            match list.iter_mut().find(|(at, _)| *at == block) {
                Some(entry) => entry.1 = bytes,
                None => list.push((block, bytes)),
            }
        });
    }

    /// The bytes an open operation has collected so far - the bound the map
    /// is held to ([`OPERATION_MAP_MAX`]).
    fn operation_memory(&self) -> usize {
        crate::sync::irq::with(|cs| {
            self.edits
                .borrow(cs)
                .borrow()
                .as_ref()
                .map_or(0, |edits| edits.iter().map(|(_, bytes)| bytes.len()).sum())
        })
    }

    /// Commit what the open operation has edited so far and start a fresh
    /// map, keeping the operation open.
    ///
    /// The committed set is a **prefix** of the operation, which is the
    /// crash-safe half: every writer records its blocks in an order where a
    /// prefix still names only what exists (the name before the inode it
    /// named, an inode before the name that reaches it). This is the shape
    /// Linux's handle restart takes when an operation outgrows one
    /// transaction, and it is what keeps [`OPERATION_MAP_MAX`] from turning a
    /// large `unlink` into an allocation the machine cannot pay.
    fn commit_open_operation(&self) {
        let edits =
            crate::sync::irq::with(|cs| match self.edits.borrow(cs).borrow_mut().as_mut() {
                Some(edits) => core::mem::take(edits),
                None => Vec::new(),
            });
        if !edits.is_empty() {
            self.commit_edits(edits);
        }
    }

    /// [`Core::update_block`] while this task holds an open operation: the
    /// edit lands in the operation's map, which the commit writes as one
    /// transaction, rather than in the cache's dirty set, which any write-back
    /// pass may send (§3.127).
    ///
    /// The base is the map's own bytes for a block edited earlier in this
    /// operation (so a second edit builds on the first even if the cache way
    /// was evicted in between), else the cache's copy, which is the newest
    /// committed bytes - possibly itself dirty from an edit that committed
    /// before this operation opened.
    fn update_block_in_operation(&self, block: u64, f: impl FnOnce(&mut [u8]) -> bool) -> bool {
        let mut bytes = alloc::vec![0u8; self.block_size()];
        if !self.read_operation_block(block, &mut bytes) {
            self.cached_block(block, |page| bytes.copy_from_slice(page));
        }
        if !f(&mut bytes) {
            return false;
        }
        self.record_edit(block, bytes);
        if self.operation_memory() > OPERATION_MAP_MAX {
            self.commit_open_operation();
        }
        true
    }

    /// [`Core::update_block_in_operation`] for a block the allocator just
    /// handed out: the base is zeros (or this operation's own earlier edit),
    /// never the device's previous owner of that block.
    fn update_block_in_operation_fresh(
        &self,
        block: u64,
        f: impl FnOnce(&mut [u8]) -> bool,
    ) -> bool {
        let mut bytes = alloc::vec![0u8; self.block_size()];
        let _ = self.read_operation_block(block, &mut bytes);
        if !f(&mut bytes) {
            return false;
        }
        self.record_edit(block, bytes);
        if self.operation_memory() > OPERATION_MAP_MAX {
            self.commit_open_operation();
        }
        true
    }

    /// Open an operation: from here until `end_operation`, this task's edits
    /// are collected in one map and made durable as one journal transaction.
    ///
    /// The gate is taken for the whole span, not only for the commit, for two
    /// reasons four cores make concrete. The edits must not be flushed by
    /// another task's write-back pass halfway through - exactly the torn set
    /// §3.127 measures - and the log has one head, so a second transaction
    /// committing in the middle would overwrite this one's descriptor. A
    /// nested operation only deepens the hold; the outer `end_operation` is
    /// the one that commits.
    pub(crate) fn begin_operation(&self) {
        // An operation is a *transaction* only where there is a journal. On a
        // volume without one there is nothing to make the edits one durable
        // set, so the old behaviour - the edits stay in the cache until a
        // write-back pass - is kept rather than paying a gate for a promise
        // that cannot be made (§3.84).
        if !self.sb.has_journal {
            return;
        }
        self.journal_gate.enter();
        if self.journal_gate.depth() > 1 {
            return;
        }
        // Everything the cache still holds dirty from earlier non-operation
        // edits (a write's data, bitmap and inode updates) is made durable in
        // its own committed transaction before this operation starts. The
        // operation's map reads its base through the cache; left dirty there,
        // whichever of those blocks the operation also touches gets folded
        // into the operation's transaction while its companions (the block
        // bitmap, typically) stay in memory - and a power loss then leaves an
        // inode naming a block no bitmap marks used (§3.129).
        self.flush_all();
        crate::sync::irq::with(|cs| {
            *self.edits.borrow(cs).borrow_mut() = Some(Vec::new());
        });
        self.operation.store(true, Ordering::SeqCst);
    }

    /// Close an operation and make its edit set durable.
    ///
    /// Answers whether the whole set went through the log in sequence; a
    /// `false` means the volume has no journal or part of the set did not fit
    /// the log's free range, in which case those edits are made durable
    /// directly - the fallback keeps the bytes, it only gives up the
    /// all-or-nothing promise.
    pub(crate) fn end_operation(self: &Arc<Self>) -> bool {
        if !self.sb.has_journal || !self.journal_gate.owned_by_current() {
            return false;
        }
        if self.journal_gate.depth() > 1 {
            self.journal_gate.leave();
            return true;
        }
        let edits = crate::sync::irq::with(|cs| self.edits.borrow(cs).borrow_mut().take());
        self.operation.store(false, Ordering::SeqCst);
        let wrote = match edits {
            Some(edits) if !edits.is_empty() => self.commit_edits(edits),
            _ => true,
        };
        self.journal_gate.leave();
        wrote
    }

    /// One operation's collected writes, durable.
    ///
    /// The map is the transaction's block list: every block it names carries
    /// the bytes the operation left there, so the commit is a journal
    /// transaction without a write-back pass deciding which half goes first.
    /// The log's free range bounds **one** transaction, not the operation: a
    /// set wider than it goes as a sequence of committed transactions, each a
    /// prefix of the operation - safe for the same reason the map's order is
    /// (a name before the inode it named, an inode before the name that
    /// reaches it) and the reason [`Core::commit_open_operation`] splits an
    /// operation that outgrows memory (§3.127). The part the log cannot take
    /// at all is written to its home locations directly and the answer is
    /// `false` - the bytes are not lost, only the atomicity.
    fn commit_edits(&self, edits: OperationEdits) -> bool {
        let claims: Vec<Claim> = edits
            .into_iter()
            .map(|(block, bytes)| Claim {
                slot: None,
                block,
                bytes,
            })
            .collect();
        let journaled = self.journal_claims(&claims);
        let wrote = journaled == claims.len();
        if !wrote {
            // The part the log could not name (no journal shape, a set it
            // cannot hold, or a journal whose tag width this writer does not
            // lay down): those blocks go to their home locations directly, in
            // the map's own order.
            self.write_claims(&claims[journaled..]);
            self.dev.flush();
        }
        // The home blocks are durable, so every way still holding an older
        // copy is now wrong: replace the resident bytes with the committed
        // ones, leaving metadata blocks (inode tables, bitmaps, directories)
        // hot for the next syscall instead of dropping them and reading the
        // same bytes back from the device (`docs/notes/` §3.127).
        self.install_blocks(&claims);
        wrote
    }

    /// Whether the running task is the one writing the log's own blocks.
    ///
    /// The `journaling` word is machine-wide because every task can see it,
    /// but the answer to "may *I* take the direct path?" also names the
    /// task: another task's transaction is a reason to wait for the gate,
    /// never a reason to write this task's metadata unjournaled.
    fn in_journal_write_path(&self) -> bool {
        self.journaling.load(Ordering::SeqCst) && self.journal_gate.owned_by_current()
    }

    fn update_block(&self, block: u64, f: impl FnOnce(&mut [u8]) -> bool) -> bool {
        debug_assert!(
            self.block_is_live(block),
            "ext2 write to block {block}, past the end of the filesystem",
        );
        if !self.block_is_live(block) {
            // Nothing was read and nothing is written: a block the volume does
            // not have cannot be modified, and `false` is exactly what this
            // function already means when `f` declined to change anything. The
            // allocator's loop reads that as "not this group", which is the
            // right answer for a group whose descriptor pointed off the disk.
            return false;
        }
        // An operation collects its edits outside the cache's dirty set and
        // makes them durable in one transaction (§3.127).
        if self.editing_here() {
            return self.update_block_in_operation(block, f);
        }
        // A journaled volume serialises its metadata edits on the log's gate,
        // whether or not an operation is open: an edit that slipped in while
        // `begin_operation` was deciding would be built from bytes the
        // operation is about to replace, and the last writer of the block
        // would win across a transaction boundary (§3.127). The gate is
        // re-entrant for its owner, so the operation's own edits never take
        // it here (`editing_here` answered above).
        if self.sb.has_journal {
            let _gate = self.journal_gate.acquire();
            return self.update_block_cached(block, f);
        }
        self.update_block_cached(block, f)
    }

    /// [`Core::update_block`] for a block that was just allocated: its base is
    /// zeros, not whatever the block held before, so no device read is needed
    /// and none happens.
    fn update_block_fresh(&self, block: u64, f: impl FnOnce(&mut [u8]) -> bool) -> bool {
        debug_assert!(
            self.block_is_live(block),
            "ext2 write to block {block}, past the end of the filesystem",
        );
        if !self.block_is_live(block) {
            return false;
        }
        if self.editing_here() {
            return self.update_block_in_operation_fresh(block, f);
        }
        if self.sb.has_journal {
            let _gate = self.journal_gate.acquire();
            return self.update_block_cached_mode(block, f, true);
        }
        self.update_block_cached_mode(block, f, true)
    }

    /// [`Core::update_block`]'s ordinary path: the edit lands in the cache's
    /// dirty set and a write-back pass sends it.
    fn update_block_cached(&self, block: u64, f: impl FnOnce(&mut [u8]) -> bool) -> bool {
        self.update_block_cached_mode(block, f, false)
    }

    fn update_block_cached_mode(
        &self,
        block: u64,
        f: impl FnOnce(&mut [u8]) -> bool,
        fresh: bool,
    ) -> bool {
        enum Step {
            Go {
                changed: bool,
                woken: Vec<crate::sched::TaskId>,
            },
            Wait(usize),
            Retry,
        }
        // `f` is `FnOnce` and must run exactly once: a retry (the slot was
        // claimed between ensure and here) did not edit anything, so the edit
        // stays in the option until the claim is held.
        let mut f = Some(f);
        loop {
            // Residency first, edit second - and the edit is under a **write
            // claim** on the slot, which is what keeps a concurrent fill from
            // loading the old disk bytes over it and a concurrent writer's
            // older copy from landing on the device last (`docs/notes/` §3.34).
            //
            // The edit no longer waits for a device write: the bytes stay in
            // the slot, marked dirty, and reach the device in one write-back
            // pass later (§3.37). That is what makes a create's six or seven
            // metadata edits cost six or seven *cache* edits instead of six or
            // seven 4 KiB transfers, and it is why the flush watermark exists:
            // the write-back window is bounded, so a machine that dies loses
            // at most that many blocks rather than everything since the last
            // sync.
            if fresh {
                self.ensure_block_zeroed(block);
            } else {
                self.ensure_block(block);
            }
            let mut released = Vec::new();
            let step = crate::sync::irq::with(|cs| {
                let mut cache = self.cache.borrow(cs).borrow_mut();
                if cache.forget_abandoned() {
                    mirror_from(&cache);
                }
                released = cache.take_released();
                if let Some(at) = cache.loading(block) {
                    return Step::Wait(at);
                }
                let Some(at) = cache.ready(block) else {
                    return Step::Retry;
                };
                if !cache.begin_write(at, claim_park::owner()) {
                    return Step::Wait(at);
                }
                let Some(f) = f.take() else {
                    return Step::Retry;
                };
                // The page borrow ends at this block: `end_write` borrows the
                // cache again, and the declined arm still has to wake waiters.
                let changed = {
                    let page = cache.page_mut(at);
                    if fresh {
                        page.fill(0);
                    }
                    f(page)
                };
                let woken = cache.end_write(at);
                if changed || fresh {
                    cache.mark_dirty(at);
                }
                Step::Go { changed, woken }
            });
            claim_park::wake(released);
            match step {
                Step::Retry => continue,
                Step::Wait(at) => {
                    claim_park::wait(
                        SLOT_WAIT,
                        || !self.with_cache(|cache| cache.loading(block).is_some()),
                        || self.with_cache_mut(|cache| cache.wait_on(at, claim_park::me())),
                    );
                }
                Step::Go { changed, woken } => {
                    claim_park::wake(woken);
                    // A dirty window, not a dirty cache: past the watermark
                    // the oldest half goes back now, outside every borrow and
                    // in one batch - which is also what keeps a set from
                    // filling with dirty ways that no fill can evict. An
                    // operation's edits are in its own map, not in this dirty
                    // set (they take the path above), so a pass here never
                    // sends half of one (§3.127).
                    if changed
                        && !self.operation_open()
                        && self.with_cache(|cache| cache.dirty_len()) >= DIRTY_WATERMARK
                    {
                        self.flush_dirty(DIRTY_WATERMARK / 2);
                    }
                    return changed;
                }
            }
        }
    }

    /// Write up to `limit` dirty blocks back to the device in one pass and
    /// return how many went. The bytes are copied out under the cache lock and
    /// written with no borrow held, the same shape every transfer in this file
    /// takes; each slot is claimed while its bytes travel (`Cache::take_dirty`),
    /// so a concurrent fill or eviction cannot reuse it and a reader of the
    /// block waits for the write instead of seeing the disk's older copy.
    /// The journal inode's shape and its superblock, read from the device.
    ///
    /// The head is read **straight from the device**, not through the cache:
    /// [`Core::journal_transaction`] writes the log's blocks direct (so no
    /// write-back pass can reorder them), and a cached copy would therefore
    /// answer with the head the mount happened to load rather than the one the
    /// last transaction committed.
    fn journal_shape(&self) -> Result<(InodeData, mpos_ext4::journal::Super), &'static str> {
        const MAX_JOURNAL: u64 = 64 * 1024 * 1024;
        let cached = crate::sync::irq::with(|cs| *self.journal_meta.borrow(cs).borrow());
        let (data, physical) = match cached {
            Some(shape) => shape,
            None => return Err("this mount did not read the journal's shape"),
        };
        if data.size == 0 || data.size > MAX_JOURNAL {
            return Err("the journal's size is outside what this driver writes");
        }
        if data.flags & INODE_EXTENTS_FL == 0 {
            return Err("the journal inode is not extent-mapped");
        }
        if !self.block_is_live(physical) {
            return Err("the journal names a block outside the filesystem");
        }
        // The cached head is this mount's own latest committed state: every
        // writer holds the journal gate, and replay drops the cache once it
        // has rewritten the head through the block cache.
        let cached_head = crate::sync::irq::with(|cs| {
            self.journal_head
                .borrow(cs)
                .borrow()
                .as_ref()
                .map(|head| head.superblock)
        });
        if let Some(superblock) = cached_head {
            return Ok((data, superblock));
        }
        let block_size = self.block_size();
        let mut page = alloc::vec![0u8; block_size];
        self.dev.read_at(physical * block_size as u64, &mut page);
        let superblock = mpos_ext4::journal::Super::parse(&page)
            .ok_or("the journal's superblock does not parse")?;
        crate::sync::irq::with(|cs| {
            let first = superblock.first as usize;
            *self.journal_head.borrow(cs).borrow_mut() = Some(JournalHead {
                block: page,
                superblock,
                next_pos: first,
                next_sequence: superblock.sequence,
                pending_home: BTreeMap::new(),
                pending_bytes: 0,
            });
        });
        Ok((data, superblock))
    }

    /// The number of home blocks one transaction can name: the log's free
    /// range less the descriptor and the commit block, and no more than one
    /// descriptor block can tag. A batch larger than this is written as
    /// several committed transactions rather than falling back to direct
    /// writes (§3.63).
    ///
    /// The tag bound follows the journal's own width, which is not a
    /// preference: a descriptor carries one tag per block **plus** the 16-byte
    /// uuid after the first, so a narrow journal's exact headroom is
    /// `(block_size - 28) / 8` and a `64BIT` journal's is
    /// `(block_size - 28) / 12`. Asking the wide question of a narrow journal
    /// (or the other way round) either writes past the descriptor's block or
    /// leaves tags `descriptor_tags` will not read (§3.128).
    fn journal_capacity(superblock: &mpos_ext4::journal::Super, block_size: usize) -> usize {
        let first = superblock.first as usize;
        let maxlen = superblock.maxlen as usize;
        let ring = maxlen.saturating_sub(first).saturating_sub(2);
        let tag = if superblock.wide_tags() { 12 } else { 8 };
        let tags = block_size.saturating_sub(28) / tag;
        ring.min(tags)
    }

    /// Write `claims` as one or more committed transactions, each fitting the
    /// log's free range, and answer how many blocks went through the log.
    ///
    /// Every transaction is checkpointed before the next starts, so a crash
    /// leaves a log whose committed prefix is complete and whose tail is either
    /// absent or replayable - never a half-named transaction. A zero answer
    /// means the journal was not usable and the caller writes directly.
    ///
    /// The caller holds [`Core::journal_gate`]. `journaling` is set for the
    /// duration so that any flush this path might provoke (it provokes none
    /// today - the log's blocks are written direct) takes the direct path.
    fn journal_claims(&self, claims: &[Claim]) -> usize {
        self.journaling.store(true, Ordering::SeqCst);
        let mut done = 0;
        while done < claims.len() {
            let Ok((data, superblock)) = self.journal_shape() else {
                break;
            };
            let capacity = Self::journal_capacity(&superblock, self.block_size());
            if capacity == 0 {
                break;
            }
            let take = capacity.min(claims.len() - done);
            if !self.journal_transaction(&data, &superblock, &claims[done..done + take]) {
                break;
            }
            done += take;
        }
        self.journaling.store(false, Ordering::SeqCst);
        done
    }

    /// Append one committed transaction to the journal ring.
    ///
    /// The transaction is durable as soon as its log bytes and commit block
    /// have reached the device (the flush below): a crash after the commit is
    /// replayed at mount. Its home blocks are **not** written here - they are
    /// deferred into the pending map and coalesced by the next checkpoint,
    /// which is what lets a create's six or seven-block transaction cost one
    /// log write and one flush instead of four flushes and a home write per
    /// syscall. The first transaction after a clean checkpoint also names
    /// itself in the journal superblock before returning; later appends need no
    /// superblock update because the log already names the oldest pending
    /// transaction and replay walks consecutive commits from there.
    fn journal_transaction(
        &self,
        data: &InodeData,
        superblock: &mpos_ext4::journal::Super,
        claims: &[Claim],
    ) -> bool {
        let _gate = self.journal_gate.acquire();
        let block_size = self.block_size();
        let count = claims.len();
        let wide = superblock.wide_tags();
        let physical = |logical: usize| -> Option<u64> {
            let block = self.extent_lookup(data, logical as u64)?;
            if self.block_is_live(block) {
                Some(block)
            } else {
                None
            }
        };
        let magic = mpos_ext4::journal::MAGIC.to_be_bytes();
        if claims.iter().any(|claim| claim.bytes.len() != block_size) {
            return false;
        }
        let new_bytes = claims.len().saturating_mul(block_size);
        // Make room in the ring or in the pending map before writing: a
        // checkpoint is the one thing that can move `next_pos` back to the
        // ring's first block.
        let needs_checkpoint = crate::sync::irq::with(|cs| {
            let state = self.journal_head.borrow(cs).borrow();
            let head = state.as_ref()?;
            let txn_len = count + 2;
            let maxlen = superblock.maxlen as usize;
            Some(
                !head.pending_home.is_empty()
                    && (head.next_pos + txn_len > maxlen
                        || head.pending_bytes.saturating_add(new_bytes) > PENDING_HOME_MAX),
            )
        });
        let Some(needs_checkpoint) = needs_checkpoint else {
            return false;
        };
        if needs_checkpoint {
            self.checkpoint_pending();
        }
        // Order the claims by filesystem block so the log's data blocks and
        // the home blocks both land as contiguous writes wherever the blocks
        // are adjacent.
        let mut order: alloc::vec::Vec<usize> = (0..count).collect();
        order.sort_unstable_by_key(|&index| claims[index].block);
        let entries: alloc::vec::Vec<(u64, bool)> = order
            .iter()
            .map(|&index| {
                let claim = &claims[index];
                (
                    claim.block,
                    claim.bytes.len() >= 4 && claim.bytes[..4] == magic,
                )
            })
            .collect();
        let state = crate::sync::irq::with(|cs| {
            let state = self.journal_head.borrow(cs).borrow();
            state.as_ref().map(|head| {
                (
                    head.next_pos,
                    head.next_sequence,
                    head.pending_home.is_empty(),
                    head.block.clone(),
                )
            })
        });
        let Some((pos, sequence, was_empty, mut head)) = state else {
            return false;
        };
        if head.len() != block_size {
            return false;
        }
        let txn_len = count + 2;
        let mut descriptor = alloc::vec![0u8; block_size];
        let mut commit = alloc::vec![0u8; block_size];
        mpos_ext4::journal::commit_block(sequence, &mut commit);
        if !mpos_ext4::journal::descriptor_block_tags(
            sequence,
            &self.sb.uuid,
            &entries,
            wide,
            &mut descriptor,
        ) {
            return false;
        }
        // Resolve every address before the first write: a journal whose extent
        // tree stops short must be refused with nothing written, not discovered
        // halfway through the log.
        let Some(descriptor_at) = physical(pos) else {
            return false;
        };
        let Some(commit_at) = physical(pos + 1 + count) else {
            return false;
        };
        let Some(head_at) = physical(0) else {
            return false;
        };
        let mut data_at = Vec::with_capacity(count);
        for index in 0..count {
            let Some(at) = physical(pos + 1 + index) else {
                return false;
            };
            data_at.push(at);
        }
        let offset = |block: u64| block * block_size as u64;
        // Phase 1: the log's bytes, durable. The descriptor, its data and the
        // commit block are one contiguous span of the ring in the ordinary
        // case (`mke2fs` lays the journal out as one extent) and go out as one
        // device write instead of one per 4 KiB block.
        let log_contiguous = data_at
            .iter()
            .enumerate()
            .all(|(index, &at)| at == descriptor_at + 1 + index as u64)
            && commit_at == descriptor_at + 1 + count as u64;
        if log_contiguous {
            let mut span = alloc::vec![0u8; (count + 2) * block_size];
            span[..block_size].copy_from_slice(&descriptor);
            for (index, &claim_index) in order.iter().enumerate() {
                let claim = &claims[claim_index];
                let at = (1 + index) * block_size;
                let dst = &mut span[at..at + block_size];
                // An escaped block is stored with its first word **zeroed**,
                // not with the magic it is escaping: the escape exists so a
                // log scanner walking a torn tail cannot read a payload as a
                // descriptor, and storing the magic would defeat exactly that.
                // Replay puts the word back (`journal::apply`, measured against
                // e2fsprogs §3.58); the home copy written at checkpoint keeps
                // the original bytes.
                if entries[index].1 {
                    dst[..4].fill(0);
                    dst[4..].copy_from_slice(&claim.bytes[4..]);
                } else {
                    dst.copy_from_slice(&claim.bytes);
                }
            }
            span[(1 + count) * block_size..].copy_from_slice(&commit);
            self.dev.write_at(offset(descriptor_at), &span);
        } else {
            self.dev.write_at(offset(descriptor_at), &descriptor);
            for (index, &claim_index) in order.iter().enumerate() {
                let claim = &claims[claim_index];
                if entries[index].1 {
                    let mut escaped = claim.bytes.clone();
                    escaped[..4].fill(0);
                    self.dev.write_at(offset(data_at[index]), &escaped);
                } else {
                    self.dev.write_at(offset(data_at[index]), &claim.bytes);
                }
            }
            self.dev.write_at(offset(commit_at), &commit);
        }
        self.dev.flush();
        // Phase 2: name the transaction in the journal superblock, but only
        // when the log was empty before it. Once s_start names the oldest
        // pending transaction, appending a committed one after it needs no
        // superblock write: replay walks from that start through the
        // consecutive sequence numbers. The head is written and flushed before
        // this transaction returns, so the operation is durable.
        if was_empty {
            head[24..28].copy_from_slice(&sequence.to_be_bytes());
            head[28..32].copy_from_slice(&(pos as u32).to_be_bytes());
            self.dev.write_at(offset(head_at), &head);
            self.dev.flush();
        }
        // The log holds the bytes and the commit is durable: cache slots the
        // write-back claimed can be released, and reads must see the new
        // bytes through the pending map until the next checkpoint.
        self.release_claim_slots(claims);
        let next_sequence = sequence.wrapping_add(1);
        let next_pos = pos + txn_len;
        crate::sync::irq::with(|cs| {
            let mut state = self.journal_head.borrow(cs).borrow_mut();
            if let Some(state) = state.as_mut() {
                for claim in claims {
                    if let Some(old) = state.pending_home.insert(claim.block, claim.bytes.clone()) {
                        state.pending_bytes = state.pending_bytes.saturating_sub(old.len());
                    }
                    state.pending_bytes = state.pending_bytes.saturating_add(claim.bytes.len());
                }
                state.block = head;
                state.next_pos = next_pos;
                state.next_sequence = next_sequence;
                if was_empty {
                    state.superblock.start = pos as u32;
                    state.superblock.sequence = sequence;
                }
            }
        });
        true
    }

    /// Write the pending home blocks to the device, coalescing adjacent
    /// blocks, then clear the journal superblock and the pending map. The log
    /// stays the authority until the last home write has been flushed, so a
    /// crash anywhere before that replays the same committed transactions.
    pub(crate) fn checkpoint_pending(&self) {
        let _gate = self.journal_gate.acquire();
        let head_at = crate::sync::irq::with(|cs| {
            (*self.journal_meta.borrow(cs).borrow()).map(|(_, first)| first)
        });
        let Some(head_at) = head_at else {
            return;
        };
        let block_size = self.block_size();
        let snapshot = crate::sync::irq::with(|cs| {
            let state = self.journal_head.borrow(cs).borrow();
            let head = state.as_ref()?;
            if head.pending_home.is_empty() {
                return None;
            }
            let entries: Vec<(u64, Vec<u8>)> = head
                .pending_home
                .iter()
                .map(|(block, bytes)| (*block, bytes.clone()))
                .collect();
            Some((head.block.clone(), entries, head.next_sequence))
        });
        let Some((mut head_block, entries, next_sequence)) = snapshot else {
            return;
        };
        let offset = |block: u64| block * block_size as u64;
        let mut index = 0usize;
        while index < entries.len() {
            let run_start = entries[index].0;
            let mut end = index + 1;
            while end < entries.len() && entries[end].0 == entries[end - 1].0.wrapping_add(1) {
                end += 1;
            }
            if end == index + 1 {
                self.dev.write_at(offset(run_start), &entries[index].1);
            } else {
                let mut span = Vec::with_capacity((end - index) * block_size);
                for (_, bytes) in &entries[index..end] {
                    span.extend_from_slice(bytes);
                }
                self.dev.write_at(offset(run_start), &span);
            }
            index = end;
        }
        self.dev.flush();
        head_block[24..28].copy_from_slice(&next_sequence.to_be_bytes());
        head_block[28..32].copy_from_slice(&0u32.to_be_bytes());
        self.dev.write_at(offset(head_at), &head_block);
        self.dev.flush();
        crate::sync::irq::with(|cs| {
            let mut state = self.journal_head.borrow(cs).borrow_mut();
            if let Some(head) = state.as_mut() {
                let first = head.superblock.first as usize;
                head.block = head_block;
                head.superblock.sequence = next_sequence;
                head.superblock.start = 0;
                head.next_pos = first;
                head.next_sequence = next_sequence;
                head.pending_home.clear();
                head.pending_bytes = 0;
            }
        });
    }

    /// The pending bytes of `block`, if a committed transaction has not yet
    /// checkpointed it home.
    fn pending_block(&self, block: u64) -> Option<Vec<u8>> {
        crate::sync::irq::with(|cs| {
            self.journal_head
                .borrow(cs)
                .borrow()
                .as_ref()
                .and_then(|head| head.pending_home.get(&block).cloned())
        })
    }

    fn has_pending(&self, block: u64) -> bool {
        crate::sync::irq::with(|cs| {
            self.journal_head
                .borrow(cs)
                .borrow()
                .as_ref()
                .is_some_and(|head| head.pending_home.contains_key(&block))
        })
    }

    /// End the cache claims a transaction's home write held, once the log
    /// naming its bytes is durable.
    fn release_claim_slots(&self, claims: &[Claim]) {
        let places: Vec<usize> = claims.iter().filter_map(|claim| claim.slot).collect();
        if places.is_empty() {
            return;
        }
        let woken = crate::sync::irq::with(|cs| {
            let mut cache = self.cache.borrow(cs).borrow_mut();
            let mut woken = Vec::new();
            for at in places {
                woken.extend(cache.end_flush(at));
            }
            woken
        });
        claim_park::wake(woken);
    }

    /// A claimed batch to the medium: through the journal when this mount has
    /// one and is not itself inside the journal's own write path, otherwise
    /// straight to the device (§3.62).
    fn write_back(&self, claims: &[Claim]) -> usize {
        if self.sb.has_journal && !self.in_journal_write_path() {
            let journaled = self.journal_claims(claims);
            if journaled == claims.len() {
                return journaled;
            }
            // The part that did not fit (or a journal that stopped parsing)
            // still has to reach the medium; it is written directly, and its
            // crash window is the one §3.53 measured.
            return journaled + self.write_claims(&claims[journaled..]);
        }
        self.write_claims(claims)
    }

    /// Write claims straight to the device and release their cache claims.
    fn write_claims(&self, claims: &[Claim]) -> usize {
        let block_size = self.block_size();
        let mut places = Vec::with_capacity(claims.len());
        for claim in claims {
            self.dev
                .write_at(claim.block * block_size as u64, &claim.bytes);
            if let Some(at) = claim.slot {
                places.push(at);
            }
        }
        let woken = crate::sync::irq::with(|cs| {
            let mut cache = self.cache.borrow(cs).borrow_mut();
            let mut woken = Vec::new();
            for at in places {
                woken.extend(cache.end_flush(at));
            }
            woken
        });
        claim_park::wake(woken);
        claims.len()
    }

    fn flush_dirty(&self, limit: usize) -> usize {
        // One journal transaction at a time, and the log is taken **before**
        // the dirty claims: a claim held while parked on the gate would keep a
        // slot out of the owner's reach for the whole wait.
        let _gate = (self.sb.has_journal && !self.in_journal_write_path())
            .then(|| self.journal_gate.acquire());
        let mut released = Vec::new();
        let claims = crate::sync::irq::with(|cs| {
            let mut cache = self.cache.borrow(cs).borrow_mut();
            if cache.forget_abandoned() {
                mirror_from(&cache);
            }
            released = cache.take_released();
            cache.take_dirty(limit, claim_park::owner())
        });
        claim_park::wake(released);
        if claims.is_empty() {
            return 0;
        }
        let claims: Vec<Claim> = claims
            .into_iter()
            .map(|(slot, block, bytes)| Claim {
                slot: Some(slot),
                block,
                bytes,
            })
            .collect();
        self.write_back(&claims)
    }

    /// Flush the dirty blocks that stand between a caller and the
    /// `width`-block span at `first`: the members of the span's cache sets,
    /// which is what the fill and run doors refuse for. Unlike [`flush_dirty`],
    /// which takes whatever the cache scans first, this is bounded by the
    /// question the caller asked, so a small read over one dirty set cannot
    /// push a whole megabyte of unrelated write-back to the device (§3.39).
    ///
    /// Zero means the blocking dirty block is already out with another flush
    /// claim: the caller parks on that claim instead of flushing around it.
    fn flush_blocking(&self, first: u64, width: usize) -> usize {
        // Same order as `flush_dirty`: the log first, then the claims.
        let _gate = (self.sb.has_journal && !self.in_journal_write_path())
            .then(|| self.journal_gate.acquire());
        let mut released = Vec::new();
        let claims = crate::sync::irq::with(|cs| {
            let mut cache = self.cache.borrow(cs).borrow_mut();
            if cache.forget_abandoned() {
                mirror_from(&cache);
            }
            released = cache.take_released();
            cache.take_dirty_blocking(first, width, claim_park::owner())
        });
        claim_park::wake(released);
        if claims.is_empty() {
            return 0;
        }
        let claims: Vec<Claim> = claims
            .into_iter()
            .map(|(slot, block, bytes)| Claim {
                slot: Some(slot),
                block,
                bytes,
            })
            .collect();
        self.write_back(&claims)
    }

    /// Everything dirty, on the device: the `fsync` half of the write-back
    /// trade. Bounded by the cache's own slot count, one pass per
    /// [`DIRTY_WATERMARK`] blocks.
    ///
    /// A pass that claims **nothing** ends the walk. That is not a shortfall: a
    /// dirty slot a pass cannot claim is one another task's flush already has
    /// (`take_dirty` skips `loading`), and its bytes are on their way - whereas
    /// spinning for it is a hot loop with no park in it, which on a one-core
    /// machine is a machine that has stopped (the shape `docs/notes/` §3.40
    /// records beside the claim leak it usually accompanies).
    pub(crate) fn flush_all(&self) {
        while self.with_cache(|cache| cache.dirty_len()) > 0 {
            if self.flush_dirty(DIRTY_WATERMARK) == 0 {
                break;
            }
        }
    }

    /// A **commit point**: everything the cache holds dirty is written back to
    /// the device and the device is asked to make its own cache durable.
    ///
    /// [`Core::flush_all`] alone reaches the transport, not the medium: a
    /// device that caches writes (a real disk, a virtio queue behind a write
    /// cache) can still hold them all when the machine stops. And the
    /// write-back pass writes a batch in cache-slot scan order, not in the
    /// order the edits were made, so two edits this file believes ordered can
    /// land in either order. A path that must not be seen out of order says
    /// this between them (item 379, `docs/notes/` §3.54); the journal will
    /// eventually replace these points with one commit record.
    ///
    /// `false` from the device means it has no cache to flush and the caller
    /// keeps the order the transport gives it - the synchronous `write_at`
    /// calls above, which are in program order - so the barrier still holds
    /// and the answer is deliberately ignored.
    fn barrier(&self) {
        // One gate around the whole commit point: a concurrent operation
        // must not add edits between the dirty flush and the checkpoint.
        let _gate = self.journal_gate.acquire();
        self.flush_all();
        self.checkpoint_pending();
        let _ = self.dev.flush();
    }

    fn write_bytes(&self, block: u64, off: usize, src: &[u8]) {
        self.update_block(block, |page| {
            page[off..off + src.len()].copy_from_slice(src);
            true
        });
    }

    /// [`Core::write_bytes`] for a block the allocator just produced: zero
    /// base, no device read.
    fn write_bytes_fresh(&self, block: u64, off: usize, src: &[u8]) {
        self.update_block_fresh(block, |page| {
            page[off..off + src.len()].copy_from_slice(src);
            true
        });
    }

    /// [`Core::update_dir_block`] for a directory block the allocator just
    /// produced.
    fn update_dir_block_fresh(
        &self,
        block: u64,
        dir_ino: u32,
        dir_gen: u32,
        f: impl FnOnce(&mut [u8]) -> bool,
    ) -> bool {
        if !self.sb.has_metadata_csum {
            return self.update_block_fresh(block, f);
        }
        self.update_block_fresh(block, |page| {
            let trimmed = trim_dir_tail(page, page.len() - dirent::DIR_LEAF_TAIL);
            let wrote = f(page);
            if !wrote && !trimmed {
                return false;
            }
            self.stamp_leaf_tail(page, dir_ino, dir_gen);
            true
        })
    }

    fn read_inode(&self, ino: u32) -> InodeData {
        // An inode the volume cannot name reads as the zeroed record, which is
        // what an untouched table slot holds: no blocks, no links, size zero.
        // Every operation on it then fails the way an operation on an empty
        // file fails, instead of the way a read of a block outside the disk
        // fails.
        let Some((block, off)) = self.inode_pos(ino) else {
            return InodeData::parse(&[0u8; INODE_PARSED]);
        };
        let mut bytes = [0u8; INODE_PARSED];
        self.read_bytes(block, off, &mut bytes);
        InodeData::parse(&bytes)
    }

    /// Drop an inline body's `system.data` tail after the body moved to blocks.
    ///
    /// The xattr store rebuilds the in-inode area from what it is handed; this
    /// hands it the record's `user.*` entries with `system_data` cleared, so the
    /// tail is removed rather than carried forward. The inode checksum is
    /// recomputed by the store.
    fn clear_inline_tail(&self, ino: u32) -> VfsResult<()> {
        let ok = self.edit_inode_record(ino, |bytes| {
            let mut attrs = mpos_ext4::xattr::Attributes::from_record(bytes);
            attrs.system_data = None;
            attrs.store_into(bytes)
        });
        if ok { Ok(()) } else { Err(VfsError::Corrupt) }
    }

    /// The most bytes an inline body can hold in this inode's record: the 60
    /// in `i_block` plus the `system.data` tail the record has room for beside
    /// whatever `user.*` attributes it already carries.
    fn inline_capacity(&self, ino: u32) -> usize {
        match self.inode_record(ino) {
            Some(record) => {
                mpos_ext4::inode::INLINE_BODY_LEN + mpos_ext4::xattr::inline_tail_capacity(&record)
            }
            None => mpos_ext4::inode::INLINE_BODY_LEN,
        }
    }

    /// Write the part of an inline body past the 60 bytes `i_block` holds into
    /// the inode's `system.data` attribute, or drop that attribute when `tail`
    /// is empty. Called after the header (`i_block`, size) has been written;
    /// the tail bytes themselves are the `system.data` value, which is why the
    /// body survives a later `setxattr` unchanged.
    fn set_inline_tail(&self, ino: u32, tail: &[u8]) -> VfsResult<()> {
        let ok = self.edit_inode_xattrs(ino, |bytes| {
            let mut attrs = mpos_ext4::xattr::Attributes::from_record(bytes);
            attrs.system_data = if tail.is_empty() {
                None
            } else {
                Some(tail.to_vec())
            };
            attrs.store_into(bytes)
        });
        if ok { Ok(()) } else { Err(VfsError::NoSpace) }
    }

    fn write_inode(&self, ino: u32, data: &InodeData) {
        self.write_inode_record(ino, data, false);
    }

    /// Store a brand-new inode in one block edit: the whole record is zeroed
    /// first (a recycled number's previous incarnation must leave no bytes in
    /// it), then the header and its checksum are stored.
    ///
    /// This is the zero [`Core::alloc_inode`] used to write on its own and
    /// the header [`Core::new_inode`] writes, folded into the one device
    /// write of that block - which lowers one `create` from seven block writes
    /// to six (`docs/notes/` §10.7b, item 342).
    fn write_new_inode(&self, ino: u32, data: &InodeData) {
        self.write_inode_record(ino, data, true);
    }

    /// The one update both inode writes make. `fresh` zeroes the whole on-disk
    /// record before the header lands in it; a rewrite preserves whatever the
    /// tail (xattrs, the preserved area) already holds.
    fn write_inode_record(&self, ino: u32, data: &InodeData, fresh: bool) {
        let Some((block, off)) = self.inode_pos(ino) else {
            return;
        };
        let mut bytes = [0u8; INODE_PARSED];
        data.store(&mut bytes);
        // An inode with extra space carries its own checksum - and every
        // field this driver just rewrote lives inside the fold, so the old
        // stored value is now a lie about these bytes. Recompute it from the
        // full on-disk record (its generation, its preserved tail), exactly
        // as the kernel's ext4_inode_csum_set would.
        let meta = self.sb.has_metadata_csum;
        let seed = self.sb.csum_seed;
        let isize_ = self.sb.inode_size as usize;

        self.update_block(block, |page| {
            if fresh && off + isize_ <= page.len() {
                page[off..off + isize_].fill(0);
            }
            page[off..off + INODE_PARSED].copy_from_slice(&bytes);
            if meta && isize_ > INODE_PARSED && off + isize_ <= page.len() {
                let rec = &mut page[off..off + isize_];
                // The checksum lives inside the extra area, so an inode that
                // arrives with none of it claimed (a lazy-initialized table
                // slot) claims the standard 32 bytes first - the same floor
                // mke2fs and the kernel give a fresh inode on a checksummed
                // volume, and the line M5's in-inode xattrs start above.
                // A 128-byte inode has no `i_extra_isize` field at all - it
                // begins where the record ends - so its checksum is the low
                // half alone and there is nothing to claim.
                if rec.len() > 128 && le16(rec, 128) == 0 {
                    let room = (isize_ - INODE_PARSED).min(32);
                    if room >= 4 {
                        set16(rec, 128, room as u16);
                    }
                }
                // Low half at 124 (a u16 in a word the format otherwise
                // leaves reserved), high half at 130 once the extra area
                // reaches that far - e2fsprogs' exact test.
                let (lo, hi) = csum::inode_csum(seed, ino, le32(rec, 100), rec);
                set16(rec, 124, lo);
                if rec.len() >= 130 && le16(rec, 128) >= 4 {
                    set16(rec, 130, hi);
                }
            }
            true
        });
    }

    /// Edit one inode's on-disk record under one block update, recomputing the
    /// inode checksum from the resulting record. `edit` is handed the full
    /// record (header plus whatever of the extra area the inode claims) and
    /// answers whether the edit fit; a false answer leaves the block untouched.
    ///
    /// The generic door exists for a hidden attribute inode: its atime, ctime
    /// and version word are part of the attribute format, and they live in the
    /// header, so the edit must not require an xattr area.
    fn edit_inode_record(&self, ino: u32, edit: impl FnOnce(&mut [u8]) -> bool) -> bool {
        let Some((block, off)) = self.inode_pos(ino) else {
            return false;
        };
        let isize_ = self.sb.inode_size as usize;
        let meta = self.sb.has_metadata_csum;
        let seed = self.sb.csum_seed;
        self.update_block(block, |page| {
            if off + isize_ > page.len() {
                return false;
            }
            let ok = edit(&mut page[off..off + isize_]);
            if ok && meta {
                let rec = &mut page[off..off + isize_];
                let (lo, hi) = csum::inode_csum(seed, ino, le32(rec, 100), rec);
                set16(rec, 124, lo);
                // A 128-byte inode has no extra area, so its checksum has no
                // high half to carry - reading `i_extra_isize` there would be
                // reading the next record's first byte.
                if rec.len() >= 130 && le16(rec, 128) >= 4 {
                    set16(rec, 130, hi);
                }
            }
            ok
        })
    }

    /// Edit one inode's in-inode xattr area under one block update, recomputing
    /// the inode checksum from the resulting record. `edit` is handed the full
    /// on-disk record (including the extra area) and answers whether the edit
    /// fit; a false answer leaves the block untouched.
    fn edit_inode_xattrs(&self, ino: u32, edit: impl FnOnce(&mut [u8]) -> bool) -> bool {
        if self.sb.inode_size as usize <= INODE_PARSED {
            // A 128-byte inode has no extra area to hold attributes.
            return false;
        }
        self.edit_inode_record(ino, edit)
    }

    /// Read one inode's full on-disk record, including its xattr area.
    fn inode_record(&self, ino: u32) -> Option<alloc::vec::Vec<u8>> {
        let (block, off) = self.inode_pos(ino)?;
        let isize_ = self.sb.inode_size as usize;
        if off + isize_ > self.block_size() {
            return None;
        }
        let mut record = alloc::vec![0u8; isize_];
        self.read_bytes(block, off, &mut record);
        Some(record)
    }

    /// The inode's header, or the refusal a damaged record earns.
    ///
    /// `read_inode` is the unchecked read the writer paths use (they own the
    /// record they are about to rewrite); a door that describes a file to a
    /// caller goes through here on a `metadata_csum` volume, where a record
    /// whose checksum disagrees is damage the reference checker refuses too
    /// (§3.64). The answer is `EUCLEAN`, not `EIO` - §3.33's measured choice.
    pub(crate) fn read_inode_checked(&self, ino: u32) -> VfsResult<InodeData> {
        if !self.sb.has_metadata_csum {
            return Ok(self.read_inode(ino));
        }
        let record = self.inode_record(ino).ok_or(VfsError::Corrupt)?;
        if !self.inode_checksum_ok(ino, &record) {
            return Err(VfsError::Unclean);
        }
        Ok(InodeData::parse(&record))
    }

    /// Whether an inode record still carries the checksum its own bytes and
    /// identity produce.
    ///
    /// The format stores the fold over the record (with its two checksum
    /// fields zeroed) keyed by the inode's number, its generation and the
    /// volume's seed. On a `metadata_csum` volume a record that disagrees is
    /// damage: `e2fsck -fn` refuses a one-bit change in the low checksum with
    /// `Inode 12 通过检验，但其校验和与 inode 不符。修复？否` while the image
    /// it was taken from is clean (`docs/notes/` §3.64). The refusal is
    /// `EUCLEAN`, not `EIO` - the same choice §3.33 measured for an inode
    /// `ext4_iget` refuses, because a caller reads EUCLEAN as "run fsck".
    fn inode_checksum_ok(&self, ino: u32, record: &[u8]) -> bool {
        !self.sb.has_metadata_csum
            || mpos_ext4::csum::inode_checksum_matches(record, self.sb.csum_seed, ino)
    }

    /// Read the external xattr block an inode's `i_file_acl` names, or `None`
    /// when the pointer is dead, the block does not carry the magic, or - on a
    /// `metadata_csum` volume - its stored checksum does not match the bytes.
    /// A damaged block is treated as absent rather than handed to a caller as
    /// attributes: a wrong shape here would let a value be read from bytes that
    /// are not the value (`docs/notes/` §3.52b).
    fn xattr_block(&self, block: u64) -> Option<alloc::vec::Vec<u8>> {
        if !self.block_is_live(block) {
            return None;
        }
        let mut bytes = alloc::vec![0u8; self.block_size()];
        self.read_bytes(block, 0, &mut bytes);
        if !mpos_ext4::xattr::has_block(&bytes) {
            return None;
        }
        if self.sb.has_metadata_csum {
            let stored = le32(&bytes, 16);
            let calc = csum::xattr_block_csum(self.sb.csum_seed, block, &mut bytes);
            if calc != stored {
                return None;
            }
        }
        Some(bytes)
    }

    /// Remember a hidden inode by the CRC of the value it holds.
    ///
    /// The format has no on-disk index of "which inode already holds these
    /// bytes", so sharing is something a mount can only remember while it
    /// lives - Linux's `s_ea_inode_cache` is the same shape. The list is
    /// bounded because a caller chooses how many values exist (`§3.75`).
    fn cache_ea_inode(&self, hash: u32, ino: u32) {
        crate::sync::irq::with(|cs| {
            let mut cached = self.ea_inodes.borrow(cs).borrow_mut();
            if cached.len() < MAX_CACHED_EA_INODES || cached.contains_key(&hash) {
                cached.insert(hash, ino);
            }
        });
    }

    fn cached_ea_inode(&self, hash: u32) -> Option<u32> {
        crate::sync::irq::with(|cs| self.ea_inodes.borrow(cs).borrow().get(&hash).copied())
    }

    fn uncache_ea_inode(&self, hash: u32, ino: u32) {
        crate::sync::irq::with(|cs| {
            let mut cached = self.ea_inodes.borrow(cs).borrow_mut();
            if cached.get(&hash) == Some(&ino) {
                cached.remove(&hash);
            }
        });
    }

    /// Does the hidden inode still hold exactly these bytes?
    ///
    /// The hash is a 32-bit filter, not the answer: reading through
    /// `read_ea_inode` re-checks the inode's own size and CRC, and comparing
    /// the bytes decides the rest. A number reused for something else fails
    /// this and is forgotten by the caller.
    fn ea_inode_holds(self: &Arc<Self>, ino: u32, value: &[u8]) -> bool {
        match self.read_ea_inode(ino, value.len()) {
            Some((bytes, _)) => bytes == value,
            None => false,
        }
    }

    /// Take one more reference to a hidden inode another entry already names.
    ///
    /// A count that cannot be written is a refusal rather than a name with no
    /// reference: the other owner's release would otherwise free an inode this
    /// entry still names (`docs/notes/` §3.52d).
    fn borrow_ea_inode(&self, ino: u32) -> bool {
        let Some(record) = self.inode_record(ino) else {
            return false;
        };
        let refs = mpos_ext4::xattr::inode_ref(&record);
        if refs == u64::MAX {
            return false;
        }
        self.edit_inode_record(ino, |rec| {
            mpos_ext4::xattr::set_inode_ref(rec, refs + 1);
            true
        })
    }

    /// Read a hidden attribute inode's value, against the two facts that make
    /// it the value the parent's entry names: the size the entry stores and
    /// the CRC the hidden inode carries in its `i_atime` (`docs/notes/` §3.52c).
    /// A record that does not answer both is refused as absent - the same
    /// treatment a damaged xattr block gets - so a value is never read from
    /// bytes that are not the value.
    fn read_ea_inode(
        self: &Arc<Self>,
        ino: u32,
        value_len: usize,
    ) -> Option<(alloc::vec::Vec<u8>, u32)> {
        if ino == 0 || value_len > crate::vfs::xattr::VALUE_MAX {
            return None;
        }
        let record = self.inode_record(ino)?;
        let data = InodeData::parse(&record);
        if !matches!(vfs_kind(&data), NodeKind::File)
            || data.flags & crate::vfs::FS_EA_INODE_FL == 0
            || data.size != value_len as u64
        {
            return None;
        }
        let mut value = alloc::vec![0u8; value_len];
        // The bytes come through the inode's own read path, so an EA inode
        // that grew holes or an extent tree answers the same way any file
        // would - and the atime door is not this one: `read_at` here moves no
        // timestamps (the vfs's read door does that), so the hash survives.
        let node = self.handle(ino);
        if node.read_at(0, &mut value).ok()? != value_len {
            return None;
        }
        let hash = le32(&record, 8);
        if hash != csum::ea_inode_hash(self.sb.csum_seed, &value) {
            return None;
        }
        // A verified read is the cheapest way to learn an inode's value hash,
        // so it is also where the sharing index learns it.
        self.cache_ea_inode(hash, ino);
        Some((value, hash))
    }

    /// Create a hidden inode holding one attribute's value: the format's
    /// `EXT4_EA_INODE_FL` inode, extent-mapped, mode `0100600`, one link, its
    /// `i_version` at 1, its hash in `i_atime` and its ctime at zero. Measured
    /// against libext2fs' own writer and accepted by e2fsck (`docs/notes/`
    /// §3.52c); the caller charges its data sectors into the parent.
    fn create_ea_inode(self: &Arc<Self>, value: &[u8]) -> VfsResult<(u32, u32)> {
        let ino = self.alloc_inode()?;
        let (uid, gid) = crate::sched::current_fs_owner();
        let hash = csum::ea_inode_hash(self.sb.csum_seed, value);
        let mut data = InodeData {
            uid: uid as u16,
            gid: gid as u16,
            mode: S_IFREG | 0o600,
            flags: INODE_EXTENTS_FL | crate::vfs::FS_EA_INODE_FL,
            size: 0,
            dir_acl: 0,
            links: 1,
            blocks: 0,
            block: [0; 15],
            rdev: None,
            // The attribute format's own words: the value's hash is the
            // inode's atime, ctime starts at zero, and `i_version` (the
            // format's refcount read by `ext2fs_get_ea_inode_ref`) at one.
            // The write path below is what fills in size, extents and the
            // real mtime.
            atime: hash,
            ctime: 0,
            mtime: now(),
            dtime: 0,
            generation: 0,
            file_acl: 0,
        };
        // The fifteen block pointers a fresh inode starts with are zeroes, and
        // a zeroed extent root is not an empty tree - it is the shape an inode
        // whose tree was never born has, and the first `bmap_ensure` refuses
        // it as corrupt. A created file gets this header from `new_inode`; a
        // hidden attribute inode is made here, so it asks for the same
        // initialization before any write.
        self.reset_mapping(&mut data);
        self.write_new_inode(ino, &data);
        let node = self.handle(ino);
        let mut done = 0;
        while done < value.len() {
            match node.write_at(done as u64, &value[done..]) {
                Ok(0) => {
                    self.free_inode(ino);
                    return Err(VfsError::Corrupt);
                }
                Ok(n) => done += n,
                Err(e) => {
                    self.free_inode(ino);
                    return Err(e);
                }
            }
        }
        // `write_at` stamped atime/ctime as an ordinary write does; put the
        // attribute-inode metadata back, in the one edit that also claims the
        // extra area so the checksum's high half has its home on a
        // checksummed volume.
        let ok = self.edit_inode_record(ino, |rec| {
            if rec.len() > 128 && le16(rec, 128) == 0 {
                let room = (rec.len() - 128).min(32);
                if room >= 4 {
                    set16(rec, 128, room as u16);
                }
            }
            set32(rec, 8, hash);
            set32(rec, 12, 0);
            set32(rec, 36, 1);
            true
        });
        if !ok {
            self.free_inode(ino);
            return Err(VfsError::Corrupt);
        }
        self.cache_ea_inode(hash, ino);
        Ok((ino, hash))
    }

    /// Release one reference to a hidden attribute inode.
    ///
    /// A count above one means another inode's attribute still names this
    /// inode, so only the count moves; at one the inode (data blocks
    /// included) is freed. A number the record named that has been reused for
    /// something else is left alone: only an inode still carrying the
    /// attribute flag is ours. A count of zero is not a reference this kernel
    /// ever wrote, so it is left as a leak rather than trusted into a free
    /// (`docs/notes/` §3.52d).
    pub(crate) fn release_ea_inode(&self, ino: u32) {
        if ino == 0 || !self.inode_is_live(ino) {
            return;
        }
        let data = self.read_inode(ino);
        if data.flags & crate::vfs::FS_EA_INODE_FL == 0 {
            return;
        }
        let refs = match self.inode_record(ino) {
            Some(record) => mpos_ext4::xattr::inode_ref(&record),
            None => return,
        };
        let hash = self.inode_record(ino).map(|record| le32(&record, 8));
        if refs > 1 {
            let ok = self.edit_inode_record(ino, |rec| {
                mpos_ext4::xattr::set_inode_ref(rec, refs - 1);
                true
            });
            // One owner left: the bytes are still there and another attribute
            // may share them, so the index keeps the number.
            if ok && refs - 1 == 1 {
                self.cache_ea_inode(hash.unwrap_or(0), ino);
            }
        } else if refs == 1 {
            self.free_inode(ino);
            // The value is gone with its last reference; a hash still naming
            // this number would be a stale hit for the next set.
            self.uncache_ea_inode(hash.unwrap_or(0), ino);
        }
    }

    /// Release one reference to an external xattr block.
    ///
    /// A shared block's count drops by one; a private one is freed. Rewriting
    /// a block another inode's `i_file_acl` names would change that inode's
    /// attributes, so only the count moves - and a checksummed volume has the
    /// block's own checksum recomputed in the same update. A block that no
    /// longer carries the magic is not ours to free (`docs/notes/` §3.52d).
    pub(crate) fn release_xattr_block(&self, block: u64) {
        if block == 0 || !self.block_is_live(block) {
            return;
        }
        let mut bytes = alloc::vec![0u8; self.block_size()];
        self.read_bytes(block, 0, &mut bytes);
        if !mpos_ext4::xattr::has_block(&bytes) {
            return;
        }
        let refs = mpos_ext4::xattr::block_refcount(&bytes);
        if refs > 1 {
            mpos_ext4::xattr::set_block_refcount(&mut bytes, refs - 1);
            if self.sb.has_metadata_csum {
                let seed = self.sb.csum_seed;
                let c = csum::xattr_block_csum(seed, block, &mut bytes);
                set32(&mut bytes, 16, c);
            }
            self.write_bytes(block, 0, &bytes);
        } else if refs == 1 {
            self.free_block(block);
        }
    }

    /// The attribute storage an inode names: the hidden inodes its entries
    /// reference (in the in-inode area and in its external block, deduplicated)
    /// and the block itself. Read while the record still holds the pointers -
    /// `free_inode` zeroes them - and the inode's own number is filtered out,
    /// so a corrupt record naming itself cannot recurse the release
    /// (`docs/notes/` §3.52d).
    pub(crate) fn xattr_storage_of(&self, ino: u32) -> (alloc::vec::Vec<u32>, u64) {
        let mut inodes = alloc::vec::Vec::new();
        let record = match self.inode_record(ino) {
            Some(record) => record,
            None => return (inodes, 0),
        };
        for attr in mpos_ext4::xattr::Attributes::from_record(&record).entries {
            if let Some(ea) = attr.inode {
                inodes.push(ea);
            }
        }
        let data = InodeData::parse(&record);
        let block = u64::from(data.file_acl);
        if block != 0
            && let Some(bytes) = self.xattr_block(block)
        {
            for attr in mpos_ext4::xattr::Attributes::from_block(&bytes).entries {
                if let Some(ea) = attr.inode {
                    inodes.push(ea);
                }
            }
        }
        inodes.retain(|&ea| ea != ino);
        inodes.sort_unstable();
        inodes.dedup();
        (inodes, block)
    }

    /// Lay the attribute set out with `external[i]` entries' values held
    /// outside the layout (in hidden inodes): those entries take a header and
    /// an inode number instead of a value slot. Placeholder numbers are enough
    /// for the fit question this answers - `store_into` and
    /// `store_into_block` decide their layout from lengths alone, and the real
    /// numbers are stamped by the final pass.
    fn layout_attrs(
        attrs: &mpos_ext4::xattr::Attributes,
        external: &[bool],
    ) -> mpos_ext4::xattr::Attributes {
        let mut out = mpos_ext4::xattr::Attributes {
            entries: alloc::vec::Vec::new(),
            // An inline file's `system.data` tail is not a `user.*` entry, but
            // it shares the in-inode area: carry it so a `setxattr` neither
            // drops the body nor asks a block to hold it (`store_into_block`
            // refuses it).
            system_data: attrs.system_data.clone(),
        };
        for (a, &ext) in attrs.entries.iter().zip(external) {
            if ext {
                out.entries.push(mpos_ext4::xattr::Attr {
                    name: a.name.clone(),
                    value: alloc::vec::Vec::new(),
                    inode: Some(a.inode.unwrap_or(0)),
                    inode_hash: a.inode_hash,
                    value_len: a.value_len.max(a.value.len()),
                });
            } else {
                out.entries
                    .push(mpos_ext4::xattr::Attr::new(a.name.clone(), a.value.clone()));
            }
        }
        out
    }

    /// Write an inode's whole `user.*` attribute set, placing it in the inode's
    /// extra area when it fits, in one external xattr block otherwise, and in
    /// hidden attribute inodes for the values neither can hold. This is the
    /// one door every layout passes through, so the shapes never disagree
    /// about which holds the truth. `i_file_acl`, `i_file_acl_high`, the
    /// parent's `i_blocks` (which includes the hidden inodes' data sectors,
    /// because e2fsck checks it) and the block's own checksum all move
    /// together with the choice (`docs/notes/` §3.52c).
    fn store_xattrs(
        self: &Arc<Self>,
        ino: u32,
        attrs: &mpos_ext4::xattr::Attributes,
    ) -> Result<(), crate::vfs::xattr::Error> {
        use crate::vfs::xattr::Error;
        let record = self.inode_record(ino).ok_or(Error::NoSpace)?;
        let data = InodeData::parse(&record);
        let old_acl = data.file_acl as u64;
        let block_size = self.block_size();
        // What the record names today, read back from the disk rather than
        // from `attrs`: a caller that replaced a value has already forgotten
        // which hidden inode held it, and only the on-disk entries say which
        // inodes this write is responsible for releasing.
        let old_block = if old_acl != 0 {
            self.xattr_block(old_acl)
        } else {
            None
        };
        // A block more than one inode names may not be rewritten in place:
        // the bytes belong to the other inode too. It is handed back after the
        // record stops naming it, and a fresh block carries this set.
        let old_block_shared = old_block
            .as_ref()
            .is_some_and(|block| mpos_ext4::xattr::block_refcount(block) > 1);
        let mut old_attrs = mpos_ext4::xattr::Attributes::from_record(&record);
        if let Some(block) = &old_block {
            old_attrs
                .entries
                .extend(mpos_ext4::xattr::Attributes::from_block(block).entries);
        }
        let mut old_inodes: alloc::vec::Vec<u32> =
            old_attrs.entries.iter().filter_map(|a| a.inode).collect();
        old_inodes.sort_unstable();
        old_inodes.dedup();
        let old_hidden: u32 = old_inodes.iter().map(|&i| self.read_inode(i).blocks).sum();

        // Which values cannot sit inline at all? A value larger than one block
        // never fits beside the others, and one the caller hands over already
        // inode-backed keeps its home when it still matches.
        let mut external: alloc::vec::Vec<bool> = attrs
            .entries
            .iter()
            .map(|a| a.inode.is_some() || a.value.len() > block_size)
            .collect();
        if !self.sb.has_ea_inode && external.iter().any(|&e| e) {
            return Err(Error::NoSpace);
        }

        // Choose the layout the set fits: the inode's extra area first, then
        // one external block. If neither holds the inline part, move one more
        // value into an inode of its own - largest first - and ask again. A
        // real libext2fs image does exactly this: an attribute moves out of
        // the block when the set stops fitting it (`docs/notes/` §3.52c).
        let in_inode = loop {
            let trial = Self::layout_attrs(attrs, &external);
            if trial.store_into(&mut record.clone()) {
                break true;
            }
            if trial.store_into_block(&mut alloc::vec![0u8; block_size]) {
                break false;
            }
            if !self.sb.has_ea_inode {
                return Err(Error::NoSpace);
            }
            let next = attrs
                .entries
                .iter()
                .enumerate()
                .filter(|(i, a)| !external[*i] && !a.value.is_empty())
                .max_by_key(|(_, a)| a.value.len())
                .map(|(i, _)| i);
            let Some(i) = next else {
                return Err(Error::NoSpace);
            };
            external[i] = true;
        };

        // Give every external entry the inode that holds its value: reuse the
        // one it already had when the bytes and their hash still match, create
        // one otherwise. A failure here undoes the inodes this call made and
        // leaves the record as it was.
        let seed = self.sb.csum_seed;
        let mut final_attrs = mpos_ext4::xattr::Attributes {
            entries: alloc::vec::Vec::new(),
            system_data: attrs.system_data.clone(),
        };
        let mut created: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        // A number this call already names must not be borrowed: the entry
        // that keeps or reuses it is its owner, and lending it again would
        // make two entries of one file the two references of one inode.
        let mut named: alloc::vec::Vec<u32> =
            attrs.entries.iter().filter_map(|a| a.inode).collect();
        let mut borrowed: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        for (i, a) in attrs.entries.iter().enumerate() {
            if external[i] {
                // An entry the caller did not touch arrives with no bytes and
                // its inode still named (`attrs()` loads no values): keep that
                // inode, and take the hash the record cannot carry from the
                // inode itself so the rewritten entry is not left hashless.
                if let Some(ea) = a.inode
                    && a.value.is_empty()
                {
                    final_attrs.entries.push(mpos_ext4::xattr::Attr {
                        name: a.name.clone(),
                        value: Vec::new(),
                        inode: Some(ea),
                        inode_hash: self.read_inode(ea).atime,
                        value_len: a.value_len,
                    });
                    continue;
                }
                let len = a.value.len();
                let hash = csum::ea_inode_hash(seed, &a.value);
                let reuse = a
                    .inode
                    .filter(|&ea| ea != 0 && len == a.value_len && hash == a.inode_hash);
                let (ea, hash) = match reuse {
                    Some(ea) => (ea, hash),
                    None => {
                        // Same policy as Linux: a value another inode already
                        // holds is shared, not copied. The candidate must still
                        // hold these exact bytes and be able to take one more
                        // reference; a stale or unreferenceable hit falls
                        // through to a fresh inode (`docs/notes/` §3.75).
                        let candidate = self.cached_ea_inode(hash).filter(|&ea| {
                            ea != 0 && !named.contains(&ea) && self.ea_inode_holds(ea, &a.value)
                        });
                        match candidate.filter(|&ea| self.borrow_ea_inode(ea)) {
                            Some(ea) => {
                                borrowed.push(ea);
                                named.push(ea);
                                (ea, hash)
                            }
                            None => match self.create_ea_inode(&a.value) {
                                Ok((ea, hash)) => {
                                    created.push(ea);
                                    named.push(ea);
                                    (ea, hash)
                                }
                                Err(_) => {
                                    for ea in created.drain(..) {
                                        self.release_ea_inode(ea);
                                    }
                                    for ea in borrowed.drain(..) {
                                        self.release_ea_inode(ea);
                                    }
                                    return Err(Error::NoSpace);
                                }
                            },
                        }
                    }
                };
                final_attrs.entries.push(mpos_ext4::xattr::Attr {
                    name: a.name.clone(),
                    value: alloc::vec::Vec::new(),
                    inode: Some(ea),
                    inode_hash: hash,
                    value_len: len,
                });
            } else {
                final_attrs
                    .entries
                    .push(mpos_ext4::xattr::Attr::new(a.name.clone(), a.value.clone()));
            }
        }

        // The parent's `i_blocks` counts sectors itself, so a hidden inode's
        // own `i_blocks` adds directly; a `huge_file` parent counts filesystem
        // blocks and the sectors are divided by the block's sector count. The
        // sector count of one hidden block, in either unit, is what the delta
        // below is expressed in.
        let sectors_per_block = self.block_units(0);
        let parent_huge = data.flags & INODE_HUGE_FILE_FL != 0;
        let hidden_units = |sectors: u32| -> u32 {
            if parent_huge {
                sectors / sectors_per_block
            } else {
                sectors
            }
        };
        let new_hidden: u32 = final_attrs
            .entries
            .iter()
            .filter_map(|a| a.inode)
            .map(|ea| self.read_inode(ea).blocks)
            .sum();
        let hidden_delta = hidden_units(new_hidden) as i64 - hidden_units(old_hidden) as i64;
        let block_charge = self.block_units(data.flags) as i64;

        // The hidden inodes this set created are dirty in the cache; the
        // record must not name one until its bytes - the inode record and the
        // data - are on the medium, or a crash can leave the record naming an
        // inode that did not land (item 379, §3.54).
        if in_inode {
            self.barrier();
        }

        let freed_block = old_acl != 0;
        if in_inode {
            let ok = self.edit_inode_xattrs(ino, |rec| {
                if !final_attrs.store_into(rec) {
                    return false;
                }
                // No external block any more.
                set32(rec, 104, 0);
                if rec.len() > 118 {
                    set32(rec, 118, 0);
                }
                Self::net_blocks(
                    rec,
                    hidden_delta - if freed_block { block_charge } else { 0 },
                )
            });
            if !ok {
                for ea in created.drain(..) {
                    self.release_ea_inode(ea);
                }
                for ea in borrowed.drain(..) {
                    self.release_ea_inode(ea);
                }
                return Err(Error::NoSpace);
            }
        } else {
            let mut block = alloc::vec![0u8; block_size];
            if !final_attrs.store_into_block(&mut block) {
                for ea in created.drain(..) {
                    self.release_ea_inode(ea);
                }
                for ea in borrowed.drain(..) {
                    self.release_ea_inode(ea);
                }
                return Err(Error::NoSpace);
            }
            let (block_no, fresh) = if old_acl != 0 && !old_block_shared {
                (old_acl, false)
            } else {
                match self.alloc_block() {
                    Ok(no) => (no, true),
                    Err(_) => {
                        for ea in created.drain(..) {
                            self.release_ea_inode(ea);
                        }
                        for ea in borrowed.drain(..) {
                            self.release_ea_inode(ea);
                        }
                        return Err(Error::NoSpace);
                    }
                }
            };
            if self.sb.has_metadata_csum {
                let c = csum::xattr_block_csum(seed, block_no, &mut block);
                set32(&mut block, 16, c);
            }
            self.write_bytes(block_no, 0, &block);
            // The block's bytes must be durable before the record names it;
            // otherwise a crash can leave `i_file_acl` pointing at a block
            // whose write-back never happened (item 379, §3.54).
            self.barrier();
            // The parent was already charged for the old block, so only a
            // block that did not exist before adds sectors: a reused block
            // keeps the old charge and a replacement swaps one charge for
            // another (a shared old block is released after this edit).
            let charge = if old_acl == 0 { block_charge } else { 0 };
            let ok = self.edit_inode_xattrs(ino, |rec| {
                // Claim the standard extra area if the inode had none, so the
                // inode checksum's high half has its home (and the inode looks
                // like every other 256-byte inode e2fsprogs writes).
                if rec.len() > 128 && le16(rec, 128) == 0 {
                    let room = (rec.len() - 128).min(32);
                    if room >= 4 {
                        set16(rec, 128, room as u16);
                    }
                }
                // The attributes are in the block now: empty the in-inode area
                // so a reader does not see stale entries beside the block's.
                if let Some(at) = mpos_ext4::xattr::area_start(rec) {
                    set32(rec, at, 0);
                }
                set32(rec, 104, block_no as u32);
                if rec.len() > 118 {
                    set32(rec, 118, (block_no >> 32) as u32);
                }
                Self::net_blocks(rec, charge + hidden_delta)
            });
            if !ok {
                if fresh {
                    self.free_block(block_no);
                }
                for ea in created.drain(..) {
                    self.release_ea_inode(ea);
                }
                for ea in borrowed.drain(..) {
                    self.release_ea_inode(ea);
                }
                return Err(Error::NoSpace);
            }
        }

        // The commit edit itself must be durable before the storage it stops
        // naming is released: releasing first would let a crash leave the
        // freed bytes still named by the old record (item 379, §3.54).
        self.barrier();

        // The record no longer names these inodes, so they are unreferenced
        // now. Free them only after the new record is on disk: a crash between
        // the two leaves storage leaked, never an inode pointing at freed
        // space - the same order the external block's own release keeps.
        let kept: alloc::vec::Vec<u32> =
            final_attrs.entries.iter().filter_map(|a| a.inode).collect();
        for ea in old_inodes {
            if !kept.contains(&ea) {
                self.release_ea_inode(ea);
            } else if borrowed.contains(&ea) {
                // This inode was borrowed for another entry and also loses the
                // old name this set replaced: dropping the old reference now
                // leaves exactly the one the new entry owns.
                self.release_ea_inode(ea);
            }
        }
        // The inode form names no block any more, and a shared block was
        // replaced rather than rewritten. Either way this inode's reference
        // goes last, once the record that named it is on disk.
        if old_acl != 0 && (in_inode || old_block_shared) {
            self.release_xattr_block(old_acl);
        }
        Ok(())
    }

    /// Whether any metadata checksum bookkeeping applies to this mount.
    fn csums_active(&self) -> bool {
        self.sb.has_metadata_csum || self.sb.has_gdt_csum
    }

    /// Stamp the leaf block's twelve-byte trailer: the fake dirent whose
    /// `rec_len` is 12 and whose `name_len` is the format's marker, with
    /// the covered-prefix checksum in its last four octets.
    /// Stamp an extent block's tail checksum. The tail sits at the end of the
    /// node's full capacity - header plus `eh_max` twelve-byte slots - and
    /// the last four of those bytes carry the answer, the fold running over
    /// everything before them. A block written this way needs no slot beyond
    /// its stated maximum, which is why the capacity, not the live count,
    /// places the tail. (The inode-embedded root is never stamped: at four
    /// entries its tail would land on `i_generation` itself, and neither
    /// mke2fs nor e2fsck treats that word as a checksum.)
    fn stamp_extent(&self, node: &mut [u8], ino: u32, genc: u32) {
        if !self.sb.has_metadata_csum {
            return;
        }
        let max = le16(node, 4) as usize;
        let tail = EXTENT_HEADER + max * EXTENT_ENTRY;
        if tail + 4 > node.len() {
            return;
        }
        let c = csum::ext_csum(self.sb.csum_seed, ino, genc, &node[..tail]);
        set32(node, tail, c);
    }

    /// Stamp the leaf block's twelve-byte trailer: the fake dirent at the
    /// end of the block - zero inode, `rec_len` 12, the name-length marker
    /// 0xDE00 - with the covered-prefix checksum in its last four octets.
    /// A walk sees the zero inode and steps over it; a checksum reads the
    /// bytes before it and folds the directory's own number and generation
    /// in place of what a real entry would have carried there.
    fn stamp_leaf_tail(&self, page: &mut [u8], dir_ino: u32, dir_gen: u32) {
        if !self.sb.has_metadata_csum {
            return;
        }
        let bs = page.len();
        page[bs - 12..bs - 8].fill(0);
        set16(page, bs - 8, 12);
        set16(page, bs - 6, 0xDE00);
        let c = csum::dir_csum(self.sb.csum_seed, dir_ino, dir_gen, page);
        set32(page, bs - 4, c);
    }

    /// How much of a leaf directory block entries may use: the whole block,
    /// or the block less its twelve-byte checksum trailer.
    pub(crate) fn leaf_limit(&self, block_size: usize) -> usize {
        if self.sb.has_metadata_csum {
            block_size - dirent::DIR_LEAF_TAIL
        } else {
            block_size
        }
    }

    /// Stamp an index block's tail: the entry array runs from the count/limit
    /// word for `limit` slots, and the tail is its last eight bytes - a
    /// reserved word, then the checksum folded over the directory's inode
    /// number and generation, the live array (count slots, the alias entry
    /// among them), the reserved word itself and a zero where the checksum
    /// will sit (the format folds its own absence in, then writes where it
    /// was).
    fn stamp_dx_tail(&self, page: &mut [u8], entries_at: usize, dir_ino: u32, dir_gen: u32) {
        if !self.sb.has_metadata_csum {
            return;
        }
        let limit = self::dx::dx_limit(page, entries_at);
        let count = self::dx::dx_count(page, entries_at);
        let tail = entries_at + limit * 8;
        let entries_end = entries_at + count * 8;
        if tail + 8 > page.len() || entries_end > tail {
            // An index that does not leave its tail eight bytes inside the
            // block is a tree this mount will not write a checksum into -
            // there is nowhere lawful to put it.
            return;
        }
        let head = [page[tail], page[tail + 1], page[tail + 2], page[tail + 3]];
        page[tail..tail + 4].fill(0);
        let c = csum::dx_csum(
            self.sb.csum_seed,
            dir_ino,
            dir_gen,
            page,
            entries_end,
            &head,
        );
        page[tail + 4..tail + 8].copy_from_slice(&c.to_le_bytes());
    }

    /// Walk the group descriptor table and confirm every filled-in checksum
    /// says what this mount's own arithmetic says. Zero halves mean
    /// "not written yet" and pass; a wrong one means the table lies about
    /// where its groups live, which is a mount to refuse rather than a
    /// read to hope through.
    fn verify_group_descriptors(&self) -> Result<(), &'static str> {
        let bs = self.block_size();
        let desc_size = self.sb.desc_size as usize;
        let mut page = vec![0u8; bs];
        for g in 0..self.groups {
            let (block, off) = self.sb.group_desc_loc(g);
            if !self.block_is_live(block) {
                // The descriptor table is longer than the volume it describes.
                // The groups past the end cannot be read, so they cannot be
                // verified either; the walk stops there and the mount stands,
                // because an unreadable descriptor is no evidence that the
                // volume is bad - only that this one is out of reach.
                break;
            }
            self.dev.read_at(block * bs as u64, &mut page);
            let mut d = page[off..off + desc_size].to_vec();
            let stored = le16(&d, 30);
            if stored != 0 {
                let want = if self.sb.has_metadata_csum {
                    csum::gdt_csum(self.sb.csum_seed, g, &mut d)
                } else {
                    csum::gdt_csum16(&self.sb.uuid, g, &mut d)
                };
                if want != stored {
                    return Err("ext4 group descriptor checksum does not match");
                }
            }
            // The bitmap halves, and the counts they are supposed to sum to.
            // A descriptor is two promises: the checksum word says the bits
            // are what it folded, and the free counts say how many of those
            // bits are zero. e2fsck checks both; a writable mount that skips
            // the second hands the allocator a number that disagrees with
            // the map it allocates from - "no space" on an empty group, or a
            // free inode the bitmap already calls taken (§3.67).
            let g0 = self.group(g);
            let blk_sum = le16(&d, 24) as u32
                | if desc_size >= 64 {
                    (le16(&d, 56) as u32) << 16
                } else {
                    0
                };
            let blk_free = le16(&d, 12) as u32
                | if self.sb.has_64bit {
                    (le16(&d, 44) as u32) << 16
                } else {
                    0
                };
            if g0.block_bitmap != 0 && self.block_is_live(g0.block_bitmap) {
                self.dev.read_at(g0.block_bitmap * bs as u64, &mut page);
                // One bitmap bit is one allocation unit: a block, or - on a
                // `bigalloc` volume - a cluster. The map is its group's unit
                // count / 8 bytes, which is the page on the standard group
                // sizes and smaller when clusters make the group's map.
                let ratio = self.sb.blocks_per_cluster() as u64;
                let group_units = if ratio > 1 {
                    u64::from(self.sb.blocks_per_group) / ratio
                } else {
                    u64::from(self.sb.blocks_per_group)
                };
                let map_len = (group_units.div_ceil(8) as usize).min(bs);
                // A group whose block bitmap is still uninitialized (the
                // descriptor's `_BLOCK_UNINIT`, laid down by the first
                // allocation, §3.104/§3.111) has no written bitmap to compare:
                // its descriptor excludes the group's local metadata while the
                // page is zeros on purpose. Checking either promise there reads
                // the layout that is not in use.
                let blk_uninit = g0.flags & GROUP_BLOCK_UNINIT != 0;
                if blk_sum != 0 && !blk_uninit {
                    let want = if self.sb.has_metadata_csum {
                        csum::bitmap_csum(self.sb.csum_seed, &page[..map_len])
                    } else {
                        u32::from(csum::bitmap_csum16(&self.sb.uuid, g, &page[..map_len]))
                    };
                    if want != blk_sum {
                        return Err("ext4 block bitmap checksum does not match");
                    }
                }
                // Bit b is unit first_data_block + g*bpg + b (in blocks, then
                // divided into clusters); a group's last one may reach past
                // `blocks_count`, and those bits are not the map's promise. The
                // count is in valid units - blocks, or clusters on bigalloc.
                let first = self.sb.first_data_block as u64
                    + u64::from(g) * u64::from(self.sb.blocks_per_group);
                let valid_blocks =
                    self.sb
                        .blocks_count
                        .saturating_sub(first)
                        .min(u64::from(self.sb.blocks_per_group)) as usize;
                let valid = valid_blocks.div_ceil(ratio.max(1) as usize);
                if blk_sum != 0 && !blk_uninit {
                    let used = bits_set(&page[..map_len], valid);
                    if u64::from(blk_free) != valid as u64 - u64::from(used) {
                        return Err(if ratio > 1 {
                            "ext4 cluster bitmap disagrees with the descriptor's free-cluster count"
                        } else {
                            "ext4 block bitmap disagrees with the descriptor's free-block count"
                        });
                    }
                }
            }
            // The inode bitmap's half of the same thing. Its fold covers only
            // the bits the group's inode count fills, which is why the length
            // is `inodes_per_group / 8` and not the block; its count covers
            // only the inodes the volume actually has.
            let ino_sum = le16(&d, 26) as u32
                | if desc_size >= 64 {
                    (le16(&d, 58) as u32) << 16
                } else {
                    0
                };
            let ino_free = le16(&d, 14) as u32
                | if self.sb.has_64bit {
                    (le16(&d, 46) as u32) << 16
                } else {
                    0
                };
            if g0.inode_bitmap != 0 && self.block_is_live(g0.inode_bitmap) {
                self.dev.read_at(g0.inode_bitmap * bs as u64, &mut page);
                let ino_len = (self.sb.inodes_per_group as usize).div_ceil(8);
                if ino_sum != 0 {
                    let want = if self.sb.has_metadata_csum {
                        csum::bitmap_csum(self.sb.csum_seed, &page[..ino_len.min(page.len())])
                    } else {
                        u32::from(csum::bitmap_csum16(
                            &self.sb.uuid,
                            g,
                            &page[..ino_len.min(page.len())],
                        ))
                    };
                    if want != ino_sum {
                        return Err("ext4 inode bitmap checksum does not match");
                    }
                }
                if ino_sum != 0 {
                    let valid = self
                        .sb
                        .inodes_count
                        .saturating_sub(g * self.sb.inodes_per_group)
                        .min(self.sb.inodes_per_group) as usize;
                    let used = bits_set(&page, valid);
                    if u64::from(ino_free) != valid as u64 - u64::from(used) {
                        return Err(
                            "ext4 inode bitmap disagrees with the descriptor's free-inode count",
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// Recompute everything a group's own bits depend on: the two bitmap
    /// checksum halves and the group descriptor checksum. Call it after any
    /// write that changed a bitmap or a descriptor's counts - the halves are
    /// stored in the descriptor, so one call leaves the group self-consistent.
    pub(crate) fn refresh_group_csums(&self, group: u32) {
        if !self.csums_active() {
            return;
        }
        let g = self.group(group);
        if !self.group_is_live(&g) {
            // A descriptor whose bitmaps are not on the disk has nothing to
            // checksum, and writing a checksum over the answer a read of an
            // absent block would have given is how a small piece of damage
            // becomes a volume that no longer mounts.
            return;
        }
        let bs = self.block_size();
        // The bitmaps are read **through the cache**, not off the device: the
        // cache is write-back, so the newest bits - the ones this descriptor
        // is about to checksum - may not have reached the disk yet. A direct
        // read here stamped the descriptor with the checksum of the *old*
        // bitmap and left a volume that would not remount ("ext4 block bitmap
        // checksum does not match").
        let mut blk = vec![0u8; bs];
        self.read_bytes(g.block_bitmap, 0, &mut blk);
        let ino_len = (self.sb.inodes_per_group as usize).div_ceil(8);
        let mut inob = vec![0u8; bs];
        self.read_bytes(g.inode_bitmap, 0, &mut inob);
        // The block bitmap's checksum covers its **live** bytes only: one bit
        // per allocation unit, rounded up - the whole block only when the
        // group holds the standard eight units per KiB. A group the tool
        // stepped down in whole eights (a 256 MiB cluster's 8184 units, §3.110)
        // has a 1023-byte map, and checksumming all 1024 bytes stamped a value
        // `e2fsck` refused (`块位图与校验和不符`).
        let ratio = self.sb.blocks_per_cluster() as usize;
        let units = (self.sb.blocks_per_group as usize) / ratio.max(1);
        let map_len = units.div_ceil(8).min(bs);
        let (bsum, isum) = if self.sb.has_metadata_csum {
            (
                csum::bitmap_csum(self.sb.csum_seed, &blk[..map_len]),
                csum::bitmap_csum(self.sb.csum_seed, &inob[..ino_len]),
            )
        } else {
            (
                u32::from(csum::bitmap_csum16(&self.sb.uuid, group, &blk)),
                u32::from(csum::bitmap_csum16(&self.sb.uuid, group, &inob[..ino_len])),
            )
        };
        let desc_size = self.sb.desc_size as usize;
        let (desc_block, desc_off) = self.sb.group_desc_loc(group);
        let meta = self.sb.has_metadata_csum;
        let seed = self.sb.csum_seed;
        let uuid = self.sb.uuid;
        self.update_block(desc_block, |page| {
            set16(page, desc_off + 24, bsum as u16);
            set16(page, desc_off + 26, isum as u16);
            if desc_size >= 64 {
                set16(page, desc_off + 56, (bsum >> 16) as u16);
                set16(page, desc_off + 58, (isum >> 16) as u16);
            }
            let d = &mut page[desc_off..desc_off + desc_size];
            let c = if meta {
                csum::gdt_csum(seed, group, d)
            } else {
                csum::gdt_csum16(&uuid, group, d)
            };
            set16(page, desc_off + 30, c);
            true
        });
    }

    /// Read `f`'s leaf directory block and, when the format asks for one,
    /// leave a valid trailer checksum behind in the fake twelve-byte tail at
    /// the block's end - the tail the dirent walk never names, whose
    /// `rec_len` of 12 and `name_len` of 0xDE00 are the format's own marks.
    /// Indexed blocks carry their tail where the index entries end, so the
    /// dx code fixes those at its own write sites; this is the leaf shape.
    fn update_dir_block(
        &self,
        block: u64,
        dir_ino: u32,
        dir_gen: u32,
        f: impl FnOnce(&mut [u8]) -> bool,
    ) -> bool {
        if !self.sb.has_metadata_csum {
            return self.update_block(block, f);
        }
        self.update_block(block, |page| {
            // An entry that still runs over the trailer's home gives the
            // overhang back first; then the edit, then the trailer whose
            // checksum covers whatever the block now holds.
            let trimmed = trim_dir_tail(page, page.len() - dirent::DIR_LEAF_TAIL);
            let wrote = f(page);
            if !wrote && !trimmed {
                return false;
            }
            self.stamp_leaf_tail(page, dir_ino, dir_gen);
            true
        })
    }
}

// ---- the VFS seam ----

/// An ext2 filesystem mounted through the VFS.
pub struct Ext4Fs {
    core: Arc<Core>,
}

impl Ext4Fs {
    /// Push every dirty block to the device, the `fsync` side of the
    /// write-back trade (`Core::flush_all`).
    ///
    /// The sync doors now say [`Core::barrier`] instead - they must ask the
    /// device too - so this is the test's way to reach the first half alone
    /// and measure a crash between the transport write and the device flush
    /// (§3.55). No non-test caller is left, which is why it is test-only.
    #[cfg(all(test, not(target_os = "none")))]
    pub(crate) fn flush_all(&self) {
        self.core.flush_all();
        self.core.checkpoint_pending();
    }
}

impl FileSystem for Ext4Fs {
    fn root(&self) -> Arc<dyn Inode> {
        self.inode_of(ROOT_INO)
    }

    /// `sync(2)`/`syncfs(2)`'s answer for this filesystem: hand the dirty
    /// blocks to the device **and** ask the device to make its own cache
    /// durable. Without the first half a caller's `sync` returned success
    /// while up to `DIRTY_WATERMARK` blocks existed only in the cache (§3.37);
    /// without the second it returned success while the device's write cache
    /// still held them, which is not what `sync` promises (`docs/notes/`
    /// §3.55, item 380).
    fn sync(&self) {
        self.core.barrier();
    }

    /// What `/proc/mounts` calls this filesystem. The driver is one, the name
    /// is not: an image that maps files with extents is what every other
    /// operating system calls ext4, and reporting it as ext2 tells `mount`
    /// and anything reading that file a lie about the disk underneath.
    fn name(&self) -> &'static str {
        if self.core.sb.has_extents {
            "ext4"
        } else {
            "ext2"
        }
    }

    fn read_only(&self) -> bool {
        self.core
            .read_only
            .load(core::sync::atomic::Ordering::Relaxed)
    }

    fn set_read_only(&self, read_only: bool) {
        self.core.set_read_only(read_only);
    }

    fn statfs(&self) -> Option<crate::vfs::FsStats> {
        // The free counters live on the group descriptors, the same place
        // every allocation bumps them (`bump_free`), so a df right after a
        // write storm reads what is actually on the disk.
        let mut free_blocks = 0u64;
        let mut free_inodes = 0u64;
        for g in 0..self.core.groups {
            let desc = self.core.group(g);
            // A descriptor counts allocation units; the report is in blocks, so
            // a bigalloc volume's cluster counts are multiplied out (§3.72).
            free_blocks +=
                u64::from(desc.free_blocks) * u64::from(self.core.sb.blocks_per_cluster());
            free_inodes += desc.free_inodes as u64;
        }
        Some(crate::vfs::FsStats {
            bsize: self.core.block_size() as u64,
            blocks: self.core.sb.blocks_count,
            bfree: free_blocks,
            bavail: free_blocks,
            files: self.core.sb.inodes_count as u64,
            ffree: free_inodes,
        })
    }
}

impl Ext4Fs {
    /// Mount the filesystem on `dev`, validating the superblock. The device
    /// must already be quiescent; all state lives on the disk plus the
    /// write-through cache.
    pub fn mount(dev: Arc<dyn BlockDev>) -> Result<Ext4Fs, &'static str> {
        Ok(Ext4Fs {
            core: Arc::new(Core::mount(dev)?),
        })
    }

    pub fn inode_of(&self, ino: u32) -> Arc<dyn Inode> {
        self.core.handle(ino)
    }
}

/// One inode of one ext2 mount: a handle to a *specific incarnation* of an
/// inode number.
///
/// The on-disk header is read through the cache on every operation, so two
/// handles to the same inode cannot disagree - and `generation` is what keeps
/// that sentence true when the number is recycled. An inode number is put back
/// into the bitmap the moment its last name goes (`unlink`), so the next
/// `create` can be handed the same number for a different file; a bare
/// `(fs, ino)` handle would then answer about the replacement. The generation
/// is captured when the handle is made and every read checks it, which turns
/// "answer about somebody else's file" into an honest refusal (`ESTALE`, the
/// answer Linux gives a handle it can no longer vouch for).
pub struct Ext4Ino {
    /// The disk-backed attribute store, borrowing nothing beyond this inode's
    /// own `Arc<Core>` so `xattr_store()` can lend it for the caller's lifetime.
    xattrs: Ext4Xattrs,
    fs: Arc<Core>,
    ino: u32,
    generation: u32,
    /// Where the last read through this handle ended, in bytes.
    ///
    /// One purpose only: telling a **sequential** stream from a random one, so
    /// that a whole-block demand that continues the previous read may ask for a
    /// full device run while a random one still asks for exactly its block.
    /// Measured on the loader's own stream (`docs/notes/` §10.7a): an `execve`
    /// of the 21 753 664-byte image read **4 641 times, one block each**, and
    /// paid `read=617…698 ms` for it; asking a run per block brought the same
    /// reads to `383…443 ms` and the whole `execve` from ~650 ms to ~395 ms.
    /// The hint is a race between two readers of one handle at worst - it
    /// decides whether a run is *fetched*, never which bytes a read answers.
    read_end: core::sync::atomic::AtomicU64,
}

impl Ext4Ino {
    fn wrap(&self, ino: u32) -> Arc<dyn Inode> {
        self.fs.handle(ino)
    }

    /// This handle's inode header, or `ESTALE` if the number now belongs to a
    /// newer incarnation.
    ///
    /// Every `self.ino` read goes through here. The alternative - reading the
    /// slot and hoping - is what made a live descriptor answer `/t-a.bin` after
    /// its name was gone and the number was reused; a refusal is the answer
    /// that cannot describe somebody else's file.
    fn data(&self) -> VfsResult<InodeData> {
        if self.generation != self.fs.generation_of(self.ino) {
            return Err(VfsError::Stale);
        }
        // On a `metadata_csum` volume a record whose checksum disagrees is
        // damage the reference checker refuses too (§3.64); `EUCLEAN` is the
        // answer §3.33 measured for an inode `ext4_iget` refuses.
        let data = self.fs.read_inode_checked(self.ino)?;
        // The inode's residue covers its own record; the blocks its index
        // entries name have a trailer of their own (§3.66).
        if !self.fs.extent_tree_ok(self.ino, &data) {
            return Err(VfsError::Unclean);
        }
        Ok(data)
    }

    /// The same read, for the doors whose signature has no error to carry: the
    /// metadata/timestamp getters `stat` fills in, where a stale handle answers
    /// zeroes rather than a wrong file. Documented at each one.
    fn data_or_empty(&self) -> InodeData {
        self.data().unwrap_or(InodeData::EMPTY)
    }

    fn require_dir(&self) -> VfsResult<()> {
        if vfs_kind(&self.data()?) == NodeKind::Dir {
            Ok(())
        } else {
            Err(VfsError::NotDir)
        }
    }
}

/// A disk-backed attribute store: the inode whose attributes live in its extra
/// area or in an external xattr block, and the filesystem that writes them
/// back. Implemented here rather than on [`Ext4Ino`] so the four operations go
/// through `Core`'s one-block edits and have their checksums recomputed in the
/// same update (`docs/notes/` §3.52, §3.52b).
struct Ext4Xattrs {
    fs: Arc<Core>,
    ino: u32,
}

impl Ext4Xattrs {
    /// Every attribute this inode has: the ones in its extra area, the ones in
    /// its external block, and the entries that name a hidden attribute inode.
    /// The three are one namespace - a `user.*` name is in exactly one place -
    /// so the protocol questions are answered over the union, and
    /// `store_xattrs` decides afresh which place the whole set goes.
    ///
    /// The values that live in hidden inodes are **not** loaded here: a caller
    /// that wants one reads it in [`Self::entry_value`], so a `get` costs one
    /// entry's bytes and a `list` costs none, however many large values the set
    /// holds. A reference whose inode or hash does not answer is refused as
    /// absent there, the same treatment a damaged xattr block gets
    /// (`docs/notes/` §3.52b, §3.52c).
    fn attrs(&self) -> Option<mpos_ext4::xattr::Attributes> {
        let record = self.fs.inode_record(self.ino)?;
        let mut attrs = mpos_ext4::xattr::Attributes::from_record(&record);
        let data = InodeData::parse(&record);
        if data.file_acl != 0
            && let Some(block) = self.fs.xattr_block(data.file_acl as u64)
        {
            attrs
                .entries
                .extend(mpos_ext4::xattr::Attributes::from_block(&block).entries);
        }
        Some(attrs)
    }

    /// The bytes of one attribute: the inline ones are already in the record,
    /// an inode-backed value is read through its hidden inode and its CRC is
    /// checked against the one the entry carries. `None` is the absent answer a
    /// missing inode or a mismatched hash gets.
    fn entry_value(&self, a: &mpos_ext4::xattr::Attr) -> Option<Vec<u8>> {
        match a.inode {
            None => Some(a.value.clone()),
            Some(ea) => self.fs.read_ea_inode(ea, a.value_len).map(|(v, _)| v),
        }
    }
}

impl crate::vfs::xattr::XattrOps for Ext4Xattrs {
    fn get(&self, name: &str, buf: Option<&mut [u8]>) -> Result<usize, crate::vfs::xattr::Error> {
        use crate::vfs::xattr::Error;
        let attrs = self.attrs().ok_or(Error::NoData)?;
        let a = attrs
            .entries
            .iter()
            .find(|a| a.name == name)
            .ok_or(Error::NoData)?;
        // `Attr::new` keeps `value_len` equal to the inline bytes; an entry read
        // off disk carries the on-disk `e_value_size` instead. The size probe
        // needs only that number, never the hidden inode's bytes.
        let len = if a.inode.is_some() {
            a.value_len
        } else {
            a.value.len()
        };
        match buf {
            None => Ok(len),
            Some(buf) if buf.len() < len => Err(Error::Range),
            Some(buf) => {
                let value = self.entry_value(a).ok_or(Error::NoData)?;
                if value.len() != len {
                    return Err(Error::NoData);
                }
                buf[..len].copy_from_slice(&value);
                Ok(len)
            }
        }
    }

    fn set(&self, name: &str, value: &[u8], flags: u32) -> Result<(), crate::vfs::xattr::Error> {
        use crate::vfs::xattr::{Error, XATTR_CREATE, XATTR_REPLACE};
        if value.len() > crate::vfs::xattr::VALUE_MAX {
            return Err(Error::TooBig);
        }
        crate::vfs::xattr::check_flags(flags)?;
        // Hold the log's gate across the read-modify-write without moving
        // these edits into an operation: `store_xattrs` orders its storage
        // with explicit barriers, which need the cache write-back path.
        let _gate = self.fs.journal_gate.acquire();
        let mut attrs = self.attrs().ok_or(Error::NoSpace)?;
        let at = attrs.entries.iter().position(|a| a.name == name);
        if at.is_some() && flags & XATTR_CREATE != 0 {
            return Err(Error::Exists);
        }
        if at.is_none() && flags & XATTR_REPLACE != 0 {
            return Err(Error::NoData);
        }
        match at {
            Some(i) => {
                // An inode-backed value was not loaded with the namespace: read
                // the one entry a replacing `set` is about, so an identical set
                // stays a no-op rather than moving 64 KiB through a new inode.
                let same = match attrs.entries[i].inode {
                    Some(_) => self
                        .entry_value(&attrs.entries[i])
                        .is_some_and(|old| old == value),
                    None => attrs.entries[i].value == value,
                };
                if same {
                    return Ok(());
                }
                attrs.entries[i] = mpos_ext4::xattr::Attr::new(name.to_string(), value.to_vec());
            }
            None => attrs.entries.push(mpos_ext4::xattr::Attr::new(
                name.to_string(),
                value.to_vec(),
            )),
        }
        self.fs.store_xattrs(self.ino, &attrs)
    }

    fn remove(&self, name: &str) -> Result<(), crate::vfs::xattr::Error> {
        use crate::vfs::xattr::Error;
        let _gate = self.fs.journal_gate.acquire();
        let mut attrs = self.attrs().ok_or(Error::NoData)?;
        let Some(at) = attrs.entries.iter().position(|a| a.name == name) else {
            return Err(Error::NoData);
        };
        attrs.entries.remove(at);
        self.fs.store_xattrs(self.ino, &attrs)
    }

    fn list(&self, buf: Option<&mut [u8]>) -> Result<usize, crate::vfs::xattr::Error> {
        use crate::vfs::xattr::Error;
        let attrs = self.attrs().ok_or(Error::NoData)?;
        let mut total = 0usize;
        for a in &attrs.entries {
            total += a.name.len() + 1;
        }
        match buf {
            None => Ok(total),
            Some(buf) if buf.len() < total => Err(Error::Range),
            Some(buf) => {
                let mut at = 0;
                for a in &attrs.entries {
                    let end = at + a.name.len();
                    buf[at..end].copy_from_slice(a.name.as_bytes());
                    buf[end] = 0;
                    at = end + 1;
                }
                Ok(total)
            }
        }
    }
}

impl Ext4Ino {
    /// The record bytes an inline body lives in (§3.59).
    fn inline_record(&self) -> VfsResult<Vec<u8>> {
        self.fs.inode_record(self.ino).ok_or(VfsError::Corrupt)
    }

    /// The listing of an inline directory: the two dot entries the format does
    /// not store, then the real entries from the inode record's body.
    ///
    /// The cookies are ours rather than the block walk's: `.` at 0, `..` at 1,
    /// and a real entry at `4 + at` - offsets a kept entry keeps across a
    /// deletion elsewhere, which is the whole reason the block walk hands out
    /// byte offsets (measured, `docs/notes/` §3.59).
    fn inline_dir_entries(&self, dir: &InodeData) -> VfsResult<Vec<(u64, String, NodeKind)>> {
        let record = self.inline_record()?;
        let body = mpos_ext4::inode::inline_dir_body(&record, dir.size as usize)
            .ok_or(VfsError::Corrupt)?;
        let mut found: Vec<(u64, String, NodeKind)> = Vec::new();
        found.push((0u64, String::from("."), NodeKind::Dir));
        found.push((1u64, String::from(".."), NodeKind::Dir));
        dirent::dir_walk_at(body, |at, _ino, ftype, name| {
            let Ok(name) = core::str::from_utf8(name) else {
                return true;
            };
            let kind = match ftype {
                FT_DIR => NodeKind::Dir,
                FT_SYMLINK => NodeKind::Symlink,
                FT_CHRDEV => NodeKind::CharDev,
                _ => NodeKind::File,
            };
            found.push((4 + at as u64, String::from(name), kind));
            true
        });
        Ok(found)
    }

    /// The create behind [`Inode::create`] and [`Inode::create_with_mode`]:
    /// the inode record, its mode and the name land in one operation, so a
    /// create that was asked for a mode costs one journal transaction instead
    /// of a create followed by a second one carrying the mode.
    fn make_child(
        &self,
        name: &str,
        kind: NodeKind,
        rdev: Option<(u32, u32)>,
        mode: Option<u32>,
    ) -> VfsResult<Arc<dyn Inode>> {
        self.fs.writable()?;
        if matches!(kind, NodeKind::Symlink | NodeKind::Socket) {
            // A link is made of a target rather than a kind, and a socket's
            // S_IFSOCK is not an inode type this filesystem writes.
            return Err(VfsError::Unsupported);
        }
        if matches!(kind, NodeKind::CharDev | NodeKind::BlockDev) && rdev.is_none() {
            // A device node without a number would make `st_rdev` name a
            // device nobody asked for; the door that made it must supply one.
            return Err(VfsError::Invalid);
        }
        let ftype = match kind {
            NodeKind::Dir => FT_DIR,
            NodeKind::CharDev | NodeKind::BlockDev => FT_CHRDEV,
            _ => FT_REG,
        };
        // One operation (§3.84): the inode's record and bitmaps, its data
        // blocks, the parent's count and the directory entry that names it are
        // one journal transaction, so a crash leaves the name and an inode the
        // name can reach - never a directory entry naming an inode that was
        // never written. An error inside the operation frees the fresh inode
        // before the transaction is closed, so a failure leaves no name either.
        // The gate is taken before the parent is read: a snapshot taken before
        // another core's create or remove would overwrite that operation's
        // count, size and mapping when written back.
        self.fs.begin_operation();
        let created = (|| -> VfsResult<Arc<dyn Inode>> {
            let mut dir = self.data()?;
            self.require_dir()?;
            if self.fs.dir_lookup(self.ino, &dir, name)?.is_some() {
                return Err(VfsError::Exists);
            }
            let mut child = None;
            let outcome = (|| -> VfsResult<u32> {
                let c = self.fs.new_inode(kind, self.ino, rdev, mode)?;
                child = Some(c);
                if kind == NodeKind::Dir {
                    // The child's ".." is a link to us, on top of its own ".".
                    dir.links += 1;
                }
                self.fs.dir_add(&mut dir, self.ino, name, c, ftype)?;
                self.fs.write_inode(self.ino, &dir);
                Ok(c)
            })();
            if let (Err(_), Some(c)) = (&outcome, child) {
                self.fs.free_inode(c);
            }
            outcome.map(|c| self.wrap(c))
        })();
        self.fs.end_operation();
        created
    }

    /// The `O_TMPFILE` create behind both trait spellings, with the mode in
    /// the same operation as the inode.
    fn make_tmpfile(&self, mode: Option<u32>) -> VfsResult<Arc<dyn Inode>> {
        self.fs.writable()?;
        // One operation (§3.86): the record, its bitmap bit and the group and
        // superblock counts are one transaction, so a crash leaves a whole
        // unnamed inode or no allocation - never a bitmap bit for a record
        // nobody wrote (the `独立的 inode` shape a checker cannot repair) or a
        // record the allocator does not know is taken.
        self.fs.begin_operation();
        let created = (|| -> VfsResult<Arc<dyn Inode>> {
            self.require_dir()?;
            let child = self.fs.new_inode(NodeKind::File, self.ino, None, mode)?;
            let mut data = self.fs.read_inode(child);
            data.links = 0;
            self.fs.write_inode(child, &data);
            Ok(self.wrap(child))
        })();
        self.fs.end_operation();
        created
    }
}

impl Inode for Ext4Ino {
    /// A regular file's blocks are storage a mapping can be filled from; a
    /// directory is not, and Linux answers `mmap` of one with `ENODEV` - the
    /// kind, not the filesystem, is the question (measured, the `mmapdir` probe).
    fn mappable(&self) -> bool {
        matches!(self.data().map(|data| vfs_kind(&data)), Ok(NodeKind::File))
    }

    fn metadata(&self) -> Metadata {
        let data = self.data_or_empty();
        let kind = vfs_kind(&data);
        Metadata {
            ino: self.ino as Ino,
            kind,
            // The directory's inode size - the byte length of its dirent
            // blocks - is what Linux's own ext2 reports, and what `ls -l`
            // prints. Zeroing it made every directory read as empty of
            // content as a stat could suggest.
            size: data.size,
        }
    }

    /// The number this handle was built with: free, and the half of the
    /// process-exit key that must not become a device read.
    fn number(&self) -> u64 {
        self.ino as u64
    }

    /// Keep this number's table entry and blocks until the mapping goes.
    ///
    /// See [`crate::vfs::Inode::hold_number`] for the promise and
    /// [`Core::pinned`] for the bookkeeping. Its whole job here is the count:
    /// `unlink` asks whether anything is still mapping the file, and this is
    /// the answer it gets.
    fn hold_number(&self) {
        self.fs.pin_number(self.ino);
    }

    /// Release the count [`Self::hold_number`] took, and - if the last name
    /// went while it was held - mark the number ready to be freed.
    ///
    /// This runs in `Drop`, which may be a process exit inside the task
    /// table's critical section, so it only touches memory: the bits and the
    /// block pointers stay on disk until [`Core::drain_ready`] frees them from
    /// a task-context allocator call.
    fn release_number(&self) {
        self.fs.unpin_number(self.ino);
    }

    fn mode(&self) -> u32 {
        (self.data_or_empty().mode as u32) & 0o7777
    }

    fn xattr_store(&self) -> Option<crate::vfs::xattr::XattrStore<'_>> {
        // An inode smaller than the parsed header has no `i_file_acl` word to
        // name a block with, so it cannot hold attributes at all; a node that
        // cannot answers `None` and gets EOPNOTSUPP. A 128-byte inode lacks the
        // extra area but still has `i_file_acl` and, on an `ea_inode` volume,
        // the hidden-inode form for a value no block holds.
        if self.fs.sb.inode_size as usize <= INODE_PARSED {
            return None;
        }
        // The store lives on this inode and borrows its own `Arc<Core>`; each
        // operation re-reads the record and writes it back in one block update.
        Some(crate::vfs::xattr::XattrStore::Disk(&self.xattrs))
    }

    /// A device node's number, as `st_rdev` reports it. The format decodes it
    /// from `i_block[0]`/`i_block[1]` in whichever of the two encodings the
    /// number needed; every other inode answers `None`, so a regular file whose
    /// first block pointer happens to look like a device number is not
    /// described as one.
    fn rdev(&self) -> Option<(u32, u32)> {
        self.data_or_empty().rdev
    }

    /// Every ext4 inode carries a mode, so a zero here is `chmod 000` rather
    /// than "nobody said" - the distinction a permission check turns on.
    fn keeps_modes(&self) -> bool {
        true
    }

    fn owner(&self) -> (u32, u32) {
        let data = self.data_or_empty();
        (data.uid as u32, data.gid as u32)
    }

    /// Store the owner, `chown`'s half of the model. The inode keeps sixteen
    /// bits of each id, so a larger one is kept as its low half rather than
    /// dropped: a filesystem that cannot hold the whole number should still
    /// answer with something the caller recognises.
    fn set_owner(&self, uid: u32, gid: u32) {
        // One operation (§3.130): the record is one journal transaction, so a
        // hard poweroff cannot leave a half-written inode behind a name. The
        // gate is taken before the record is read, or two writers of one
        // directory inode overwrite each other's count with a stale snapshot.
        self.fs.begin_operation();
        if let Ok(mut data) = self.data() {
            data.uid = uid as u16;
            data.gid = gid as u16;
            self.fs.write_inode(self.ino, &data);
        }
        self.fs.end_operation();
    }

    /// Store the permission bits - the low twelve - on the inode.
    ///
    /// This is what makes a package install real. `apk` writes each extracted
    /// file's mode through `open(O_CREAT, mode)` and through `chmod`, and a
    /// kernel that accepts both and stores neither hands every binary back as
    /// 0644: a setuid helper like `doas` or `sudo` then refuses to run at all -
    /// "not installed setuid" - and an executable script comes out
    /// non-executable, which is the same gate OpenRC's service check is built
    /// on. The bits above the twelve are the node's *kind*, which the inode
    /// already carries and this must not disturb.
    fn set_mode(&self, mode: u32) {
        // One operation (§3.130), the same promise `set_owner` makes.
        self.fs.begin_operation();
        if let Ok(mut data) = self.data() {
            data.mode = (data.mode & !0o7777) | (mode as u16 & 0o7777);
            self.fs.write_inode(self.ino, &data);
        }
        self.fs.end_operation();
    }

    /// The inode's attribute flags: `i_flags` off the on-disk record, which is
    /// the word `lsattr` prints and the one `FS_IOC_GETFLAGS` returns. Every
    /// file this driver creates carries the extent bit, so `lsattr` shows the
    /// `e` that tells a reader the blocks are a tree.
    fn flags(&self) -> VfsResult<u32> {
        Ok(self.data()?.flags)
    }

    /// Move them, refusing anything this kernel cannot keep.
    ///
    /// The word is *persisted* rather than remembered: a flag that a remount
    /// forgot would be a promise that lasted until the next boot, and the
    /// on-disk inode is where Linux keeps it too. The three bits the driver
    /// owns - the extent tree, the directory index, the block-counting unit -
    /// are carried over untouched by
    /// [`apply_flag_change`](crate::vfs::apply_flag_change), because they
    /// describe a layout already chosen rather than a promise a caller can make.
    ///
    /// The capability the two privileged flags need is checked by the caller,
    /// `syscall/linux/fs.rs`: it is a fact about the *caller*, and no
    /// filesystem can know it.
    fn set_flags(&self, flags: u32) -> VfsResult<()> {
        // A read-only mount refuses the write, as it refuses every other one.
        self.fs.writable()?;
        // One operation (§3.130), the same promise the other record setters
        // make.
        self.fs.begin_operation();
        let outcome = (|| -> VfsResult<()> {
            let mut data = self.data()?;
            data.flags = crate::vfs::apply_flag_change(
                data.flags,
                flags,
                INODE_EXTENTS_FL | INODE_INDEX_FL | INODE_HUGE_FILE_FL,
            )?;
            self.fs.write_inode(self.ino, &data);
            Ok(())
        })();
        self.fs.end_operation();
        outcome
    }

    /// Set the access and modification clocks, `utimensat`'s whole job. The
    /// change clock moves with the metadata, so it is stamped with the current
    /// time here rather than taken from the caller - exactly what Linux does,
    /// and what makes `ls -lc` show the touch and not the file's age.
    fn set_times(&self, atime: u64, mtime: u64) -> VfsResult<()> {
        // One operation (§3.130), the same promise the other record setters
        // make.
        self.fs.begin_operation();
        let outcome = (|| -> VfsResult<()> {
            let mut data = self.data()?;
            data.atime = atime as u32;
            data.mtime = mtime as u32;
            data.ctime = now();
            self.fs.write_inode(self.ino, &data);
            Ok(())
        })();
        self.fs.end_operation();
        outcome
    }

    /// Linux's `relatime_need_update`: move `i_atime` only when the recorded one
    /// has nothing to say since - it is not newer than the inode's mtime or
    /// ctime, or it is a day old. The comparison is `<=`, measured on a current
    /// host (`docs/notes/probes/probe_atime.c`, Linux 7.2.11): a freshly created file,
    /// whose three clocks are equal, **does** move its atime on the first read;
    /// the `atime < ctime` shape this kernel carried did not, and missed the
    /// mtime half entirely.
    ///
    /// The inode's own `A` flag is asked first and it is not the same question
    /// as a mount's `noatime`: this one is a promise about *this file*, made by
    /// whoever set it, and it holds wherever the filesystem is mounted.
    fn touch_atime(&self, now: u64) -> VfsResult<()> {
        const DAY: u32 = 86_400;
        let stamp = now as u32;
        let due = |data: &InodeData| {
            data.flags & crate::vfs::FS_NOATIME_FL == 0
                && (data.atime <= data.mtime
                    || data.atime <= data.ctime
                    || stamp.saturating_sub(data.atime) >= DAY)
        };
        if !due(&self.data()?) {
            return Ok(());
        }
        // One operation (§3.130): the atime a read moves is a metadata
        // edit like any other, and a hard poweroff must not leave it
        // half-applied. Re-read inside the gate so the write is not based on
        // a snapshot another core has changed.
        self.fs.begin_operation();
        let outcome = (|| -> VfsResult<()> {
            let mut data = self.data()?;
            if due(&data) {
                data.atime = stamp;
                self.fs.write_inode(self.ino, &data);
            }
            Ok(())
        })();
        self.fs.end_operation();
        outcome
    }

    /// The file's last write, off the on-disk inode. This is the number apk
    /// judges a cached index by, and the one `make` compares against its
    /// sources.
    fn mtime(&self) -> u64 {
        self.data_or_empty().mtime as u64
    }

    /// The read and metadata-change clocks, off the on-disk inode. ext2 keeps
    /// all three; a `stat` that reported mtime for them threw away the ctime
    /// the disk already had.
    fn atime(&self) -> u64 {
        self.data_or_empty().atime as u64
    }

    fn ctime(&self) -> u64 {
        self.data_or_empty().ctime as u64
    }

    /// `i_links_count`: how many names reach this inode. This is the whole
    /// point of a hard link as `stat` sees it - after `ln a b`, both names
    /// report two, and the file is only freed when the count reaches zero.
    fn nlink(&self) -> Option<u64> {
        Some(self.data_or_empty().links as u64)
    }

    /// Whether every name that reached *this* file is gone.
    ///
    /// Two ways to know, and the second is the one a recycled number taught us
    /// to ask (§6.71a): the slot says no names are left, or the number has been
    /// handed to a newer incarnation - which means this handle's file lost its
    /// last name, whatever the slot holds now. Answering from the slot alone
    /// made this door race with allocation order: it read `/t-a.bin` after the
    /// name was gone, because a filler had already taken the number.
    fn name_is_gone(&self) -> bool {
        self.generation != self.fs.generation_of(self.ino)
            || self.fs.read_inode(self.ino).links == 0
    }

    fn lookup(&self, name: &str) -> VfsResult<Arc<dyn Inode>> {
        self.require_dir()?;
        let dir = self.data()?;
        // An inline directory's body starts with its parent's number and then
        // the real entries; the format stores neither `.` nor `..`, so those
        // two questions are answered from the record itself (§3.59).
        if dir.flags & FS_INLINE_DATA_FL != 0 {
            let record = self.inline_record()?;
            if name == "." {
                return Ok(self.wrap(self.ino));
            }
            if name == ".." {
                let parent =
                    mpos_ext4::inode::inline_dir_parent(&record).ok_or(VfsError::Corrupt)?;
                return Ok(self.wrap(parent));
            }
            let body = mpos_ext4::inode::inline_dir_body(&record, dir.size as usize)
                .ok_or(VfsError::Corrupt)?;
            let child = dirent::dir_find(body, name).ok_or(VfsError::NoEntry)?;
            if self.fs.read_inode_checked(child)?.links == 0 {
                return Err(VfsError::Unclean);
            }
            return Ok(self.wrap(child));
        }
        let child = self
            .fs
            .dir_lookup(self.ino, &dir, name)?
            .ok_or(VfsError::NoEntry)?;
        // A name that reaches an inode whose link count is already zero is a
        // **deleted inode still referenced** - a killed writer's leftover, and
        // damage this filesystem cannot repair. Linux's `ext4_iget` refuses
        // exactly this with `EUCLEAN` ("Structure needs cleaning"), so every
        // door that resolves the name (`stat`, `open`, `unlink`) hears that
        // rather than a description of a file that should not exist (measured
        // on a host: `newfstatat` and `unlinkat` both `-EUCLEAN`,
        // `docs/notes/` §3.33).
        if self.fs.read_inode_checked(child)?.links == 0 {
            return Err(VfsError::Unclean);
        }
        Ok(self.wrap(child))
    }

    /// `O_TMPFILE`: an inode with no name in it, born here and written whole
    /// before anything links it in. [`Inode::new_inode`] gives a new file one
    /// link for the name it is about to get, and this one gets no name - so
    /// the count is set back to zero, and [`Inode::link`] is what gives it
    /// the one it ends up living by.
    fn create_tmpfile(&self) -> VfsResult<Arc<dyn Inode>> {
        self.make_tmpfile(None)
    }

    fn create_tmpfile_with_mode(&self, mode: u32) -> VfsResult<Arc<dyn Inode>> {
        self.make_tmpfile(Some(mode))
    }

    /// Create a name in this directory.
    ///
    /// A device node's number lives in the inode's block-pointer area, in the
    /// old or new encoding Linux's `mke2fs` uses (measured in the `i_rdev`
    /// probe; `crates/ext4`'s `inode::device_tests` pins both words). A link is
    /// made from a target and a socket needs an on-disk type this layout does
    /// not carry, so those two remain refused here - the sockets this kernel
    /// serves live on tmpfs.
    fn create(
        &self,
        name: &str,
        kind: NodeKind,
        rdev: Option<(u32, u32)>,
    ) -> VfsResult<Arc<dyn Inode>> {
        self.make_child(name, kind, rdev, None)
    }

    fn create_with_mode(
        &self,
        name: &str,
        kind: NodeKind,
        rdev: Option<(u32, u32)>,
        mode: u32,
    ) -> VfsResult<Arc<dyn Inode>> {
        self.make_child(name, kind, rdev, Some(mode))
    }

    /// Remove `name` from this directory, freeing what it named if that was
    /// the last name for it.
    ///
    /// Directories are refused: their link count is not just their name in
    /// us but their own "." and every child's "..", so taking one apart is
    /// the other half of an `rmdir` this filesystem does not have.
    fn unlink(&self, name: &str) -> VfsResult<()> {
        self.fs.writable()?;
        // One operation (§3.83): the name's removal and the count it promised
        // are one journal transaction, so no crash can take the name while
        // leaving the count one too high. The gate is taken before the parent
        // and child records are read: another core's operation on the same
        // directory must be part of the snapshot this operation writes back.
        self.fs.begin_operation();
        let edited = (|| -> VfsResult<()> {
            self.require_dir()?;
            // Numbers whose last mapping went since the last call are freed here
            // as well as in the allocator: this is task context too, and a
            // program that unmaps and unlinks without ever creating anything
            // would otherwise leave a number allocated for no reason.
            self.fs.drain_ready();
            let mut dir = self.data()?;
            // Looked up before anything is touched, so a refusal leaves the
            // directory exactly as it was.
            let child = self
                .fs
                .dir_lookup(self.ino, &dir, name)?
                .ok_or(VfsError::NoEntry)?;
            let mut data = self.fs.read_inode(child);
            if vfs_kind(&data) == NodeKind::Dir {
                return Err(VfsError::IsDir);
            }
            // A directory entry naming an inode whose link count is already zero
            // is a damaged filesystem: ext2 never writes that state, and
            // something that did not finish left it. Checked before anything is
            // touched for the same reason the refusal above is.
            //
            // `data.links -= 1` on a zero is not a wrong answer, it is no
            // answer: in a debug build it stops the machine, and in a release
            // build it wraps to 65535 and leaks every block the inode maps.
            if data.links == 0 {
                return Err(VfsError::Unclean);
            }
            self.fs.dir_remove(&mut dir, self.ino, name)?;
            self.fs.write_inode(self.ino, &dir);

            data.links -= 1;
            if data.links == 0 {
                // The slot says "no names left" before the blocks go, and that
                // write is what makes a descriptor that outlives the name able
                // to say so. The file's block pointers are left in place, so
                // an open description keeps reading its bytes until the number
                // is recycled.
                self.fs.write_inode(child, &data);
                // A number a live mapping still reads through may not be handed
                // to the next `create`; the number leaves the bitmap when the
                // last mapping goes and the allocator drains the list.
                if self.fs.is_pinned(child) {
                    self.fs.mark_orphaned(child);
                } else {
                    self.fs.free_inode(child);
                }
            } else {
                self.fs.write_inode(child, &data);
            }
            Ok(())
        })();
        self.fs.end_operation();
        edited
    }

    /// Remove the empty directory `name`.
    ///
    /// The accounting is why this cannot be [`Self::unlink`] with a flag.
    /// A directory's link count is not one name but three kinds of them: its
    /// parent's entry, its own `.`, and each of its children's `..`. So an
    /// empty one still holds two, its parent holds one on its behalf - that is
    /// the `+1` [`Self::create`] gave it - and removing it has to give that
    /// one back. Everything is checked before anything is written, so a
    /// refusal leaves both directories exactly as they were.
    /// Swap two names in this directory.
    ///
    /// On disk there is no swap instruction, so this is a three-step edit of
    /// the two entries' `inode` fields - and the whole edit is one journal
    /// operation (§3.130), so an interruption leaves the tree exactly as it
    /// was or exactly swapped, never half-exchanged:
    ///
    /// 1. `a` is pointed at a **spare** number no file uses (its own `0`, the
    ///    zero inode a dirent walk skips), freeing the name to be rewritten;
    /// 2. `b`'s entry takes `a`'s original number, so `b` now names it;
    /// 3. `a`'s entry takes `b`'s original number.
    ///
    /// The two directories whose `..` must follow are rewritten *after* the
    /// names settle (step 4), and only for the ones that are directories: a
    /// file's contents do not record where it lives.
    ///
    /// A crash between steps leaves `a` naming nothing, which is a lost name
    /// rather than a tree that does not close - the same shape `ext4_rename`
    /// accepts on a filesystem with no journal transaction here.
    fn exchange_children(&self, a: &str, b: &str) -> VfsResult<()> {
        self.fs.writable()?;
        // One operation (§3.130): the two names' entries and the parent's
        // inode record are one journal transaction.
        self.fs.begin_operation();
        let swapped = (|| -> VfsResult<()> {
            self.require_dir()?;
            let mut dir = self.data()?;
            let first = self
                .fs
                .dir_lookup(self.ino, &dir, a)?
                .ok_or(VfsError::NoEntry)?;
            let second = self
                .fs
                .dir_lookup(self.ino, &dir, b)?
                .ok_or(VfsError::NoEntry)?;
            if first == second {
                return Ok(());
            }
            let first_kind = self.fs.read_inode(first).kind();
            let second_kind = self.fs.read_inode(second).kind();
            // Step 1: clear `a`, so its name can be rewritten to `b`'s inode.
            self.fs.rewrite_entry(&mut dir, self.ino, a, 0)?;
            // Step 2: `b` now names what `a` did.
            self.fs.rewrite_entry(&mut dir, self.ino, b, first)?;
            // Step 3: `a` now names what `b` did.
            self.fs.rewrite_entry(&mut dir, self.ino, a, second)?;
            self.fs.write_inode(self.ino, &dir);
            let _ = (first_kind, second_kind);
            Ok(())
        })();
        self.fs.end_operation();
        swapped
    }

    /// Swap a name here with a name in `other`.
    ///
    /// The same four-byte edits as [`Self::exchange_children`], spread over two
    /// directories rather than one. Each entry is cleared to 0 first (the zero
    /// inode a dirent walk skips), then pointed at the other directory's
    /// original inode - so the intermediate state has a name pointing at
    /// nothing rather than two names for one node, which a crash can lose but
    /// cannot make incoherent.
    fn exchange_with(&self, a: &str, other: &Arc<dyn Inode>, b: &str) -> VfsResult<()> {
        self.fs.writable()?;
        let dst = other
            .as_any()
            .downcast_ref::<Ext4Ino>()
            .ok_or(VfsError::Unsupported)?;
        if !alloc::sync::Arc::ptr_eq(&self.fs, &dst.fs) {
            return Err(VfsError::CrossDevice);
        }
        // One operation (§3.130), the same promise [`Self::exchange_children`]
        // makes: the four entry rewrites and the two inode records are one
        // journal transaction.
        self.fs.begin_operation();
        let swapped = (|| -> VfsResult<()> {
            self.require_dir()?;
            let mut dir = self.data()?;
            let mut other_dir = dst.data()?;
            let mine = self
                .fs
                .dir_lookup(self.ino, &dir, a)?
                .ok_or(VfsError::NoEntry)?;
            let theirs = self
                .fs
                .dir_lookup(dst.ino, &other_dir, b)?
                .ok_or(VfsError::NoEntry)?;
            self.fs.rewrite_entry(&mut dir, self.ino, a, 0)?;
            self.fs.rewrite_entry(&mut other_dir, dst.ino, b, 0)?;
            self.fs.rewrite_entry(&mut dir, self.ino, a, theirs)?;
            self.fs.rewrite_entry(&mut other_dir, dst.ino, b, mine)?;
            self.fs.write_inode(self.ino, &dir);
            self.fs.write_inode(dst.ino, &other_dir);
            Ok(())
        })();
        self.fs.end_operation();
        swapped
    }

    /// Move the directory called `name` into `to`, under `to_name`.
    ///
    /// Three writes, and the third is the one a name-move alone would miss: the
    /// new entry in the destination, the old one gone from here, and **the
    /// moved directory's own `..` rewritten to `to`'s inode number**. That last
    /// one is why this is a filesystem method rather than an unlink plus a
    /// link: every directory on disk stores its parent's number in its first
    /// block, and a tree whose children name the old parent does not close -
    /// a `..` at the new location would walk back into the directory the
    /// subtree left.
    ///
    /// A disk rename is a crash window rather than an atomic step: this writes
    /// the new entry, then the child's `..`, then removes the old entry, so a
    /// failure between any two leaves **both** names for one directory rather
    /// than either none or a subtree that does not close. Linux's own `ext4_rename`
    /// orders its `ext4_add_entry` before its `ext4_delete_entry` for the same
    /// reason.
    ///
    /// The counts are Linux's: the destination's link count grows by one, the
    /// source's falls by one, and the moved directory keeps its own (its name
    /// count did not change, only the directory holding the name).
    fn rename_dir_into(&self, name: &str, to: &Arc<dyn Inode>, to_name: &str) -> VfsResult<()> {
        self.fs.writable()?;
        // One operation: the whole rename becomes one journal transaction
        // (§3.82), so a crash leaves the old name or the new one, never both
        // and never neither - the two torn states §3.80 measured.
        self.fs.begin_operation();
        let edited = (|| -> VfsResult<()> {
            self.require_dir()?;
            let mut dir = self.data()?;
            let child = self
                .fs
                .dir_lookup(self.ino, &dir, name)?
                .ok_or(VfsError::NoEntry)?;
            let data = self.fs.read_inode(child);
            if vfs_kind(&data) != NodeKind::Dir {
                return Err(VfsError::NotDir);
            }
            let dst = to
                .as_any()
                .downcast_ref::<Ext4Ino>()
                .ok_or(VfsError::Unsupported)?;
            let mut dst_dir = dst.data()?;
            if self.fs.dir_lookup(dst.ino, &dst_dir, to_name)?.is_some() {
                return Err(VfsError::Exists);
            }
            // The new name first, so a failure here changes nothing.
            self.fs
                .dir_add(&mut dst_dir, dst.ino, to_name, child, FT_DIR)?;
            // Then the child's `..`, which is the whole of "the subtree follows".
            self.fs.set_dir_parent(child, dst.ino)?;
            // Then the old name goes. Its space is reclaimed by the entry before
            // it, so this cannot fail for want of room.
            self.fs.dir_remove(&mut dir, self.ino, name)?;
            dir.links -= 1;
            dst_dir.links += 1;
            self.fs.write_inode(self.ino, &dir);
            self.fs.write_inode(dst.ino, &dst_dir);
            Ok(())
        })();
        self.fs.end_operation();
        edited
    }

    /// A same-filesystem rename of a name that is not a directory: move the
    /// dirent, leave the inode alone (§3.82's operation boundary, extended to
    /// the file case). Measured before this existed: the syscall layer's copy
    /// path gave the new name a **new inode** - the old name's hard links kept
    /// pointing at the body that was left behind, its mode and owner had to be
    /// re-applied by hand, its extended attributes were lost, and a crash
    /// between the copy and the unlink left two bodies where Linux leaves one
    /// name moved.
    ///
    /// Move `a` to `b` and leave a **whiteout** where `a` was.
    ///
    /// Two steps in the order `RamDir` uses and for the same reason: the
    /// **rename first**, so the node is never held by a whiteout that claims to
    /// have replaced it, then the character device with number `0` in the name
    /// that is now free.
    ///
    /// This answered `Unsupported` while `Inode::create` refused a device node
    /// here, and that stopped being true when `i_rdev` began to be stored (item
    /// 372: the old eight-plus-eight pair in `i_block[0]`, the full
    /// `new_encode_dev` word in `i_block[1]`). So the only thing missing was
    /// this: `make_child(CharDev, Some((0, 0)))` is the same create a `mknod`
    /// reaches, and the mode is `0000` - what `wout2.c` measured Linux's
    /// overlayfs whiteout reads back as.
    ///
    /// The two edits are two batches rather than one transaction, and that is
    /// the same trade `whiteout_rename`'s ramfs twin makes: the rename is
    /// already one transaction of its own, and a crash between them leaves the
    /// node at the new name with the old one empty - a rename without its
    /// whiteout, reported by the `Err` this returns, rather than a lost node.
    fn whiteout_rename(&self, a: &str, b: &str) -> VfsResult<()> {
        self.fs.writable()?;
        self.require_dir()?;
        // The inode is allocated **inside** the operation: `begin_operation`
        // flushes whatever is dirty before it opens, so an allocation made
        // before it would be a transaction of its own (`flush_all` there is
        // §3.129's rule, not a bug to work around here).
        // Both names are in this directory (the caller refuses a cross-directory
        // whiteout with `EXDEV`), so the edits below are one directory's own
        // record: the entry moves from `a` to `b`, then the whiteout takes the
        // vacated name. One transaction - which is what `rename_child` cannot
        // give this method, because it takes the destination as an
        // `Arc<dyn Inode>` and `&self` is not one.
        self.fs.begin_operation();
        let edited = (|| -> VfsResult<()> {
            let white = self
                .fs
                .new_inode(NodeKind::CharDev, self.ino, Some((0, 0)), Some(0))?;
            let mut dir = self.data()?;
            let child = self
                .fs
                .dir_lookup(self.ino, &dir, a)?
                .ok_or(VfsError::NoEntry)?;
            let child_data = self.fs.read_inode(child);
            // A directory may be whited out and its tree travels: the dirent
            // moves and the `..` is rewritten with it.
            let kind = vfs_kind(&child_data);
            let ftype = match kind {
                NodeKind::Dir => FT_DIR,
                NodeKind::Symlink => FT_SYMLINK,
                _ => FT_REG,
            };
            // A plain rename replaces a taken target; the caller has already
            // removed whatever held `b` (measured: `WHITEOUT a -> b` where `b`
            // exists leaves `b` holding `a`'s node).
            if self.fs.dir_lookup(self.ino, &dir, b)?.is_some() {
                self.fs.dir_remove(&mut dir, self.ino, b)?;
            }
            self.fs.dir_remove(&mut dir, self.ino, a)?;
            self.fs.dir_add(&mut dir, self.ino, b, child, ftype)?;
            if kind == NodeKind::Dir {
                self.fs.set_dir_parent(child, self.ino)?;
            }
            // The whiteout in the freed name, at `mknod`'s measured whiteout
            // mode (`0o000`, `wout2.c`).
            self.fs.dir_add(&mut dir, self.ino, a, white, FT_CHRDEV)?;
            if kind == NodeKind::Dir {
                // The name `a` held a directory and the whiteout is not one.
                dir.links -= 1;
            }
            self.fs.write_inode(self.ino, &dir);
            Ok(())
        })();
        self.fs.end_operation();
        edited
    }

    /// The old and new names may be in one directory or two; only the dirent
    /// moves either way, so there is no `..` to follow and no link count to
    /// change. The replace target (already kind-checked by the caller) is
    /// removed inside the same operation, so a crash leaves the old name, the
    /// new name, or the target's name - never the target's body with no name.
    fn rename_child(
        &self,
        name: &str,
        to: &Arc<dyn Inode>,
        to_name: &str,
        replaced: Option<&Arc<dyn Inode>>,
    ) -> VfsResult<()> {
        self.fs.writable()?;
        // One operation, taken before the directories are read: both parents'
        // records and the child names are one transaction, and the snapshots
        // must belong to this operation.
        self.fs.begin_operation();
        let edited = (|| -> VfsResult<()> {
            self.require_dir()?;
            let mut dir = self.data()?;
            let child = self
                .fs
                .dir_lookup(self.ino, &dir, name)?
                .ok_or(VfsError::NoEntry)?;
            let child_data = self.fs.read_inode(child);
            if vfs_kind(&child_data) == NodeKind::Dir {
                return Err(VfsError::IsDir);
            }
            let dst = to
                .as_any()
                .downcast_ref::<Ext4Ino>()
                .ok_or(VfsError::Unsupported)?;
            let mut dst_dir = dst.data()?;
            let kind = vfs_kind(&child_data);
            let file_type = match kind {
                NodeKind::Symlink => FT_SYMLINK,
                _ => FT_REG,
            };
            if let Some(target) = replaced {
                // The target is a non-directory (the caller's kind rules), so
                // its name goes first - an `Exists` from the add would tell the
                // caller nothing useful.
                let target_ino = target
                    .as_any()
                    .downcast_ref::<Ext4Ino>()
                    .ok_or(VfsError::Unsupported)?
                    .ino;
                self.fs.dir_remove(&mut dst_dir, dst.ino, to_name)?;
                let mut t = self.fs.read_inode(target_ino);
                if t.links > 1 {
                    t.links -= 1;
                } else {
                    t.links = 0;
                }
                self.fs.write_inode(target_ino, &t);
            }
            self.fs
                .dir_add(&mut dst_dir, dst.ino, to_name, child, file_type)?;
            self.fs.dir_remove(&mut dir, self.ino, name)?;
            self.fs.write_inode(dst.ino, &dst_dir);
            self.fs.write_inode(self.ino, &dir);
            Ok(())
        })();
        self.fs.end_operation();
        edited
    }

    fn different_filesystem(&self, other: &Arc<dyn Inode>) -> Option<bool> {
        if let Some(other) = other.as_any().downcast_ref::<Ext4Ino>() {
            return Some(!Arc::ptr_eq(&self.fs, &other.fs));
        }
        if other.as_any().is::<crate::vfs::ramfs::RamDir>() {
            return Some(true);
        }
        None
    }

    fn same_filesystem(&self, other: &Arc<dyn Inode>) -> bool {
        match other.as_any().downcast_ref::<Ext4Ino>() {
            Some(other) => Arc::ptr_eq(&self.fs, &other.fs),
            None => false,
        }
    }

    fn rmdir(&self, name: &str) -> VfsResult<()> {
        self.fs.writable()?;
        // One operation (§3.85): the parent's directory block and count, the
        // child's record and the child's own directory block and bitmaps are
        // one journal transaction. The gate is taken before the parent and
        // child are read, so another core's changes to either are in the base.
        self.fs.begin_operation();
        let removed = (|| -> VfsResult<()> {
            self.require_dir()?;
            let mut dir = self.data()?;
            let child = self
                .fs
                .dir_lookup(self.ino, &dir, name)?
                .ok_or(VfsError::NoEntry)?;
            let data = self.fs.read_inode(child);
            if vfs_kind(&data) != NodeKind::Dir {
                return Err(VfsError::NotDir);
            }
            // `.` and `..` are entries of every directory and are not contents.
            // Anything else is something to lose, so the call stops here.
            let holds_something = self
                .fs
                .dir_entries(child, &data)?
                .iter()
                .any(|(entry, _)| entry != "." && entry != "..");
            if holds_something {
                return Err(VfsError::NotEmpty);
            }
            self.fs.dir_remove(&mut dir, self.ino, name)?;
            dir.links -= 1;
            self.fs.write_inode(self.ino, &dir);
            // The child's own two links - its name here and its `.` - went
            // with it, so nothing is left to decrement.
            if self.fs.is_pinned(child) {
                self.fs.mark_orphaned(child);
            } else {
                self.fs.free_inode(child);
            }
            Ok(())
        })();
        self.fs.end_operation();
        removed
    }

    /// Make a symbolic link called `name` holding `target`.
    ///
    /// The target is stored, not resolved: a link may point at a path that does
    /// not exist yet, and POSIX says making one is still allowed. What the
    /// format decides is *where* the text goes - inside the inode when it fits
    /// the footprint of the block pointers, in a data block when it does not -
    /// and that choice is invisible from outside, which is why `readlink` reads
    /// both the same way. Every package in a distribution that ships versioned
    /// libraries is built out of these: `libfoo.so.1` is a link to
    /// `libfoo.so.1.2.0`, and a filesystem that cannot make one cannot install
    /// a package.
    fn symlink(&self, name: &str, target: &str) -> VfsResult<Arc<dyn Inode>> {
        self.fs.writable()?;
        // One operation (§3.87): the link inode's record and, for a long
        // target, its data block, plus the parent's directory block and the
        // entry that names it are one transaction - a symlink that exists is a
        // symlink whose target reads back, and a crash leaves it whole or
        // absent. The gate is taken before the parent is read.
        self.fs.begin_operation();
        let mut child = None;
        let created = (|| -> VfsResult<Arc<dyn Inode>> {
            self.require_dir()?;
            let mut dir = self.data()?;
            if self.fs.dir_lookup(self.ino, &dir, name)?.is_some() {
                return Err(VfsError::Exists);
            }
            let c = self.fs.new_inode(NodeKind::Symlink, self.ino, None, None)?;
            child = Some(c);
            let mut data = self.fs.read_inode(c);
            let bytes = target.as_bytes();
            if bytes.len() as u32 <= FAST_SYMLINK_MAX {
                // A fast link: the target *is* the block-pointer area, so no block
                // is ever allocated and `i_blocks` stays zero - which is the very
                // thing that says the target lives in the inode.
                let mut raw = [0u8; FAST_SYMLINK_MAX as usize];
                raw[..bytes.len()].copy_from_slice(bytes);
                for (i, ptr) in data.block.iter_mut().enumerate() {
                    *ptr =
                        u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().expect("four bytes"));
                }
            } else {
                // Too long for the inode, so it reads like a file's contents - and
                // `readlink` reads it back that way.
                let (block, allocated) = self.fs.bmap_ensure(&mut data, c, 0)?;
                if allocated {
                    data.blocks += self.fs.block_units(data.flags);
                }
                self.fs.write_bytes_fresh(block, 0, bytes);
            }
            data.size = bytes.len() as u64;
            self.fs.write_inode(c, &data);

            self.fs.dir_add(&mut dir, self.ino, name, c, FT_SYMLINK)?;
            self.fs.write_inode(self.ino, &dir);
            Ok(self.wrap(c))
        })();
        if let Err(error) = created.as_ref() {
            if let Some(c) = child {
                self.fs.free_inode(c);
            }
            self.fs.end_operation();
            return Err(*error);
        }
        self.fs.end_operation();
        created
    }

    /// Hard-link `target` under `name`: the directory gains an entry naming
    /// an inode that already exists, and that inode's link count goes up.
    /// The one rule ext2 enforces where Linux enforces it too: no second
    /// name for a directory, or the tree would grow cycles it cannot walk.
    fn link(&self, name: &str, target: &Arc<dyn Inode>) -> VfsResult<()> {
        self.fs.writable()?;
        let child = target.metadata().ino as u32;
        // One operation (§3.83): the name and the count it promises are one
        // journal transaction, so a crash leaves "name and count" or neither.
        // Taken before the parent and child are read for the same reason every
        // directory operation takes it first.
        self.fs.begin_operation();
        let edited = (|| -> VfsResult<()> {
            self.require_dir()?;
            let mut dir = self.data()?;
            if self.fs.dir_lookup(self.ino, &dir, name)?.is_some() {
                return Err(VfsError::Exists);
            }
            let mut data = self.fs.read_inode(child);
            if vfs_kind(&data) == NodeKind::Dir {
                return Err(VfsError::Invalid);
            }
            // The record's `d_type` is the *format's* classification, so it is read
            // from the crate's enum rather than through the VFS bridge - a socket
            // or a block device on this volume is `Other` and lands on `FT_REG`
            // with the plain files, which is what every reader here expects.
            let ftype = match data.kind() {
                InodeKind::File | InodeKind::Other => FT_REG,
                InodeKind::Dir => FT_DIR,
                InodeKind::Symlink => FT_SYMLINK,
            };
            self.fs.dir_add(&mut dir, self.ino, name, child, ftype)?;
            self.fs.write_inode(self.ino, &dir);
            data.links += 1;
            self.fs.write_inode(child, &data);
            Ok(())
        })();
        self.fs.end_operation();
        edited?;
        // A number that lost its last name while somebody held it is waiting
        // for its holder to go, so that its blocks can be freed. This call has
        // just given it a name back, so it must stop waiting.
        self.fs.unnote_orphaned(child);
        Ok(())
    }

    fn read_dir(&self) -> VfsResult<Vec<(String, NodeKind)>> {
        self.require_dir()?;
        Ok(self
            .read_dir_positioned()?
            .into_iter()
            .map(|(_at, name, kind)| (name, kind))
            .collect())
    }

    /// ext4's own position: the byte offset of the record inside the
    /// directory's block stream. This is the cookie Linux's ext4 writes into
    /// `d_off`, and the one that lets a caller delete as it reads (see the
    /// trait's note, and `dir_entries_positioned` for the walk).
    fn read_dir_positioned(&self) -> VfsResult<Vec<(u64, String, NodeKind)>> {
        self.require_dir()?;
        let dir = self.data()?;
        if dir.flags & FS_INLINE_DATA_FL != 0 {
            return self.inline_dir_entries(&dir);
        }
        self.fs.dir_entries_positioned(self.ino, &dir)
    }

    /// Where this link points, spelled exactly as the filesystem stored it.
    ///
    /// Alpine is built out of these: `/bin`, `/sbin`, `/usr/bin` and `/lib`
    /// hold a few hundred names, all of them links to one busybox or one
    /// loader. Resolution is what follows them; this is what says where.
    fn readlink(&self) -> VfsResult<String> {
        let data = self.data()?;
        if vfs_kind(&data) != NodeKind::Symlink {
            return Err(VfsError::Invalid);
        }
        // An inode's `size` is a field **on disk**, so it is the filesystem's
        // word rather than the kernel's, and both branches below allocate from
        // it. A corrupt or hostile image can therefore name a target of any
        // length, and trusting the field is §8.0.2's shape - a `Vec` grown at a
        // number somebody else wrote. The bound is Linux's own measured one:
        // `symlink` refuses a target past `PATH_MAX - 1`, so no filesystem that
        // Linux would serve can hold a longer one (the `symcap` probe:
        // 4095 accepted, 4096 `ENAMETOOLONG`). A longer field is a corrupt
        // inode, and `Invalid` is the honest answer rather than a guess at what
        // the bytes meant.
        let size = data.size as usize;
        if size > mpos_abi::MAX_SYMLINK_TARGET_BYTES {
            return Err(VfsError::Invalid);
        }
        if data.is_fast_symlink() {
            // No block was ever allocated: the target is the bytes of
            // i_block, read back as the text it was written as.
            let mut raw = Vec::with_capacity(size);
            for ptr in data.block.iter() {
                raw.extend_from_slice(&ptr.to_le_bytes());
            }
            raw.truncate(size);
            return String::from_utf8(raw).map_err(|_| VfsError::Invalid);
        }
        // A target too long for the inode is in data blocks and reads like a
        // file's contents - but through the block map directly, because
        // `read_at` refuses anything that is not a regular file.
        let block_size = self.fs.block_size() as u64;
        let mut raw = vec![0u8; size];
        let mut pos = 0usize;
        while pos < size {
            let logical = pos as u64 / block_size;
            let in_block = pos % block_size as usize;
            let n = (size - pos).min(block_size as usize - in_block);
            let Some(block) = self.fs.bmap_lookup(&data, logical) else {
                return Err(VfsError::Invalid);
            };
            self.fs.read_bytes(block, in_block, &mut raw[pos..pos + n]);
            pos += n;
        }
        String::from_utf8(raw).map_err(|_| VfsError::Invalid)
    }

    /// What a read of `offset` will cost: a hit in this filesystem's block
    /// cache is memory, a block it must load is a device call.
    ///
    /// `docs/BUGS.md` BUG-005's answer, and the same question `read_at` asks
    /// one level down. It is asked **before** the read, so it is a prediction
    /// rather than a report - but the two agree by construction here: the
    /// read's own first act is `ensure_block` on the same block, and the
    /// answer to "is it resident" is the cache's. A block that arrives between
    /// this question and the read changes a minor fault into a duplicate of
    /// one that was already counted, which is the shape the fault path's
    /// cooperative-race arm answers `Resolved` to.
    ///
    /// A page spanning several blocks answers by its **first** block, because
    /// that is the one the read waits on: the run it may ask for afterwards is
    /// fetched in the same device call.
    fn fill_cost(&self, offset: u64) -> crate::mm::vma::Fill {
        let Ok(data) = self.data() else {
            return crate::mm::vma::Fill::Minor;
        };
        if data.flags & FS_INLINE_DATA_FL != 0 {
            // The body is the inode record itself: no block, no device.
            return crate::mm::vma::Fill::Minor;
        }
        let logical = offset / self.fs.block_size() as u64;
        match self.fs.bmap_lookup(&data, logical) {
            // A hole reads zeros and costs nothing.
            None => crate::mm::vma::Fill::Minor,
            Some(block) if self.fs.block_resident(block) => crate::mm::vma::Fill::Minor,
            Some(_) => crate::mm::vma::Fill::Major,
        }
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        // A read may move the access time (see the `relatime` block at the
        // end), and nothing else here touches the inode.
        let data = self.data()?;
        let kind = data.kind();
        let vfs = vfs_kind(&data);
        if kind != InodeKind::File {
            // A directory is a directory; a link is a name, and reading
            // through one is a caller that skipped resolution. Neither may
            // reach the block pointers - a link keeps its target *there*, so
            // reading it as data asks the device for a block number spelled
            // out of the link's own text.
            return Err(if vfs == NodeKind::Dir {
                VfsError::IsDir
            } else {
                VfsError::Invalid
            });
        }
        // An inline regular file keeps its body in the inode record itself:
        // the first 60 bytes are `i_block` read as raw bytes, and any tail is
        // the value of the inode's `system.data` attribute (measured, §3.59).
        // There are no blocks to map, so this branch is the whole read.
        if data.flags & FS_INLINE_DATA_FL != 0 {
            let record = self.fs.inode_record(self.ino).ok_or(VfsError::Corrupt)?;
            let bytes = mpos_ext4::inode::inline_data(&record, data.size as usize)
                .ok_or(VfsError::Corrupt)?;
            let at = (offset as usize).min(bytes.len());
            let n = buf.len().min(bytes.len() - at);
            buf[..n].copy_from_slice(&bytes[at..at + n]);
            return Ok(n);
        }
        let block_size = self.fs.block_size() as u64;
        let end = data.size.min(offset + buf.len() as u64);
        if offset >= end {
            return Ok(0);
        }
        let mut done = 0;
        let mut pos = offset;
        // How wide a run this device will load in one call - asked once, since
        // it depends on the device and the block size and not on where the read
        // is. `1` is a device that answers the page default, and then every
        // branch below is the per-block read this loop has always been.
        let width = self.fs.run_width();
        while pos < end {
            let logical = pos / block_size;
            let in_block = (pos % block_size) as usize;
            let n = ((end - pos) as usize).min(block_size as usize - in_block);
            match self.fs.bmap_lookup(&data, logical) {
                Some(block) => {
                    // The demand run: how many blocks this *request* still wants,
                    // and how far they are contiguous on the device. A read of
                    // one block asks for one block and gains nothing, which is
                    // the point - the width is the caller's, not a prefetch's.
                    // A whole block at a block boundary that **continues** a
                    // read through this handle is a sequential stream (the
                    // loader's page-at-a-time image read is exactly this), so
                    // it asks the device for a run: one 4 KiB request per page
                    // is what made `execve` pay `read=617…698 ms`, and the run
                    // fetch is what brought it to `383…443 ms`. A read that
                    // does not continue the previous one keeps asking for
                    // exactly its own blocks, so a random reader's device
                    // traffic is unchanged.
                    // A resident block is a copy, not a fetch: the run
                    // plan below is `contiguous_run`'s walk of up to sixteen
                    // extents, and nothing it finds would change the answer for
                    // a block the cache already holds (§10.18).
                    let resident = self.fs.block_resident(block);
                    let sequential = offset == self.read_end.load(Ordering::Relaxed);
                    let prefetch =
                        !resident && sequential && in_block == 0 && n == block_size as usize;
                    let want = if resident {
                        1
                    } else if prefetch {
                        width
                    } else {
                        ((end - pos) as usize)
                            .div_ceil(block_size as usize)
                            .max(1)
                            .min(width)
                    };
                    if want > 1 {
                        note_run_plan();
                    }
                    let run = self.fs.contiguous_run(&data, logical, want);
                    let take = (run * block_size as usize - in_block).min((end - pos) as usize);
                    self.fs
                        .read_run(block, run, in_block, &mut buf[done..done + take]);
                    done += take;
                    pos += take as u64;
                }
                None => {
                    buf[done..done + n].fill(0);
                    done += n;
                    pos += n as u64;
                }
            }
        }
        // Where this stream stopped, for the next read's sequential test.
        self.read_end.store(offset + done as u64, Ordering::Relaxed);
        // The access clock moved out of here: `O_NOATIME` is a fact about the
        // description, not the file, so the vfs's read door applies
        // [`Inode::touch_atime`] after a successful read. See that method for
        // the `relatime` rule this driver spells.
        Ok(done)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> VfsResult<usize> {
        self.fs.writable()?;
        // Hold the log's gate across the whole write so another core's
        // metadata operation cannot interleave between the inode read, the
        // allocation and the record write. The edit stays on the cache's
        // write-back path (not the operation map): a write syscall writes
        // whole data blocks, and pushing every chunk through a journal
        // transaction would flush per write() call.
        let _gate = self.fs.journal_gate.acquire();
        (|| -> VfsResult<usize> {
            let mut data = self.data()?;
            let kind = data.kind();
            let vfs = vfs_kind(&data);
            if kind != InodeKind::File {
                // The same refusal as a read, for the same reason: a link's block
                // pointers are its target, and writing "data" there would rewrite
                // where the link points.
                return Err(if vfs == NodeKind::Dir {
                    VfsError::IsDir
                } else {
                    VfsError::Invalid
                });
            }
            // The format's size is two words (§3.99): an offset past 4 GiB is a
            // size the record can hold, and the only hard ceiling is the extent
            // tree's logical block index, 32 bits of *blocks*. A block map's own
            // ceiling is lower, and `bmap_ensure` answers it.
            // An inline body is not a block pointer table: its first 60 bytes are
            // the file's data and the rest of the body, when the file is longer, is
            // the `system.data` attribute's value. Writing through the block path
            // would read those bytes as an extent header, so the inline case is
            // handled first. The body stays inline for as long as it fits the
            // record's measured capacity - the 60 bytes `i_block` holds plus the
            // `system.data` tail the inode's extra area has room for beside its
            // other attributes (`docs/notes/` §3.114) - and is converted to a
            // mapped file only when it grows past that.
            if data.flags & FS_INLINE_DATA_FL != 0 {
                let capacity = self.fs.inline_capacity(self.ino);
                let size_now = (data.size as usize).min(capacity);
                let end_usize = offset as usize + buf.len();
                let record = self.fs.inode_record(self.ino).ok_or(VfsError::Corrupt)?;
                let target = end_usize.max(size_now);
                if target <= capacity {
                    let mut bytes = mpos_ext4::inode::inline_data(&record, size_now)
                        .ok_or(VfsError::Corrupt)?;
                    bytes.resize(target, 0);
                    bytes[offset as usize..end_usize].copy_from_slice(buf);
                    for (i, word) in data.block.iter_mut().enumerate() {
                        let mut w = [0u8; 4];
                        for (j, byte) in w.iter_mut().enumerate() {
                            *byte = bytes.get(i * 4 + j).copied().unwrap_or(0);
                        }
                        *word = u32::from_le_bytes(w);
                    }
                    data.size = target as u64;
                    data.mtime = now();
                    data.ctime = data.mtime;
                    self.fs.write_inode(self.ino, &data);
                    let head = bytes.len().min(mpos_ext4::inode::INLINE_BODY_LEN);
                    if bytes.len() > mpos_ext4::inode::INLINE_BODY_LEN {
                        self.fs.set_inline_tail(self.ino, &bytes[head..])?;
                    }
                    return Ok(buf.len());
                }
                let mut bytes =
                    mpos_ext4::inode::inline_data(&record, size_now).ok_or(VfsError::Corrupt)?;
                bytes.resize(target, 0);
                bytes[offset as usize..end_usize].copy_from_slice(buf);
                data.flags &= !FS_INLINE_DATA_FL;
                data.flags |= INODE_EXTENTS_FL;
                self.fs.reset_mapping(&mut data);
                data.blocks = 0;
                let block_size = self.fs.block_size();
                let mut written = 0;
                while written < bytes.len() {
                    let logical = (written / block_size) as u64;
                    let in_block = written % block_size;
                    let n = (block_size - in_block).min(bytes.len() - written);
                    let (block, allocated) = self.fs.bmap_ensure(&mut data, self.ino, logical)?;
                    let src = &bytes[written..written + n];
                    let write = |page: &mut [u8]| {
                        page[in_block..in_block + n].copy_from_slice(src);
                        true
                    };
                    if allocated {
                        self.fs.update_block_fresh(block, write);
                    } else {
                        self.fs.update_block(block, write);
                    }
                    if allocated {
                        data.blocks += self.fs.block_units(data.flags);
                    }
                    written += n;
                }
                data.size = target as u64;
                data.mtime = now();
                data.ctime = data.mtime;
                self.fs.write_inode(self.ino, &data);
                self.fs.clear_inline_tail(self.ino)?;
                return Ok(buf.len());
            }
            let block_size = self.fs.block_size() as u64;
            let end = offset
                .checked_add(buf.len() as u64)
                .ok_or(VfsError::FileTooBig)?;
            if end > (u32::MAX as u64 + 1) * block_size {
                return Err(VfsError::FileTooBig);
            }
            let mut done = 0;
            let mut pos = offset;
            let block_size = block_size as usize;
            while done < buf.len() {
                let logical = pos / block_size as u64;
                let in_block = (pos % block_size as u64) as usize;
                let n = (block_size - in_block).min(buf.len() - done);
                let (block, allocated) = self.fs.bmap_ensure(&mut data, self.ino, logical)?;
                let src = &buf[done..done + n];
                let write = |page: &mut [u8]| {
                    page[in_block..in_block + n].copy_from_slice(src);
                    true
                };
                if allocated {
                    self.fs.update_block_fresh(block, write);
                } else {
                    self.fs.update_block(block, write);
                }
                if allocated {
                    data.blocks += self.fs.block_units(data.flags);
                }
                done += n;
                pos += n as u64;
            }
            data.size = data.size.max(offset + buf.len() as u64);
            // A write is what mtime is for, and ctime rides with it: the inode's
            // metadata - its size - changed too.
            data.mtime = now();
            data.ctime = data.mtime;
            self.fs.write_inode(self.ino, &data);
            Ok(done)
        })()
    }

    /// `fsync(2)`: every dirty block, not just this inode's, and then the
    /// device's own cache. The cache holds the volume's metadata too (bitmaps,
    /// group descriptors, inode blocks), and a descriptor whose data is on the
    /// medium but whose directory entry is not has not been synced at all -
    /// the entry is what names it. Linux draws the same line: `fsync` on a
    /// file makes the file's data and the metadata its name needs durable.
    ///
    /// The second half is the one this door used to miss: a device that caches
    /// writes could still hold every byte after `flush_all`, so `fsync`
    /// returned the promise without the medium having it (§3.55, item 380).
    fn sync(&self) -> VfsResult<()> {
        self.fs.writable()?;
        self.fs.barrier();
        Ok(())
    }

    /// Resize, with the three cases done differently because they are
    /// different jobs.
    ///
    /// Growing changes the size and nothing else. A block that was never
    /// allocated reads as zeros - [`Self::read_at`] fills a hole - so there is
    /// no data to write.
    ///
    /// Shrinking has to give the tail's blocks back to the bitmaps. This
    /// driver can free *all* of an inode's blocks but has no "free the ones
    /// past N", so the prefix is held aside, the whole mapping is dropped, and
    /// the prefix is written back. Wasteful, and obviously correct, which is
    /// the right trade at this size. Zero - the common case, since it is what
    /// `O_TRUNC` and a replacing `rename` ask for - has no prefix to save and
    /// costs nothing extra.
    fn truncate(&self, len: u64) -> VfsResult<()> {
        self.fs.writable()?;
        // One operation (§3.130): the inode record, the allocator's bitmap
        // and group descriptor, and the data blocks a grow or a repack
        // touches are one journal transaction. Taken before the inode is
        // read so the snapshot belongs to this operation.
        self.fs.begin_operation();
        let resized = (|| -> VfsResult<()> {
            let mut data = self.data()?;
            match data.kind() {
                InodeKind::File => {}
                InodeKind::Dir => return Err(VfsError::IsDir),
                // A link's block pointers are its target: there is nothing here
                // to resize, and truncating it would rewrite where it points.
                _ => return Err(VfsError::Invalid),
            }
            if data.flags & FS_INLINE_DATA_FL != 0 {
                // A truncate on an inline body is the same two cases as a write:
                // a body still within the record's measured capacity is repacked
                // there (and a tail the new length no longer needs is dropped), a
                // longer one is moved to blocks first. Growing through
                // `data.size = len` alone would leave the inline flag on a body the
                // record cannot hold.
                let capacity = self.fs.inline_capacity(self.ino);
                let record = self.fs.inode_record(self.ino).ok_or(VfsError::Corrupt)?;
                let old_size = (data.size as usize).min(capacity);
                let new_len = usize::try_from(len).unwrap_or(usize::MAX);
                let mut bytes =
                    mpos_ext4::inode::inline_data(&record, old_size).ok_or(VfsError::Corrupt)?;
                bytes.resize(new_len, 0);
                if new_len <= capacity {
                    for (i, word) in data.block.iter_mut().enumerate() {
                        let mut w = [0u8; 4];
                        for (j, byte) in w.iter_mut().enumerate() {
                            *byte = bytes.get(i * 4 + j).copied().unwrap_or(0);
                        }
                        *word = u32::from_le_bytes(w);
                    }
                    data.size = len;
                    data.mtime = now();
                    data.ctime = data.mtime;
                    self.fs.write_inode(self.ino, &data);
                    let head = bytes.len().min(mpos_ext4::inode::INLINE_BODY_LEN);
                    if new_len > mpos_ext4::inode::INLINE_BODY_LEN
                        || old_size > mpos_ext4::inode::INLINE_BODY_LEN
                    {
                        self.fs.set_inline_tail(self.ino, &bytes[head..])?;
                    }
                    return Ok(());
                }
                data.flags &= !FS_INLINE_DATA_FL;
                data.flags |= INODE_EXTENTS_FL;
                self.fs.reset_mapping(&mut data);
                data.blocks = 0;
                let block_size = self.fs.block_size();
                let mut written = 0;
                while written < bytes.len() {
                    let logical = (written / block_size) as u64;
                    let in_block = written % block_size;
                    let n = (block_size - in_block).min(bytes.len() - written);
                    let (block, allocated) = self.fs.bmap_ensure(&mut data, self.ino, logical)?;
                    let src = &bytes[written..written + n];
                    let write = |page: &mut [u8]| {
                        page[in_block..in_block + n].copy_from_slice(src);
                        true
                    };
                    if allocated {
                        self.fs.update_block_fresh(block, write);
                    } else {
                        self.fs.update_block(block, write);
                    }
                    if allocated {
                        data.blocks += self.fs.block_units(data.flags);
                    }
                    written += n;
                }
                data.size = len;
                data.mtime = now();
                data.ctime = data.mtime;
                self.fs.write_inode(self.ino, &data);
                self.fs.clear_inline_tail(self.ino)?;
                return Ok(());
            }
            let size = data.size;
            if len == size {
                return Ok(());
            }
            if len > size {
                data.size = len;
                self.fs.write_inode(self.ino, &data);
                return Ok(());
            }
            // Shrinking. The kept bytes never move - only the blocks past the new
            // end are given back - so a truncate is bounded by the tail, not the
            // file. Try the direct tail-free first; it covers the extent-mapped
            // files a real image (and `apk`) uses.
            let block_size = self.fs.block_size() as u64;
            let keep_blocks = len.div_ceil(block_size);
            if let Some(freed) = self.fs.free_blocks_after(&mut data, keep_blocks) {
                // Zero the bytes past the new end inside the last kept block, so a
                // later grow does not resurrect the truncated tail.
                let tail = (len % block_size) as usize;
                if tail > 0
                    && let Some(block) = self.fs.bmap_lookup(&data, keep_blocks - 1)
                {
                    self.fs.update_block(block, |page| {
                        for b in &mut page[tail..] {
                            *b = 0;
                        }
                        true
                    });
                }
                data.blocks = data
                    .blocks
                    .saturating_sub((freed as u32).saturating_mul(self.fs.block_units(data.flags)));
                data.size = len;
                data.mtime = now();
                data.ctime = data.mtime;
                self.fs.write_inode(self.ino, &data);
                return Ok(());
            }
            // A mapping the tail-free does not cover (a deep extent tree, or a
            // block map): the buffering path. It reads the kept prefix into memory -
            // slow and heavy for a large file, but correct, and rare.
            let keep = if len == 0 {
                Vec::new()
            } else {
                let mut prefix = vec![0u8; len as usize];
                self.read_at(0, &mut prefix)?;
                prefix
            };
            self.fs.free_blocks_of(&data);
            self.fs.reset_mapping(&mut data);
            data.blocks = 0;
            data.size = 0;
            data.mtime = now();
            data.ctime = data.mtime;
            self.fs.write_inode(self.ino, &data);
            if !keep.is_empty() {
                self.write_at(0, &keep)?;
            }
            Ok(())
        })();
        self.fs.end_operation();
        resized
    }
}

// The image-level tests build 128 KiB in-memory disks and mount them many
// times; under Miri that is minutes per sweep, so the host suite keeps them
// and Miri runs the cache module's focused tests beside the rest of the tree.
#[cfg(all(test, not(target_os = "none"), not(miri)))]
mod tests {
    use super::*;
    use alloc::string::{String, ToString};
    use alloc::vec;
    // The host test build links std, which the kernel itself never sees.
    extern crate std;

    /// An in-memory disk for host tests: a `Vec<u8>` behind the house lock.
    struct MemDev {
        bytes: RefLock<Vec<u8>>,
    }

    impl MemDev {
        fn new(blocks: usize) -> MemDev {
            MemDev {
                bytes: RefLock::new(vec![0u8; blocks * 1024]),
            }
        }
    }

    impl BlockDev for MemDev {
        fn capacity_sectors(&self) -> u64 {
            crate::sync::irq::with(|cs| self.bytes.borrow(cs).borrow().len() as u64 / 512)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) {
            crate::sync::irq::with(|cs| {
                let bytes = self.bytes.borrow(cs).borrow();
                let at = offset as usize;
                buf.copy_from_slice(&bytes[at..at + buf.len()]);
            });
        }

        fn write_at(&self, offset: u64, buf: &[u8]) {
            crate::sync::irq::with(|cs| {
                let mut bytes = self.bytes.borrow(cs).borrow_mut();
                let at = offset as usize;
                bytes[at..at + buf.len()].copy_from_slice(buf);
            });
        }
    }

    fn put16(bytes: &mut [u8], at: usize, v: u16) {
        bytes[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }

    fn put32(bytes: &mut [u8], at: usize, v: u32) {
        bytes[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    // Test image layout: block 0 boot, 1 superblock, 2 group descriptors,
    // 3 block bitmap, 4 inode bitmap, 5.. inode table (128-byte inodes),
    // then the root directory, then data. The table's length follows the
    // inode count, so the big-disk fixtures can hold enough inodes to fill
    // a directory index.
    const TABLE: usize = 5 * 1024;

    /// A minimal 1024-byte-block, one-group ext2 with an empty root
    /// directory. Enough structure to mount, and to hand-place files into.
    /// `total_blocks` sizes the disk; the small default keeps the original
    /// 128-block, 64-inode shape, the big ones grow the inode table to match
    /// the tests that fill a directory index.
    fn format_sized(total_blocks: usize) -> MemDev {
        let inodes = if total_blocks <= 128 { 64 } else { 1200 };
        let inode_blocks = inodes * 128 / 1024;
        let root_dir_block = 5 + inode_blocks;
        let used_blocks = root_dir_block; // blocks 1..=root_dir_block
        let dev = MemDev::new(total_blocks);
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let disk = &mut *disk;
            let sb = 1024;
            put32(disk, sb, inodes as u32); // inodes_count
            put32(disk, sb + 4, total_blocks as u32); // blocks_count
            put32(disk, sb + 12, (total_blocks - used_blocks) as u32); // free_blocks_count
            put32(disk, sb + 16, (inodes - 2) as u32); // free_inodes_count
            put32(disk, sb + 20, 1); // first_data_block
            put32(disk, sb + 24, 0); // log_block_size: 1024
            put32(disk, sb + 28, 0); // fragments == blocks
            put32(disk, sb + 32, 8192); // blocks_per_group
            put32(disk, sb + 36, 8192); // frags_per_group
            put32(disk, sb + 40, inodes as u32); // inodes_per_group
            put16(disk, sb + 56, MAGIC);
            put16(disk, sb + 58, 0x0001); // s_state: cleanly unmounted
            put16(disk, sb + 58, 1); // clean
            put32(disk, sb + 76, 1); // rev 1
            put32(disk, sb + 84, 11); // first_ino
            put16(disk, sb + 88, 128); // inode_size
            put32(disk, sb + 96, INCOMPAT_FILETYPE);

            put32(disk, 2 * 1024, 3); // block bitmap
            put32(disk, 2 * 1024 + 4, 4); // inode bitmap
            put32(disk, 2 * 1024 + 8, 5); // inode table
            // The three counters are packed u16s at 12, 14 and 16 - free
            // blocks, free inodes, used directories. Getting the middle one
            // wrong does not corrupt anything visibly: the allocator reads a
            // group with "no free inodes", skips it, and every create then
            // answers ENOSPC on a filesystem that is almost empty.
            put16(disk, 2 * 1024 + 12, (total_blocks - used_blocks) as u16); // free blocks
            put16(disk, 2 * 1024 + 14, (inodes - 2) as u16); // free inodes
            put16(disk, 2 * 1024 + 16, 1); // used dirs (the root)

            // Blocks 1..=root_dir_block are metadata and the root directory.
            // On a 1 KiB filesystem block 0 lives outside every group, so
            // bitmap bit b is block b + 1.
            for bit in 0..used_blocks {
                disk[3 * 1024 + bit / 8] |= 1 << (bit % 8);
            }
            disk[4 * 1024] = 0b0000_0011; // inodes 1 (bad) and 2 (root)

            let root = TABLE + 128; // inode 2, index 1
            put16(disk, root, S_IFDIR | 0o755);
            put32(disk, root + 4, 1024); // size
            put16(disk, root + 26, 2); // links
            put32(disk, root + 28, 2); // blocks in sectors
            put32(disk, root + 40, root_dir_block as u32);

            // "." and "..", the latter owning the rest of the block.
            write_dirent(disk, root_dir_block * 1024, 2, dirent_len(1), ".", FT_DIR);
            write_dirent(
                disk,
                root_dir_block * 1024 + dirent_len(1),
                2,
                1024 - dirent_len(1),
                "..",
                FT_DIR,
            );
        });
        dev
    }

    fn format() -> MemDev {
        format_sized(128)
    }

    /// The raw word at `offset` in the on-disk inode `ino`.
    fn inode_word(dev: &MemDev, ino: u32, offset: usize) -> u32 {
        crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            le32(&disk, TABLE + (ino as usize - 1) * 128 + offset)
        })
    }

    /// Convert an empty directory (nothing but "." and "..") into a one-leaf
    /// htree index, the shape a Linux conversion leaves behind: block 0
    /// becomes the index root and a fresh leaf - allocated by the caller at
    /// `leaf_block` - takes the (here: no) entries.
    fn make_indexed(dev: &MemDev, dir_ino: u32, leaf_block: u32) {
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let disk = &mut *disk;
            let at = TABLE + (dir_ino as usize - 1) * 128;
            let base = le32(disk, at + 40) as usize * 1024;
            let parent = le32(disk, base + 12); // ".." keeps its inode

            // Inode: the flag goes on, the leaf joins the directory, and
            // block[1] names it.
            let flags = le32(disk, at + 32) | INODE_INDEX_FL;
            put32(disk, at + 32, flags);
            let size = le32(disk, at + 4) + 1024;
            put32(disk, at + 4, size);
            let sectors = le32(disk, at + 28) + 2;
            put32(disk, at + 28, sectors);
            put32(disk, at + 44, leaf_block);

            // The leaf: one hole covering the whole block.
            let leaf = leaf_block as usize * 1024;
            put16(disk, leaf + 4, 1024);

            // Block 0 becomes the index root.
            write_dirent(disk, base, dir_ino, dirent_len(1), ".", FT_DIR);
            write_dirent(
                disk,
                base + dirent_len(1),
                parent,
                1024 - dirent_len(1),
                "..",
                FT_DIR,
            );
            put32(disk, base + 24, 0); // reserved_zero
            disk[base + 28] = 1; // half_md4
            disk[base + 29] = 8; // info_length
            disk[base + 30] = 0; // indirect_levels
            disk[base + 31] = 0; // unused flags
            put16(disk, base + 32, dx_root_limit(1024, 8, 0) as u16); // limit
            put16(disk, base + 34, 1); // count: the alias only
            put32(disk, base + 36, 1); // entry[0].block = the leaf

            // Bookkeeping: the leaf block is in use now.
            disk[3 * 1024 + (leaf_block as usize - 1) / 8] |= 1 << ((leaf_block - 1) % 8);
            for free in [2 * 1024 + 12, 1024 + 12] {
                let n = le16(disk, free) - 1;
                put16(disk, free, n);
            }
        });
    }

    /// Place a file by hand: inode, data block, both bitmaps, and a root
    /// directory entry carved out of the last entry's slack. Bypasses the
    /// filesystem entirely - the point is to read back host-written bytes.
    fn seed_file(dev: &MemDev, ino: u32, name: &str, data_block: u32, data: &[u8]) {
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let disk = &mut *disk;

            let at = TABLE + (ino as usize - 1) * 128;
            put16(disk, at, S_IFREG | 0o644);
            put32(disk, at + 4, data.len() as u32);
            put16(disk, at + 26, 1);
            put32(disk, at + 28, 2);
            put32(disk, at + 40, data_block);
            disk[data_block as usize * 1024..data_block as usize * 1024 + data.len()]
                .copy_from_slice(data);

            disk[4 * 1024 + (ino as usize - 1) / 8] |= 1 << ((ino - 1) % 8);
            // Bitmap bit b is block b + 1 on this image (see format()).
            disk[3 * 1024 + (data_block as usize - 1) / 8] |= 1 << ((data_block - 1) % 8);
            for at in [2 * 1024 + 12, 1024 + 12] {
                let n = le16(disk, at) - 1;
                put16(disk, at, n);
            }
            for at in [2 * 1024 + 16, 1024 + 16] {
                let n = le16(disk, at) - 1;
                put16(disk, at, n);
            }

            // Walk to the entry that owns the end of the root block and take
            // its slack. The root's block comes from the root inode - the
            // big fixtures lay the table out differently.
            let root_block = le32(disk, TABLE + 128 + 40) as usize * 1024;
            let root = &mut disk[root_block..];
            let mut last = 0;
            loop {
                let rec = le16(root, last + 4) as usize;
                if last + rec >= 1024 {
                    break;
                }
                last += rec;
            }
            let own = dirent_len(root[last + 6] as usize);
            assert!(
                le16(root, last + 4) as usize >= own + dirent_len(name.len()),
                "no slack left for the seed"
            );
            set16(root, last + 4, own as u16);
            let rest = le16(root, last + 4) as usize - own;
            write_dirent(root, last + own, ino, rest, name, FT_REG);
        });
    }

    use core::sync::atomic::AtomicUsize;

    /// The crash points a sweep checks: every write on the host, and the
    /// midpoint under Miri - where each point costs a full mount and replay
    /// and the sweep still pins the same transaction shape.
    fn crash_points(count: usize) -> alloc::vec::Vec<usize> {
        if cfg!(miri) {
            alloc::vec![count / 2]
        } else {
            (0..=count).collect()
        }
    }

    /// A device that applies the first `crash_after` writes and then silently
    /// drops every later one: a power loss at write `crash_after`. The bytes
    /// that did land stay readable through `inner`, so the test remounts the
    /// frozen image with a normal `MemDev`.
    struct CrashingDev {
        inner: Arc<MemDev>,
        writes: AtomicUsize,
        crash_after: usize,
    }

    impl BlockDev for CrashingDev {
        fn capacity_sectors(&self) -> u64 {
            self.inner.capacity_sectors()
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) {
            self.inner.read_at(offset, buf)
        }

        fn write_at(&self, offset: u64, buf: &[u8]) {
            // A write at index `writes` is the one that would have gone next;
            // after the crash the medium never sees it.
            if self.writes.fetch_add(1, Ordering::SeqCst) < self.crash_after {
                self.inner.write_at(offset, buf);
            }
        }

        fn flush(&self) -> bool {
            self.inner.flush()
        }
    }

    /// One device event, in the order the filesystem issued it. The bytes of a
    /// write are kept only as far as a test needs them - the first 32 are
    /// enough to read the journal superblock's `s_sequence`/`s_start`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Event {
        Write { offset: u64, head: Vec<u8> },
        Flush,
    }

    /// A device that records every write and every flush, in order.
    ///
    /// `flush` is what a transaction's phase boundaries are made of, and the
    /// journal's ordering claim is a statement about the *sequence* of events:
    /// the commit point is a write to the journal superblock that must follow a
    /// flush of the log's data. A `MemDev` cannot answer that question - it has
    /// no cache, so every write is "durable" the moment it is issued - and the
    /// crash-prefix pins cannot either, because they replay a single issue
    /// order rather than a device that could reorder within an unflushed
    /// window.
    struct RecordingDev {
        inner: Arc<MemDev>,
        events: RefLock<Vec<Event>>,
    }

    impl RecordingDev {
        fn new(inner: Arc<MemDev>) -> Self {
            RecordingDev {
                inner,
                events: RefLock::new(Vec::new()),
            }
        }

        fn take(&self) -> Vec<Event> {
            crate::sync::irq::with(|cs| core::mem::take(&mut *self.events.borrow(cs).borrow_mut()))
        }
    }

    impl BlockDev for RecordingDev {
        fn capacity_sectors(&self) -> u64 {
            self.inner.capacity_sectors()
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) {
            self.inner.read_at(offset, buf)
        }

        fn write_at(&self, offset: u64, buf: &[u8]) {
            self.inner.write_at(offset, buf);
            let head = buf[..buf.len().min(32)].to_vec();
            crate::sync::irq::with(|cs| {
                self.events
                    .borrow(cs)
                    .borrow_mut()
                    .push(Event::Write { offset, head });
            });
        }

        fn flush(&self) -> bool {
            crate::sync::irq::with(|cs| {
                self.events.borrow(cs).borrow_mut().push(Event::Flush);
            });
            self.inner.flush()
        }
    }

    /// A device with a **write-back cache**: `write_at` buffers bytes and
    /// `read_at` overlays the buffer on the medium, so the mounted filesystem
    /// reads its own unflushed writes; only `flush()` applies them to the
    /// `MemDev`. A power loss drops the buffer - exactly the promise `fsync`
    /// has to keep.
    struct CachedDev {
        inner: Arc<MemDev>,
        pending: RefLock<Vec<(u64, Vec<u8>)>>,
        flushes: AtomicUsize,
    }

    impl CachedDev {
        fn new(inner: Arc<MemDev>) -> CachedDev {
            CachedDev {
                inner,
                pending: RefLock::new(Vec::new()),
                flushes: AtomicUsize::new(0),
            }
        }
    }

    impl BlockDev for CachedDev {
        fn capacity_sectors(&self) -> u64 {
            self.inner.capacity_sectors()
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) {
            self.inner.read_at(offset, buf);
            crate::sync::irq::with(|cs| {
                let pending = self.pending.borrow(cs).borrow();
                let start = offset as usize;
                for (at, bytes) in pending.iter() {
                    let at = *at as usize;
                    let end = at + bytes.len();
                    if start < end && at < start + buf.len() {
                        let lo = start.max(at);
                        let hi = (start + buf.len()).min(end);
                        buf[lo - start..hi - start].copy_from_slice(&bytes[lo - at..hi - at]);
                    }
                }
            });
        }

        fn write_at(&self, offset: u64, buf: &[u8]) {
            crate::sync::irq::with(|cs| {
                self.pending
                    .borrow(cs)
                    .borrow_mut()
                    .push((offset, buf.to_vec()));
            });
        }

        fn flush(&self) -> bool {
            crate::sync::irq::with(|cs| {
                let mut pending = self.pending.borrow(cs).borrow_mut();
                for (at, bytes) in pending.drain(..) {
                    self.inner.write_at(at, &bytes);
                }
            });
            self.flushes.fetch_add(1, Ordering::SeqCst);
            true
        }
    }

    fn mounted(dev: Arc<dyn BlockDev>) -> Ext4Fs {
        Ext4Fs::mount(dev).expect("the test image mounts")
    }

    /// How many **device writes** one `create` costs - six, measured by this
    /// test against a counting device - which is the number item 342 has to
    /// lower (`docs/notes/` §10.7b: those writes at 0.5-1 ms each are the
    /// measured 1 324 µs, and a dirty-block cache's whole claim is that it drops
    /// this).
    ///
    /// It measured **seven** when the instrument was first written, one more
    /// than the walk of the code predicted: the walk counted `alloc_inode`'s
    /// four, the directory block and the parent's inode, and the device saw the
    /// new inode's record written twice - once zeroed by `alloc_inode`, then
    /// again as the child's header. `new_inode` now makes that one edit
    /// (`write_new_inode`), so the bound is six.
    ///
    /// The bound is a ratchet, not a wish: it is what the filesystem costs today,
    /// so a change that raises the write amplification fails here, and the cache
    /// that lowers it lowers this constant in the same commit (the same shape as
    /// `xtask/src/clippy.rs`'s baselines).
    ///
    /// Since the write-back cache (§3.37) the edit path costs **zero** device
    /// writes: the six or seven blocks a create dirties stay in the cache and
    /// leave in one flush, which the second half of the test measures - that is
    /// the whole claim the cache makes, and the numbers that go with it are
    /// `docs/notes/` §3.37.
    /// `sync(2)`'s door: `FileSystem::sync` must hand the cache's edits to the
    /// device, because that is the only thing that makes a program's `sync`
    /// mean what it says. The counterfactual is the constant-0 arm §3.37
    /// records: with the cache holding a create's blocks, a `sync` that answers
    /// without this call leaves them in memory, and a poweroff eats them.
    /// An ext4 directory and a ramfs directory are never one filesystem: the
    /// pair answers `Some(true)` both ways, which the syscall layer turns into
    /// `EXDEV` (§3.98); an implementation that has not answered the question
    /// still returns `None` and keeps the copy path.
    #[test]
    fn a_ramfs_directory_is_a_different_filesystem() {
        let fs = mounted(Arc::new(format_ext4()));
        let ext4_dir: Arc<dyn Inode> = fs.root();
        let ram = crate::vfs::ramfs::RamFs::new();
        let ram_dir = ram
            .root()
            .create("d", crate::vfs::NodeKind::Dir, None)
            .unwrap();
        assert_eq!(ext4_dir.different_filesystem(&ram_dir), Some(true));
        assert_eq!(ram_dir.different_filesystem(&ext4_dir), Some(true));
        let a = ext4_dir.create("a", NodeKind::Dir, None).unwrap();
        let b = ext4_dir.create("b", NodeKind::Dir, None).unwrap();
        assert_eq!(
            a.different_filesystem(&b),
            Some(false),
            "one volume, one filesystem"
        );
    }

    /// §3.97: a same-filesystem rename moves the **entry**; the inode, its
    /// extended attributes and (through the syscall layer's hard-link no-op)
    /// its other names survive. The copy path this replaced gave the new name
    /// a fresh inode - measured on the guest before the change: `st_ino` moved
    /// and `st_nlink` fell, while Linux answers the same number and the same
    /// count.
    #[test]
    fn a_same_filesystem_rename_moves_the_entry_not_the_body() {
        use crate::vfs::xattr::XattrOps;
        let fs = mounted(Arc::new(format_ext4()));
        let root: Arc<dyn Inode> = fs.root();
        let a = root.create("a", NodeKind::File, None).expect("create a");
        assert_eq!(a.write_at(0, b"body"), Ok(4));
        a.xattr_store()
            .expect("the disk store")
            .set("user.k", b"v", 0)
            .expect("set");
        let ino_a = a.metadata().ino;
        assert_eq!(
            root.rename_child("a", &root, "b", None),
            Ok(()),
            "one filesystem, so the entry must move"
        );
        let b = root.lookup("b").expect("the new name");
        assert_eq!(
            b.metadata().ino,
            ino_a,
            "a rename moves the name; a copy would give it a new inode"
        );
        assert_eq!(read_all(&*b, 4), &b"body"[..]);
        let mut buf = [0u8; 8];
        assert_eq!(
            b.xattr_store()
                .expect("the disk store")
                .get("user.k", Some(&mut buf))
                .expect("get"),
            1,
            "the attribute travels with the inode"
        );
        assert!(root.lookup("a").is_err(), "and the old name is gone");
        fs.flush_all();
    }

    #[test]
    fn sync_hands_the_cache_to_the_device() {
        let dev = mpos_blk::Counted::new("ext4-sync", Arc::new(format()), || 0);
        let fs = mounted(dev.clone());
        fs.root()
            .create("durable", NodeKind::File, None)
            .expect("create answers");
        let held = dev.writes();
        assert_eq!(held, 0, "the create reached the device without a flush");
        <Ext4Fs as FileSystem>::sync(&fs);
        assert!(
            dev.writes() > held,
            "sync answered without handing the cache to the device"
        );
    }

    #[test]
    fn a_create_costs_this_many_device_writes() {
        let dev = mpos_blk::Counted::new("ext4-writes", Arc::new(format()), || 0);
        let fs = mounted(dev.clone());
        let root = fs.root();
        let before = dev.writes();
        root.create("counted", NodeKind::File, None)
            .expect("create answers");
        let cost = dev.writes() - before;
        assert_eq!(
            cost, 0,
            "a create still reaches the device directly ({cost} writes); the \
             cache is supposed to hold it until the flush"
        );
        fs.flush_all();
        let flushed = dev.writes() - before;
        assert!(
            flushed <= 6,
            "one create's flush cost {flushed} device writes, above the recorded 6"
        );
    }

    /// A recycled inode's whole record is zeroed in the same edit that stores
    /// its header, so no byte of the previous incarnation's extra area (xattrs,
    /// the preserved tail) survives into the new file.
    ///
    /// This is the pin for the edit that lowered one `create` from seven device
    /// writes to six (`write_new_inode`): folding the zero into the header write
    /// would be wrong if it zeroed only the 112 parsed bytes. The tail is
    /// dirtied through the cache first, then the number is recycled, so the
    /// assertion fails if the fresh edit stops covering the whole record.
    #[test]
    fn a_recycled_inode_record_is_zeroed_before_its_header_lands() {
        let fs = mounted(Arc::new(format()));
        let root = fs.root();

        let first = root
            .create("tail-dirty", NodeKind::File, None)
            .expect("create");
        let ino = first.number() as u32;
        let (block, off) = fs.core.inode_pos(ino).expect("the inode has a record");
        let size = fs.core.sb.inode_size as usize;
        assert!(
            size > INODE_PARSED,
            "the fixture has an extra area to dirty"
        );
        fs.core.update_block(block, |page| {
            page[off + INODE_PARSED..off + size].fill(0xAB);
            true
        });
        drop(first);
        root.unlink("tail-dirty").expect("unlink");

        let second = root
            .create("tail-fresh", NodeKind::File, None)
            .expect("create");
        assert_eq!(
            second.number() as u32,
            ino,
            "the allocator reuses the number"
        );

        let mut record = vec![0u8; size];
        fs.core.read_bytes(block, off, &mut record);
        assert!(
            record[INODE_PARSED..].iter().all(|&b| b == 0),
            "the new incarnation inherited the old tail: {:02x?}",
            &record[INODE_PARSED..]
        );
    }

    /// A directory entry naming an inode whose link count is already zero is
    /// damage Linux refuses with `EUCLEAN`, and this kernel must not describe
    /// the file instead.
    ///
    /// The state is what a killed writer leaves behind, and it is reachable:
    /// `stat` used to answer `Links: 1` for it (the "untracked" convention
    /// folding into a tracked zero) while `unlink` answered `EIO`
    /// (`docs/notes/` §3.33). Both halves are pinned here - the lookup refuses
    /// like `ext4_iget`, and the handle's own count is the zero the disk says.
    #[test]
    fn a_dirent_naming_a_deleted_inode_is_refused_as_unclean() {
        let fs = mounted(Arc::new(format()));
        let root = fs.root();
        let file = root.create("ghost", NodeKind::File, None).expect("create");
        let ino = file.number() as u32;

        let mut data = fs.core.read_inode(ino);
        data.links = 0;
        fs.core.write_inode(ino, &data);

        assert!(
            matches!(root.lookup("ghost"), Err(VfsError::Unclean)),
            "a reachable zero-link inode is EUCLEAN, not a described file"
        );
        assert!(
            matches!(root.unlink("ghost"), Err(VfsError::Unclean)),
            "and the door that would free it refuses the same way"
        );
        assert_eq!(
            file.nlink(),
            Some(0),
            "the on-disk count is not folded away"
        );
    }

    #[test]
    fn the_reach_check_follows_the_destinations_parent_chain() {
        let fs = mounted(Arc::new(format()));
        let root = fs.root();
        let sub = root.create("sub", NodeKind::Dir, None).expect("sub");
        let inner = sub.create("inner2", NodeKind::Dir, None).expect("inner2");
        assert!(
            crate::vfs::subtree_contains(&sub, &inner),
            "sub contains inner2 through its `..`"
        );
        assert!(
            !crate::vfs::subtree_contains(&inner, &sub),
            "inner2 does not contain sub"
        );
        assert!(
            !crate::vfs::subtree_contains(&sub, &root),
            "the root is not inside sub"
        );
    }

    /// A block the cache already holds is copied, not planned.
    ///
    /// Before a fetch the read path plans a demand run: `contiguous_run` walks
    /// up to sixteen extents to find how far the device can move in one call.
    /// That walk is an answer about a *fetch*, and a resident block never
    /// needed it - measured on the machine, it was ten of the thirteen
    /// microseconds a cached page read cost, because a page-at-a-time reader
    /// (a private mapping's fault, a loader) asks for one block at a time
    /// (`docs/notes/` §10.18). Counting plans rather than a clock is what
    /// makes the claim testable on the host.
    /// A block the cache already holds is copied, not planned.
    ///
    /// Before a fetch the read path plans a demand run: `contiguous_run` walks
    /// up to sixteen extents to find how far the device can move in one call.
    /// That walk is an answer about a *fetch*, and a resident block never
    /// needed it - measured on the machine it was ten of the thirteen
    /// microseconds a cached page read cost, because a page-at-a-time reader
    /// (a private mapping's fault, a loader) asks for one block at a time
    /// (`docs/notes/` §10.18). Counting plans rather than a clock is what
    /// makes the claim testable on the host.
    ///
    /// The file is written through this mount, so its first block is resident
    /// by the time it is read - which is exactly the state the rule is about,
    /// and the state every `write` then `read` leaves behind. Before the rule
    /// both reads below planned a sixteen-block run apiece.
    #[test]
    fn a_resident_block_is_copied_not_planned() {
        // `RUN_PLANS` is process-global and this claim is a *difference* of
        // it, so any test that plans a run in parallel makes the difference
        // read as a plan. The tree's answer to a claim about a global is
        // `sched::test_lock` (its other users: `smp`, `aio`, `timerfd`);
        // measured 2026-12-18, without it this reddened once in three whole
        // runs when the inline-csum test built and mounted its own image
        // beside it.
        let _only = crate::sched::test_lock::take();
        let fs = Arc::new(mounted(Arc::new(format())));
        let root = fs.root();
        let file = root.create("paged", NodeKind::File, None).expect("create");
        let body = vec![0x5au8; 2048];
        file.write_at(0, &body).expect("write");

        let before = RUN_PLANS.load(Ordering::Relaxed);
        let mut buf = vec![0u8; 1024];
        for _ in 0..3 {
            let n = file.read_at(0, &mut buf).expect("read");
            assert_eq!(n, 1024, "a whole block");
            assert_eq!(&buf[..], &body[..1024], "the bytes are the file's");
        }
        assert_eq!(
            RUN_PLANS.load(Ordering::Relaxed),
            before,
            "a block the cache holds is copied, not planned again"
        );
    }

    fn read_all(inode: &dyn Inode, len: usize) -> Vec<u8> {
        let mut buf = vec![0u8; len];
        let n = inode.read_at(0, &mut buf).expect("read_at works");
        buf.truncate(n);
        buf
    }

    /// A number handed back to the allocator is a new incarnation, and a
    /// handle from before it is refused rather than asked to describe the new
    /// file. Measured shape: `unlink` puts the number straight back into the
    /// bitmap, so the next `create` of the same name gets it
    /// (`docs/notes/` §6.71a).
    ///
    /// The handle here is a bare [`Inode`] with nothing holding it - not a
    /// description. That is a host-test shape with no Linux analogue, and it
    /// is what makes this the test of the *gate*: nothing keeps the number, so
    /// `unlink` frees it at once and the next `create` takes it. A description
    /// would keep it and the recycle would not happen at all, which is the
    /// other half of the contract and the next test's subject.
    #[test]
    fn a_recycled_inode_number_refuses_the_old_handle() {
        let fs = Arc::new(mounted(Arc::new(format())));
        let root = fs.root();

        let old = root.create("bins", NodeKind::File, None).expect("create");
        old.write_at(0, b"first incarnation").expect("write");
        let freed = old.number();
        assert!(old.name_is_gone().eq(&false), "it has a name at first");

        // The name goes, and with it the table entry. Nothing holds the
        // number, so the record is released rather than kept for a reader:
        // its size and its block pointers are zeroed by `free_inode`, which
        // is what stops a filesystem check finding two inodes claiming one
        // block (`docs/notes/` §3.48).
        root.unlink("bins").expect("unlink");
        assert!(old.name_is_gone(), "the last name is gone");
        let mut buf = [0u8; 7];
        assert_eq!(
            old.read_at(0, &mut buf).expect("read"),
            0,
            "a released record holds no bytes"
        );

        // The same number comes back for a different file.
        let new = root.create("bins", NodeKind::File, None).expect("create");
        assert_eq!(new.number(), freed, "the allocator reuses the number");
        new.write_at(0, b"SECOND").expect("write the new file");

        // The old handle now names nothing: every door that can carry an error
        // says the incarnation is gone, and none of them describes the new file.
        assert_eq!(old.read_at(0, &mut buf), Err(VfsError::Stale));
        assert_eq!(
            old.nlink(),
            Some(0),
            "and the infallible ones say nothing at all"
        );
        assert_eq!(old.metadata().size, 0);
        assert!(new.read_at(0, &mut buf).is_ok(), "the new handle is fine");
    }

    /// The file a descriptor was opened on keeps its bytes after `unlink`,
    /// because the descriptor is what holds the number out of the allocator -
    /// Linux's orphan list, and the reason a program can keep writing a file
    /// whose last name just went.
    ///
    /// The holder must be a *description*, not a bare inode handle: `i_count`
    /// counts open files, so the claim is taken in [`crate::vfs::file::File::new`]
    /// and given back in its `Drop`. A handle nothing holds is a freed inode,
    /// and the test above says so.
    #[test]
    fn an_unlinked_file_keeps_its_bytes_while_a_description_holds_it() {
        let fs = Arc::new(mounted(Arc::new(format())));
        let root = fs.root();
        let file = root.create("bytes", NodeKind::File, None).expect("create");
        file.write_at(0, b"survives").expect("write");

        // What `open` does: the description claims the number for as long as
        // it is open, so `unlink` below takes the name and not the blocks.
        let description = crate::vfs::file::File::new(file.clone());
        root.unlink("bytes").expect("unlink");

        let mut buf = [0u8; 8];
        assert_eq!(description.read(&mut buf).expect("read"), 8);
        assert_eq!(&buf, b"survives");

        // And the bytes are the file's own, not a reread of a record that was
        // never released: writing through the description after the name went
        // must land.
        description.set_pos(8);
        description.write(b"-still").expect("write after unlink");
        let mut all = [0u8; 14];
        assert_eq!(description_read_at(&description, &mut all), 14);
        assert_eq!(&all, b"survives-still");
    }

    /// Read a description from the start without disturbing where it is
    /// positioned, for a test that wants the whole file.
    fn description_read_at(description: &crate::vfs::file::File, buf: &mut [u8]) -> usize {
        let saved = description.pos();
        description.set_pos(0);
        let n = description.read(buf).expect("read");
        description.set_pos(saved);
        n
    }

    #[test]
    fn mount_rejects_bytes_that_are_not_ext2() {
        assert!(Ext4Fs::mount(Arc::new(MemDev::new(128))).is_err());
    }

    /// A file that is still being mapped may not have its number handed to
    /// the next `create`, because a private mapping reads its pages one at a
    /// time and will ask for pages after `mmap` returned.
    ///
    /// This is the host half of §6.200. The measured failure it prevents, in
    /// the guest: a mapping of an ext4 file whose untouched page is read after
    /// its last name went and its number was recycled answers `ESTALE` from
    /// the incarnation check, which `FilePages` can only turn into a refused
    /// fault - `SIGSEGV` where Linux serves the mapped bytes. That is how
    /// `apk upgrade` died in the middle of a package, on a `libcrypto` page it
    /// had never touched, when `Ctrl+C` made it read one more.
    ///
    /// Two claims, and the second is the one that would go wrong if the pin
    /// merely *delayed* the recycle instead of suppressing it: the mapping
    /// either keeps the number or it does not, and a number that is still
    /// allocated must not come back to a different name.
    #[test]
    fn a_mapping_keeps_its_number_out_of_the_allocator_until_it_goes() {
        let fs = Arc::new(mounted(Arc::new(format())));
        let root = fs.root();
        let file = root.create("mapped", NodeKind::File, None).expect("create");
        file.write_at(0, b"original bytes").expect("write");
        let held = file.number();

        // What `mmap` of this file does: a claim on the number that outlives
        // any one page read.
        file.hold_number();
        root.unlink("mapped").expect("unlink");
        assert!(
            file.name_is_gone(),
            "the name is gone while the mapping is not"
        );

        // The mapping still answers, and the allocator may not reuse the
        // number: every `create` has to find another one.
        let mut buf = [0u8; 14];
        assert_eq!(file.read_at(0, &mut buf).expect("read"), 14);
        assert_eq!(&buf, b"original bytes");

        let mut others = Vec::new();
        for i in 0..8 {
            let name = alloc::format!("filler-{i}");
            let made = root.create(&name, NodeKind::File, None).expect("create");
            assert_ne!(
                made.number(),
                held,
                "the allocator handed out a number a live mapping still reads"
            );
            others.push(made);
        }

        // The mapping going is what puts the number back: the next create
        // after it may take it, and until then nothing else changed.
        file.release_number();
        let after = root.create("after", NodeKind::File, None).expect("create");
        assert_eq!(
            after.number(),
            held,
            "the number came back once the mapping went"
        );
    }

    /// The handle cache holds one live incarnation per inode number, not one
    /// entry per incarnation the volume has ever lived through.
    ///
    /// It used to hold the latter: `Core::handle` keyed on
    /// `(number, incarnation)`, inserted, and never removed, so a mount that
    /// had seen many incarnations of many numbers grew by an entry per reuse
    /// for as long as it was mounted. A package upgrade is the shape that
    /// makes it matter - `apk` create/write/rename/unlinks thousands of files
    /// through one mount, and the allocator bumps a number's generation every
    /// time it hands that number out again - and the growth was monotonic, so
    /// it was a leak the machine eventually paid for rather than a high-water
    /// mark it recovered from. Compare the block cache, which is a fixed
    /// `CACHE_SLOTS` array.
    ///
    /// The counterfactual is this test with the eviction removed: `1 -> 21`
    /// entries over the twenty cycles below.
    #[test]
    fn the_handle_cache_does_not_grow_without_a_bound() {
        let fs = Arc::new(mounted(Arc::new(format())));
        let root = fs.root();

        // The root's own handle, plus whatever `root()` needed, is the floor.
        let floor = fs.core.cached_handles();
        assert!(
            floor >= 1,
            "the mount handed out no handle for its own root"
        );

        // Twenty create/unlink cycles: every `create` mints a fresh
        // incarnation of a number (the allocator bumps the generation on
        // reuse), so each cycle adds at least one entry that can never be
        // answered again - the handle it belongs to is already refused.
        let mut peak = floor;
        for i in 0..20 {
            let name = alloc::format!("churn-{i}");
            let made = root.create(&name, NodeKind::File, None).expect("create");
            made.write_at(0, b"x").expect("write");
            drop(made);
            root.unlink(&name).expect("unlink");
            peak = peak.max(fs.core.cached_handles());
        }

        // A handle cache is a cache, not a log of everything the mount has
        // ever seen: the entries it keeps must be bounded by something other
        // than the number of incarnations the volume has lived through.
        assert!(
            fs.core.cached_handles() <= 8,
            "the handle cache grew to {} entries over 20 create/unlink cycles \
             (started at {floor}, peaked at {peak}): every incarnation is \
             retained for the mount's life, so a package upgrade leaks until \
             the machine runs out (`docs/notes/` \u{a7}6.202)",
            fs.core.cached_handles()
        );
        // The generation table has the same shape and the same bound: an
        // entry per number is enough, not an entry per incarnation.
        assert!(
            fs.core.generation_entries() <= 8,
            "the generation table grew to {} entries over 20 cycles",
            fs.core.generation_entries()
        );
    }

    /// A number that was never mapped is still freed at `unlink`, which is the
    /// behaviour the pin must not have cost.
    #[test]
    fn an_unmapped_file_still_frees_its_number_at_unlink() {
        let fs = Arc::new(mounted(Arc::new(format())));
        let root = fs.root();
        let first = root.create("one", NodeKind::File, None).expect("create");
        let number = first.number();
        root.unlink("one").expect("unlink");

        let mut reused = false;
        for i in 0..8 {
            let name = alloc::format!("probe-{i}");
            let made = root.create(&name, NodeKind::File, None).expect("create");
            if made.number() == number {
                reused = true;
                break;
            }
        }
        assert!(
            reused,
            "an unmapped number was not returned to the allocator"
        );
    }

    /// A number whose last name went while a description held it comes back to
    /// the namespace when that number is linked again - and its holder's
    /// release must not then free an inode that a directory entry still names.
    ///
    /// This is the pair to the orphan list's first half. `unlink` notes the
    /// number as waiting for its holder (`mark_orphaned`), and the release
    /// frees it once the holder goes. A `link` in between gives the number a
    /// name back, so the wait has to be cancelled - Linux's `ext4_link` calls
    /// `ext4_orphan_del` for exactly this - or the last holder's `Drop` frees
    /// an inode the directory still points at, and the next `create` hands the
    /// number to a second file while the entry keeps naming the first.
    ///
    /// Reachable the way a package tool reaches it: `linkat(AT_EMPTY_PATH)` on
    /// a description whose name went (`t-link`'s subject).
    #[test]
    fn a_relinked_number_is_not_freed_when_its_holder_goes() {
        let fs = Arc::new(mounted(Arc::new(format())));
        let root = fs.root();
        let file = root.create("gone", NodeKind::File, None).expect("create");
        file.write_at(0, b"payload").expect("write");
        let number = file.number();

        let description = crate::vfs::file::File::new(file.clone());
        root.unlink("gone").expect("unlink");
        root.link("back", &file)
            .expect("link the number to a new name");

        // The holder goes; the name stands, so nothing may be freed.
        drop(description);

        // The name still resolves to the same file, with its bytes.
        let found = root.lookup("back").expect("the new name still resolves");
        assert_eq!(found.number(), number, "the entry names the same inode");
        let mut buf = [0u8; 7];
        assert_eq!(found.read_at(0, &mut buf).expect("read"), 7);
        assert_eq!(&buf, b"payload", "and its bytes are still its own");

        // And the allocator did not hand the number to anybody else.
        for i in 0..8 {
            let name = alloc::format!("other-{i}");
            let made = root.create(&name, NodeKind::File, None).expect("create");
            assert_ne!(
                made.number(),
                number,
                "a live name's number was handed to a second file"
            );
        }
    }

    /// Two superblock words say where the format's own bookkeeping starts, and
    /// both are consumed by subtraction on the way there: the recorded position
    /// of the superblock is the distance from its block's start to byte 1024,
    /// and the first inode group 0's allocator may offer is `s_first_ino` less
    /// one. A volume that names a block past the one holding its own
    /// superblock - the pair (1, 4096), or any number above 1 - or that claims
    /// to reserve nothing, is therefore not an unusual layout but an underflow,
    /// and `Super::parse` answers it as the refusal it is rather than as a
    /// mount that panics on its first read.
    #[test]
    fn a_superblock_that_underflows_its_own_geometry_is_refused() {
        for (at, value, what) in [
            (20, 2u32, "a first data block past the superblock's own"),
            (20, u32::MAX, "a first data block no block size reaches"),
            (84, 0u32, "a volume that reserves no inodes at all"),
        ] {
            let dev = format();
            crate::sync::irq::with(|cs| {
                let mut disk = dev.bytes.borrow(cs).borrow_mut();
                put32(&mut disk, 1024 + at, value);
            });
            assert!(
                Ext4Fs::mount(Arc::new(dev)).is_err(),
                "{what} mounted anyway"
            );
        }
    }

    /// The device is what makes `s_blocks_count` a bound worth trusting: every
    /// block number read later is checked against it, so a volume that claims
    /// more blocks than the disk holds does not merely describe itself
    /// wrongly - it makes every check that would catch a lying pointer agree
    /// with the lie. Refused at mount, the way Linux refuses it.
    #[test]
    fn a_volume_larger_than_its_device_is_refused() {
        let dev = format();
        // The fixture's device is 128 blocks of 1024 bytes; claim a thousand
        // times that, which is the shape of a number a broken or invented
        // superblock carries.
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            put32(&mut disk, 1024 + 4, 128 * 1000);
        });
        assert!(
            Ext4Fs::mount(Arc::new(dev)).is_err(),
            "a filesystem wider than its disk mounted"
        );
    }

    /// The same claim in the *high* half of a 64-bit `s_blocks_count`: the
    /// multiplication that turns blocks into bytes is the check, and it has to
    /// survive a number that overflows it rather than wrapping into the range
    /// the device can hold.
    #[test]
    fn a_block_count_that_overflows_its_own_byte_count_is_refused() {
        let dev = format();
        ext4_feature(&dev, 1024 + 96, INCOMPAT_64BIT);
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            put32(&mut disk, 1024 + 4, u32::MAX);
            put32(&mut disk, 1024 + 336, u32::MAX); // the high half of the count
        });
        assert!(
            Ext4Fs::mount(Arc::new(dev)).is_err(),
            "a block count whose byte count overflows mounted"
        );
    }
    /// values contain spaces and `=` (`--background=cyan`), consumed in many
    /// small chunked `read_at` calls and split on tabs. This is the exact byte
    /// path a corrupted theme read would ride through, so pinning it rules the
    /// filesystem in or out as the source of a garbled line.
    #[test]
    fn a_theme_shaped_file_reads_back_intact_under_chunked_reads() {
        let dev = Arc::new(format());
        let fs = Ext4Fs::mount(dev).expect("mount");
        let root = fs.root();
        let file = root
            .create("default.theme", NodeKind::File, None)
            .expect("create");
        let mut body: Vec<u8> = Vec::new();
        for name in [
            "fish_color_normal",
            "fish_color_search_match",
            "fish_pager_color_progress",
        ] {
            body.extend_from_slice(name.as_bytes());
            body.push(b'\t');
            body.extend_from_slice(b"brwhite --background=cyan --bold\n");
        }
        assert_eq!(file.write_at(0, &body).unwrap(), body.len());

        // Read it back the way a reader with a small buffer does.
        let mut got: Vec<u8> = Vec::new();
        let mut off = 0u64;
        loop {
            let mut chunk = [0u8; 13]; // deliberately not a block or line size
            let n = file.read_at(off, &mut chunk).unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&chunk[..n]);
            off += n as u64;
        }
        assert_eq!(got, body, "the bytes come back exactly");

        // Split like `read -t`: the tab field before the value must be intact.
        let text = String::from_utf8_lossy(&got);
        let first_line = text.lines().next().unwrap();
        let toks: Vec<&str> = first_line.split('\t').collect();
        assert_eq!(toks[0], "fish_color_normal");
        assert_eq!(toks[1], "brwhite --background=cyan --bold");
    }

    #[test]
    fn a_seeded_file_and_a_hole_read_back_exactly() {
        let dev = Arc::new(format());
        seed_file(
            &dev,
            11,
            "hello.txt",
            14,
            b"hello from the host-written image\n",
        );
        // A sparse second file: first block unmapped, data in the second.
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let disk = &mut *disk;
            let at = TABLE + 11 * 128; // inode 12
            put16(disk, at, S_IFREG | 0o644);
            put32(disk, at + 4, 2048);
            put16(disk, at + 26, 1);
            put32(disk, at + 28, 2);
            put32(disk, at + 44, 15); // i_block[1] only: block 0 is a hole
            disk[15 * 1024..15 * 1024 + 4].copy_from_slice(b"tail");
            disk[4 * 1024 + 1] |= 1 << ((12 - 1) % 8);
            disk[3 * 1024 + 14 / 8] |= 1 << (14 % 8); // bit 14 is block 15

            // hello.txt owns the block end; shrink it and insert behind it.
            let root = &mut disk[13 * 1024..];
            set16(root, 24 + 4, dirent_len(9) as u16);
            write_dirent(
                root,
                24 + dirent_len(9),
                12,
                1024 - 24 - dirent_len(9),
                "sparse",
                FT_REG,
            );
        });

        let fs = mounted(dev);
        let root = fs.root();
        let hello = root.lookup("hello.txt").expect("seeded file is found");
        assert_eq!(hello.metadata().size, 34);
        assert_eq!(
            read_all(&*hello, 64),
            b"hello from the host-written image\n".to_vec()
        );

        let sparse = root.lookup("sparse").expect("sparse file is found");
        let bytes = read_all(&*sparse, 2048);
        assert_eq!(bytes.len(), 2048);
        assert!(bytes[..1024].iter().all(|&b| b == 0), "the hole is zeros");
        assert_eq!(&bytes[1024..1028], b"tail");
        assert_eq!(root.lookup("missing").err(), Some(VfsError::NoEntry));
    }

    /// The byte pattern the QEMU gate writes to the real disk, mirrored here.
    fn pattern(i: usize) -> u8 {
        (i * 31 + 7) as u8
    }

    /// A read whose block another core evicts between the ensure and the
    /// copy-out must read it again, not panic. The live reading this is the
    /// pin for: `ensure_block left the block resident` (`src/vfs/ext4/mod.rs`,
    /// the old `expect` in `cached_block`) while `rustup` unpacked on the
    /// installed image on four cores (`docs/notes/` §3.124).
    ///
    /// The arm is exact and deterministic: the test names the block, so no
    /// other test's read can consume it, and the eviction happens in the one
    /// gap the race uses.
    #[test]
    fn a_read_whose_block_is_evicted_before_the_copy_answers_it() {
        let fs = mounted(Arc::new(format()));
        // `format_sized`'s layout for `format()`: 64 inodes at 128 bytes are
        // eight inode-table blocks (5..13), so the root directory's own data
        // block is 13 - metadata this image has and a read of it is one
        // `cached_block`.
        let root_dir_block = 13;
        let mut want = [0u8; 1024];
        fs.core.read_bytes(root_dir_block, 0, &mut want);

        evict_before_next_copy_of(root_dir_block);
        let mut got = [0u8; 1024];
        fs.core.read_bytes(root_dir_block, 0, &mut got);
        assert_eq!(got, want, "the re-read is the block, not the slot");
    }

    #[test]
    fn writes_span_direct_and_indirect_and_survive_a_remount() {
        const LEN: usize = 20 * 1024; // 12 direct blocks + 8 through an indirect
        let dev = Arc::new(format());
        let fs = mounted(dev.clone());
        let root = fs.root();
        let out = root
            .create("out.bin", NodeKind::File, None)
            .expect("create");
        let bytes: Vec<u8> = (0..LEN).map(pattern).collect();
        assert_eq!(out.write_at(0, &bytes).unwrap(), LEN);
        // Rewriting a middle chunk in place must not disturb its neighbours.
        assert_eq!(out.write_at(5 * 1024, b"MIDDLE").unwrap(), 6);
        // The cache is write-back: the remount below can only see a flush.
        fs.flush_all();

        drop(out);
        drop(root);
        drop(fs);

        // A fresh mount over the same device: cold cache, the disk is truth.
        let fs2 = mounted(dev);
        let back = fs2
            .root()
            .lookup("out.bin")
            .expect("the file is on the disk");
        assert_eq!(back.metadata().size as usize, LEN);
        let read_back = read_all(&*back, LEN);
        assert_eq!(&read_back[5 * 1024..5 * 1024 + 6], b"MIDDLE");
        for (i, &b) in read_back.iter().enumerate() {
            if (5 * 1024..5 * 1024 + 6).contains(&i) {
                continue;
            }
            assert_eq!(b, pattern(i), "byte {i} (block {})", i / 1024);
        }
    }

    #[test]
    fn directory_growth_uses_new_blocks_when_slack_runs_out() {
        let dev = Arc::new(format());
        let fs = mounted(dev);
        let root = fs.root();
        // Names long enough that a handful fill one block: real length
        // align4(8 + 60) = 68, so a block holds ~14 entries before a second
        // directory block must be allocated.
        let names: Vec<String> = (0..40)
            .map(|i| alloc::format!("f{i:02}-{}", "x".repeat(54)))
            .collect();
        for name in &names {
            root.create(name, NodeKind::File, None)
                .unwrap_or_else(|e| panic!("create {name}: {e:?}"));
        }
        for name in &names {
            root.lookup(name)
                .unwrap_or_else(|e| panic!("lookup {name}: {e:?}"));
        }

        assert_eq!(root.lookup(&names[0]).unwrap().metadata().ino, 11);
        let root_data = fs.core.read_inode(ROOT_INO);
        assert!(root_data.size > 1024, "the directory grew");
        assert!(
            root_data.block[1] != 0,
            "a second directory block was mapped"
        );
    }

    #[test]
    fn truncating_to_zero_leaves_no_tail_and_frees_the_blocks() {
        let dev = Arc::new(format());
        assert_eq!(free_counts(&dev), (115, 62));
        let fs = mounted(dev.clone());
        let root = fs.root();
        let file = root.create("log", NodeKind::File, None).expect("create");
        // Three blocks' worth, so the tail is real blocks rather than bytes
        // inside the block the head lives in.
        let long = vec![b'x'; 3 * 1024];
        file.write_at(0, &long).unwrap();
        assert_eq!(
            flushed_counts(&fs, &dev),
            (115 - 3, 61),
            "three data blocks"
        );

        file.truncate(0).expect("truncate to zero");
        assert_eq!(file.metadata().size, 0);
        assert_eq!(read_all(&*file, 16).len(), 0, "an empty file reads empty");
        assert_eq!(flushed_counts(&fs, &dev), (115, 61), "the blocks came back");

        // The inode survived - only the contents went - so the same name can
        // be written again without having to be created again.
        assert_eq!(file.write_at(0, b"fresh").unwrap(), 5);
        assert_eq!(read_all(&*file, 16), b"fresh");
    }

    #[test]
    fn set_times_stamps_the_access_and_modification_clocks() {
        let dev = Arc::new(format());
        let fs = mounted(dev.clone());
        let root = fs.root();
        let file = root.create("stamp", NodeKind::File, None).expect("create");
        let ctime_before = file.ctime();
        file.set_times(111, 222).expect("set_times");
        assert_eq!(file.atime(), 111, "st_atime took the caller's value");
        assert_eq!(file.mtime(), 222, "st_mtime took the caller's value");
        // ctime tracks the metadata change, not either word the caller set -
        // which is what makes `ls -lc` show the touch, not the file's age.
        assert_ne!(file.ctime(), ctime_before, "ctime moved with the change");
        assert_ne!(file.ctime(), 111);
        assert_ne!(file.ctime(), 222);
    }

    #[test]
    fn relatime_moves_atime_only_when_something_has_happened() {
        // Linux's default mount is `relatime`, and the comparison is `<=`: the
        // access time moves when it is **not newer** than mtime or ctime, or
        // when it is a day old. Measured on a current host
        // (`docs/notes/probes/probe_atime.c`): a freshly created file - three equal
        // clocks - *does* move its atime on the first read.
        //
        // The rule is not decoration: the access time lives in the inode, so a
        // read that always updates it is a read that always writes to the
        // device, which is the read path §10.5 exists to make faster. The vfs's
        // read door calls this; a read on the inode alone does not.
        let dev = Arc::new(format());
        let fs = mounted(dev.clone());
        let root = fs.root();
        let file = root
            .create("watched", NodeKind::File, None)
            .expect("create");
        // On a real clock the three are equal at creation; the host's test
        // clock advances per call, so the rule is asserted as "nothing newer",
        // which is what relatime compares.
        let born = file.atime();
        assert!(born <= file.mtime());
        assert!(born <= file.ctime());

        // First read of a fresh file: equal clocks are "not newer", so it moves.
        file.touch_atime(born + 10).unwrap();
        assert_eq!(file.atime(), born + 10, "a fresh file's first read moves");
        let first = file.atime();

        // A second read with nothing changed since: no move, which is what keeps
        // this off the device.
        file.touch_atime(first + 10).unwrap();
        assert_eq!(file.atime(), first, "nothing changed, so nothing moved");

        // A write re-opens the gap - it moves mtime and ctime - and the next
        // read answers it because the atime is no longer newer than either.
        //
        // The stamp that read is handed is built from the clocks the write
        // itself left behind, and the atime is first put back behind them. Both
        // halves are load-bearing, and they are here because this test used to
        // be order-dependent: the host has no real clock, so `inode::now()` is a
        // counter that starts at a fixed value (`src/vfs/ext4/inode.rs`), and a
        // stamp like `first + 20` - derived from a number this test invented -
        // outran every mtime a write could produce here, which meant the rule's
        // `atime <= mtime` clause never fired. The test passed in the full suite
        // only because ~700 neighbours had advanced that counter first, and
        // failed on its own every time; the same shape as the `rand` and devpts
        // flakes in AGENTS.md §5. Asking the write for its own clock makes the
        // claim true at any position in the run.
        file.write_at(0, b"payload").unwrap();
        let written = file.mtime().max(file.ctime());
        assert!(written >= born, "the write moved the metadata clocks");
        file.set_times(born, written).unwrap();
        file.touch_atime(written + 1).unwrap();
        assert_eq!(
            file.atime(),
            written + 1,
            "a read after a write moves the clock again"
        );

        // A future atime is not newer than nothing: relatime leaves it alone,
        // where the ramfs/tmpfs driver (strictatime) pulls it back.
        file.set_times(first + 3600, first).unwrap();
        let future = file.atime();
        file.touch_atime(future - 1).unwrap();
        assert_eq!(file.atime(), future, "a future atime stands");

        // And a day-old one moves even when mtime/ctime are older still.
        file.set_times(first, first).unwrap();
        let old = file.atime();
        file.touch_atime(old + 86_401).unwrap();
        assert!(file.atime() > old, "a day-old atime moves");
    }

    #[test]
    fn truncating_a_prefix_keeps_the_prefix_and_drops_the_rest() {
        let dev = Arc::new(format());
        let fs = mounted(dev.clone());
        let root = fs.root();
        let file = root.create("cut", NodeKind::File, None).expect("create");
        file.write_at(0, &vec![b'a'; 2500]).unwrap();
        file.write_at(2500, b"tail that goes away").unwrap();

        file.truncate(2500).expect("truncate the tail off");
        assert_eq!(file.metadata().size, 2500);
        let bytes = read_all(&*file, 4096);
        assert_eq!(bytes.len(), 2500);
        assert!(bytes.iter().all(|&b| b == b'a'), "the prefix is intact");
        // The tail's blocks went back to the bitmaps, and the prefix's were
        // reallocated: the file still occupies what it holds, no more.
        assert_eq!(flushed_counts(&fs, &dev), (115 - 3, 61));
    }

    #[test]
    fn truncating_upward_grows_a_hole_that_reads_as_zeros() {
        let fs = mounted(Arc::new(format()));
        let root = fs.root();
        let file = root.create("grow", NodeKind::File, None).expect("create");
        file.write_at(0, b"head").unwrap();
        file.truncate(4096).expect("grow");

        assert_eq!(file.metadata().size, 4096);
        let bytes = read_all(&*file, 8192);
        assert_eq!(bytes.len(), 4096);
        assert_eq!(&bytes[..4], b"head");
        assert!(
            bytes[4..].iter().all(|&b| b == 0),
            "the new space is a hole"
        );
    }

    #[test]
    fn truncate_refuses_what_is_not_a_file() {
        let fs = mounted(Arc::new(format()));
        let root = fs.root();
        let dir = root.create("d", NodeKind::Dir, None).expect("create dir");
        assert_eq!(dir.truncate(0).err(), Some(VfsError::IsDir));
        assert_eq!(root.truncate(0).err(), Some(VfsError::IsDir));
    }

    #[test]
    fn a_symlink_puts_its_target_where_it_fits_and_reads_it_back() {
        let dev = Arc::new(format());
        assert_eq!(free_counts(&dev), (115, 62));
        let fs = mounted(dev.clone());
        let root = fs.root();

        // A target that fits the inode's block-pointer area lives there, and
        // costs nothing but the inode - which is the format's fast link, and
        // what `libfoo.so.1 -> libfoo.so.1.2.0` is in every package ever built.
        let fast = root.symlink("short", "/bin/busybox").expect("fast link");
        assert_eq!(fast.metadata().kind, NodeKind::Symlink);
        assert_eq!(fast.readlink().unwrap(), "/bin/busybox");
        assert_eq!(fast.metadata().size, 12);
        assert_eq!(
            flushed_counts(&fs, &dev),
            (115, 61),
            "an inode, but no data block"
        );

        // One that does not fit gets a block, and reads back identically - the
        // choice is invisible from outside, which is the point.
        let long = "/usr/libexec/some/very/long/path/that/does/not/fit/anywhere/busybox";
        assert!(long.len() > 60, "the long case has to be long");
        let slow = root.symlink("long", long).expect("slow link");
        assert_eq!(slow.readlink().unwrap(), long);
        assert_eq!(slow.metadata().size, long.len() as u64);
        assert_eq!(
            flushed_counts(&fs, &dev),
            (114, 60),
            "and one block for the target"
        );

        // The name is taken; the target does not have to exist.
        assert_eq!(
            root.symlink("short", "/elsewhere").err(),
            Some(VfsError::Exists)
        );

        // A cold mount is the only witness that this reached the disk.
        drop(fast);
        drop(slow);
        drop(root);
        // The cache is write-back: a cold mount can only see what a flush
        // has pushed out, which is the durability point `fsync` gives a
        // program.
        fs.flush_all();
        drop(fs);
        let fs2 = mounted(dev);
        let root2 = fs2.root();
        assert_eq!(
            root2.lookup("short").unwrap().readlink().unwrap(),
            "/bin/busybox"
        );
        assert_eq!(root2.lookup("long").unwrap().readlink().unwrap(), long);

        // And a link is not a file: writing through one, or resizing it, would
        // rewrite where it points.
        let link = root2.lookup("long").unwrap();
        assert_eq!(link.write_at(0, b"x").err(), Some(VfsError::Invalid));
        assert_eq!(link.truncate(0).err(), Some(VfsError::Invalid));
        assert_eq!(
            link.read_at(0, &mut [0u8; 4]).err(),
            Some(VfsError::Invalid)
        );
    }

    /// The hidden inode one record's first attribute names.
    fn hidden_inode_of(fs: &Ext4Fs, ino: u32) -> u32 {
        let record = fs.core.inode_record(ino).expect("the inode's record");
        mpos_ext4::xattr::Attributes::from_record(&record)
            .entries
            .into_iter()
            .find_map(|a| a.inode)
            .expect("an inode-backed attribute")
    }

    #[test]
    fn an_identical_value_is_shared_by_one_hidden_inode() {
        use crate::vfs::xattr::XattrOps;
        let dev = Arc::new(format_ext4());
        ext4_feature(&dev, 1024 + 96, mpos_ext4::superblock::INCOMPAT_EA_INODE);
        let fs = mounted(dev.clone());
        let root = fs.root();
        root.create("a", NodeKind::File, None).expect("create a");
        root.create("b", NodeKind::File, None).expect("create b");
        let a = root.lookup("a").expect("a");
        let b = root.lookup("b").expect("b");
        let a_ino = u32::try_from(a.metadata().ino).expect("a's inode number");
        let b_ino = u32::try_from(b.metadata().ino).expect("b's inode number");
        let big = alloc::vec![0x5au8; 2000];
        a.xattr_store()
            .expect("a has a store")
            .set("user.big", &big, 0)
            .expect("a's value");
        let ea = hidden_inode_of(&fs, a_ino);
        b.xattr_store()
            .expect("b has a store")
            .set("user.big", &big, 0)
            .expect("b's value");
        assert_eq!(
            hidden_inode_of(&fs, b_ino),
            ea,
            "an identical value shares the hidden inode it already lives in"
        );
        let record = fs.core.inode_record(ea).expect("the hidden inode");
        assert_eq!(
            mpos_ext4::xattr::inode_ref(&record),
            2,
            "the shared inode carries a reference from each entry"
        );
        assert_eq!(
            b.xattr_store()
                .unwrap()
                .get("user.big", None)
                .expect("b reads it"),
            2000
        );
        // Both parents are charged the hidden inode's data sectors, as e2fsck
        // counts a shared inode per referring parent (§3.52d).
        assert_eq!(
            InodeData::parse(&fs.core.inode_record(a_ino).unwrap()).blocks,
            InodeData::parse(&fs.core.inode_record(b_ino).unwrap()).blocks,
        );
        // One reference goes with a's entry; b's value stays whole.
        a.xattr_store()
            .unwrap()
            .remove("user.big")
            .expect("remove a's");
        let record = fs.core.inode_record(ea).expect("still alive");
        assert_eq!(
            mpos_ext4::xattr::inode_ref(&record),
            1,
            "one reference went with a's entry"
        );
        let mut buf = alloc::vec![0u8; 2000];
        assert_eq!(
            b.xattr_store()
                .unwrap()
                .get("user.big", Some(&mut buf))
                .expect("b still reads"),
            2000
        );
        assert_eq!(buf, big);
        // The last reference frees it.
        b.xattr_store()
            .unwrap()
            .remove("user.big")
            .expect("remove b's");
        let record = fs
            .core
            .inode_record(ea)
            .expect("the slot still has a record");
        let freed = InodeData::parse(&record);
        assert_eq!(
            (freed.size, freed.links, freed.blocks),
            (0, 0, 0),
            "the last reference freed it"
        );
        fs.flush_all();
    }

    #[test]
    fn a_value_no_block_holds_lives_in_a_hidden_inode_and_moves_back() {
        use crate::vfs::xattr::XattrOps;
        let dev = Arc::new(format_ext4());
        ext4_feature(&dev, 1024 + 96, mpos_ext4::superblock::INCOMPAT_EA_INODE);
        let fs = mounted(dev.clone());
        let file = {
            let root = fs.root();
            root.create("huge", NodeKind::File, None).expect("create")
        };
        let store = file.xattr_store().expect("a 256-byte inode keeps a store");
        let ino = file.number() as u32;

        // 2000 bytes are two 1 KiB blocks: no block can hold them beside the
        // entry, so the value gets an inode of its own and the parent's record
        // carries only the reference.
        let big = vec![0x5au8; 2000];
        assert_eq!(store.set("user.huge", &big, 0), Ok(()));
        let data = InodeData::parse(&fs.core.inode_record(ino).expect("the record"));
        assert_eq!(data.file_acl, 0, "an all-inode set names no block");
        assert_eq!(
            data.blocks, 4,
            "the parent is charged the hidden inode's data sectors"
        );
        let attrs = mpos_ext4::xattr::Attributes::from_record(
            &fs.core.inode_record(ino).expect("the record"),
        );
        let ea = attrs.entries[0].inode.expect("an inode-backed entry");
        let hidden = fs.core.read_inode(ea);
        assert_ne!(
            hidden.flags & crate::vfs::FS_EA_INODE_FL,
            0,
            "the attribute flag"
        );
        assert_eq!(hidden.size, 2000);
        assert_eq!(hidden.blocks, 4);
        assert_eq!(
            le32(&fs.core.inode_record(ea).expect("the hidden record"), 8),
            csum::ea_inode_hash(fs.core.sb.csum_seed, &big),
            "the value's CRC is the hidden inode's atime"
        );

        // Setting the same value again is a no-op the lazy namespace can still
        // tell: the entry's bytes are read only when a set is about to replace
        // them, so the hidden inode and the parent's charge stay put. A set
        // that mistook the entry for empty would move the value through a fresh
        // inode and leave the old one to be freed.
        assert_eq!(store.set("user.huge", &big, 0), Ok(()));
        let again = InodeData::parse(&fs.core.inode_record(ino).expect("the record"));
        assert_eq!(again.blocks, 4, "an identical set moves nothing");
        let still = mpos_ext4::xattr::Attributes::from_record(
            &fs.core.inode_record(ino).expect("the record"),
        );
        assert_eq!(still.entries[0].inode, Some(ea), "the same hidden inode");

        // A different value of the same length is a real replacement: it gets a
        // hidden inode of its own and the one it replaced is released.
        let changed = vec![0x6du8; 2000];
        assert_eq!(store.set("user.huge", &changed, 0), Ok(()));
        let replaced = mpos_ext4::xattr::Attributes::from_record(
            &fs.core.inode_record(ino).expect("the record"),
        );
        let new_ea = replaced.entries[0].inode.expect("an inode-backed entry");
        assert_ne!(new_ea, ea, "the replacement lives somewhere else");
        let old = fs.core.read_inode(ea);
        assert_eq!(
            (old.size, old.links, old.blocks),
            (0, 0, 0),
            "the inode the replacement left behind is free"
        );
        let mut changed_back = vec![0u8; 2000];
        assert_eq!(store.get("user.huge", Some(&mut changed_back)), Ok(2000));
        assert_eq!(changed_back, changed);

        // A third attribute no single block's spare room could hold joins the
        // parent's record; the set now needs both an external block and a
        // hidden inode, and the blocks count carries both charges.
        let mid = vec![0x3cu8; 300];
        assert_eq!(store.set("user.mid", &mid, 0), Ok(()));
        let data = InodeData::parse(&fs.core.inode_record(ino).expect("the record"));
        assert_ne!(data.file_acl, 0, "the inline value needs a block");
        assert_eq!(data.blocks, 6, "the block plus the hidden inode's sectors");

        // Both layouts together answer the protocol, byte for byte.
        assert_eq!(store.get("user.huge", None), Ok(2000));
        let mut back = vec![0u8; 2000];
        assert_eq!(store.get("user.huge", Some(&mut back)), Ok(2000));
        assert_eq!(back, changed);
        assert_eq!(store.get("user.mid", None), Ok(300));

        fs.flush_all();
        drop(store);
        drop(file);
        drop(fs);

        // A fresh mount reads a value out of a hidden inode and one out of the
        // block: a reader that did not follow e_value_inum would answer short.
        let fs2 = mounted(dev.clone());
        let file2 = fs2.root().lookup("huge").expect("the file survived");
        let store2 = file2.xattr_store().expect("the store survived");
        let mut back = vec![0u8; 2000];
        assert_eq!(store2.get("user.huge", Some(&mut back)), Ok(2000));
        assert_eq!(back, changed);
        let mut mid_back = vec![0u8; 300];
        assert_eq!(store2.get("user.mid", Some(&mut mid_back)), Ok(300));
        assert_eq!(mid_back, mid);

        // Shrinking the value stops it needing an inode: the hidden inode is
        // released and its sectors leave the parent's count, while the block
        // that the medium value still needs stays.
        assert_eq!(store2.set("user.huge", b"tiny", 0), Ok(()));
        let data = InodeData::parse(
            &fs2.core
                .inode_record(file2.number() as u32)
                .expect("record"),
        );
        assert_ne!(data.file_acl, 0, "the medium value still needs its block");
        assert_eq!(data.blocks, 2, "only the block's sectors are charged");
        let gone = fs2.core.read_inode(ea);
        assert_eq!(
            (gone.size, gone.links, gone.blocks),
            (0, 0, 0),
            "the hidden inode was released"
        );
        assert_eq!(store2.get("user.huge", None), Ok(4));

        // Removing the medium value lets the small one fit the inode again:
        // the block is freed and the pointer cleared.
        assert_eq!(store2.remove("user.mid"), Ok(()));
        let data = InodeData::parse(
            &fs2.core
                .inode_record(file2.number() as u32)
                .expect("record"),
        );
        assert_eq!(data.file_acl, 0);
        assert_eq!(data.blocks, 0);
        fs2.flush_all();
        drop(store2);
        drop(file2);
        drop(fs2);

        let fs3 = mounted(dev);
        let file3 = fs3.root().lookup("huge").expect("the file survived");
        let store3 = file3.xattr_store().expect("the store survived");
        let mut tail = [0u8; 4];
        assert_eq!(store3.get("user.huge", Some(&mut tail)), Ok(4));
        assert_eq!(&tail, b"tiny");
        assert_eq!(store3.remove("user.huge"), Ok(()));
        assert_eq!(store3.list(None), Ok(0));
    }

    /// A crash at **any** device write of a two-block store leaves an
    /// attribute a reader can still open: the old value or the new one, never
    /// an entry naming storage that did not land.
    ///
    /// The counterfactual is the order without the barriers: both blocks are
    /// dirty in one write-back batch, the batch goes out in cache-slot scan
    /// order, and a crash can leave the record edited while the block it names
    /// is still in the cache - a read then fails. §3.54 records that reading;
    /// this test is the pin and item 379 is the barrier the store now says.
    #[test]
    fn a_crash_never_leaves_a_record_naming_storage_that_did_not_land() {
        use crate::vfs::xattr::XattrOps;
        use core::sync::atomic::Ordering;

        // A durable baseline: the file exists and holds a small in-inode
        // attribute, and that state is on the medium before the crash run.
        fn baseline(new_is_hidden: bool) -> Arc<MemDev> {
            let dev = Arc::new(format_ext4());
            if new_is_hidden {
                ext4_feature(&dev, 1024 + 96, mpos_ext4::superblock::INCOMPAT_EA_INODE);
            }
            let fs = mounted(dev.clone());
            let file = { fs.root().create("f", NodeKind::File, None).expect("create") };
            let store = file.xattr_store().expect("a store");
            assert_eq!(store.set("user.small", b"old", 0), Ok(()));
            fs.flush_all();
            dev
        }

        // What a fresh mount of the frozen bytes reads, or the error that says
        // the crash left a state no reader can interpret.
        fn durable(dev: &Arc<MemDev>) -> Result<Vec<u8>, crate::vfs::xattr::Error> {
            let fs = mounted(dev.clone());
            let file = fs.root().lookup("f").expect("the file survived the crash");
            let store = file.xattr_store().expect("a store");
            let mut buf = vec![0u8; 2000];
            let n = store.get("user.small", Some(&mut buf))?;
            buf.truncate(n);
            Ok(buf)
        }

        // A clean set of the new value, with its device-write count.
        fn clean_writes(new_is_hidden: bool, new: &[u8]) -> (usize, Vec<u8>) {
            let dev = baseline(new_is_hidden);
            let crash = Arc::new(CrashingDev {
                inner: dev.clone(),
                writes: AtomicUsize::new(0),
                crash_after: usize::MAX,
            });
            let fs = mounted(crash.clone());
            let file = fs.root().lookup("f").expect("the file");
            let store = file.xattr_store().expect("a store");
            assert_eq!(store.set("user.small", new, 0), Ok(()));
            // The machine keeps running until the next write-back pass, and
            // that is where a store with no barrier leaves its two blocks: a
            // batch written in scan order, not edit order.
            fs.flush_all();
            (crash.writes.load(Ordering::SeqCst), new.to_vec())
        }

        // Crash after each write of the operation, remount, and read.
        fn sweep(new_is_hidden: bool) {
            let new = if new_is_hidden {
                vec![0x5au8; 2000]
            } else {
                vec![0x5au8; 300]
            };
            let (count, new) = clean_writes(new_is_hidden, &new);
            assert!(count >= 2, "a two-block store writes more than one block");
            for crash_after in crash_points(count) {
                let dev = baseline(new_is_hidden);
                let crash = Arc::new(CrashingDev {
                    inner: dev.clone(),
                    writes: AtomicUsize::new(0),
                    crash_after,
                });
                {
                    let fs = mounted(crash.clone());
                    let file = fs.root().lookup("f").expect("the file");
                    let store = file.xattr_store().expect("a store");
                    assert_eq!(store.set("user.small", &new, 0), Ok(()));
                    // The next write-back pass runs before the power loss, as
                    // it would on a machine that stays up for a while; then
                    // the cache and the device are abandoned where they stood.
                    fs.flush_all();
                }
                let got = durable(&dev).unwrap_or_else(|e| {
                    panic!(
                        "crash after {crash_after} of {count} writes left the attribute unreadable: {e:?}"
                    )
                });
                assert!(
                    got == b"old" || got == new,
                    "crash after {crash_after} of {count} writes read {:?}",
                    got
                );
            }
        }

        sweep(false);
        sweep(true);
    }

    /// `fsync` puts the bytes on the **medium**, not just on the transport: a
    /// device that caches writes holds them until it is told to flush, and a
    /// power loss drops that cache. The counterfactual is the door without
    /// `Core::barrier` - it returns success and the remount has no file.
    #[test]
    fn fsync_makes_the_write_back_reach_the_medium() {
        let medium = Arc::new(format_ext4());
        let cached = Arc::new(CachedDev::new(medium.clone()));
        let fs = mounted(cached.clone());
        let file = {
            fs.root()
                .create("sync", NodeKind::File, None)
                .expect("create")
        };
        let body: Vec<u8> = (0..3000).map(|i| (i % 251) as u8).collect();
        assert_eq!(file.write_at(0, &body).expect("write"), body.len());
        file.sync().expect("fsync");

        // Power loss: the mounted cache is abandoned, and the write-back
        // buffer with it. Only what `flush()` applied to the medium survives.
        drop(file);
        drop(fs);

        let remount = mounted(medium.clone());
        let again = remount
            .root()
            .lookup("sync")
            .expect("the name is on the medium");
        let mut got = vec![0u8; body.len()];
        assert_eq!(again.read_at(0, &mut got).expect("read"), body.len());
        assert_eq!(got, body, "fsync's bytes are on the medium");
        // And the door asked: the only way the buffer reached the medium.
        assert!(
            cached.flushes.load(Ordering::SeqCst) >= 1,
            "fsync asked the device to flush its cache"
        );
    }

    #[test]
    fn a_user_attribute_survives_a_set_get_list_remove_and_remount() {
        use crate::vfs::xattr::XattrOps;
        let dev = Arc::new(format_ext4());
        let fs = mounted(dev.clone());
        let file = {
            let root = fs.root();
            root.create("attr", NodeKind::File, None).expect("create")
        };
        let store = file.xattr_store().expect("a 256-byte inode keeps a store");
        // The protocol the generic layer measured: a size probe touches no
        // buffer, a short buffer is ERANGE, and a set round-trips.
        assert_eq!(
            store.get("user.test", None),
            Err(crate::vfs::xattr::Error::NoData)
        );
        assert_eq!(store.set("user.test", b"hello", 0), Ok(()));
        assert_eq!(store.get("user.test", None), Ok(5));
        let mut buf = [0u8; 8];
        assert_eq!(store.get("user.test", Some(&mut buf)), Ok(5));
        assert_eq!(&buf[..5], b"hello");
        let mut small = [0u8; 2];
        assert_eq!(
            store.get("user.test", Some(&mut small)),
            Err(crate::vfs::xattr::Error::Range)
        );
        assert_eq!(store.list(None), Ok("user.test".len() + 1));
        // CREATE on an existing name and REPLACE on a missing one keep the
        // same rules a memory store answers.
        assert_eq!(
            store.set("user.test", b"x", crate::vfs::xattr::XATTR_CREATE),
            Err(crate::vfs::xattr::Error::Exists)
        );
        assert_eq!(
            store.set("user.other", b"x", crate::vfs::xattr::XATTR_REPLACE),
            Err(crate::vfs::xattr::Error::NoData)
        );

        fs.flush_all();
        drop(store);
        drop(file);
        drop(fs);

        // A fresh mount reads the bytes off the disk: a store that only kept
        // them in memory would answer ENODATA here.
        let fs2 = mounted(dev);
        let file2 = fs2.root().lookup("attr").expect("the file survived");
        let store2 = file2.xattr_store().expect("the store survived");
        let mut back = [0u8; 8];
        assert_eq!(store2.get("user.test", Some(&mut back)), Ok(5));
        assert_eq!(&back[..5], b"hello");
        assert_eq!(store2.remove("user.test"), Ok(()));
        assert_eq!(
            store2.get("user.test", None),
            Err(crate::vfs::xattr::Error::NoData)
        );
    }

    #[test]
    fn an_attribute_too_large_for_the_inode_moves_to_a_block_and_survives_remount() {
        use crate::vfs::xattr::XattrOps;
        let dev = Arc::new(format_ext4());
        let fs = mounted(dev.clone());
        let file = {
            let root = fs.root();
            root.create("big", NodeKind::File, None).expect("create")
        };
        let store = file.xattr_store().expect("a 256-byte inode keeps a store");
        // 300 bytes cannot fit the 96-byte extra area with its entry, so the
        // driver allocates an external block named by i_file_acl.
        let big = vec![0x7eu8; 300];
        assert_eq!(store.set("user.big", &big, 0), Ok(()));
        let ino = file.number() as u32;
        let data = InodeData::parse(&fs.core.inode_record(ino).expect("the record"));
        assert_ne!(data.file_acl, 0, "an external block was allocated");

        // The protocol answers over the union, byte for byte.
        assert_eq!(store.get("user.big", None), Ok(300));
        let mut back = vec![0u8; 300];
        assert_eq!(store.get("user.big", Some(&mut back)), Ok(300));
        assert_eq!(back, big);
        // A second, small attribute joins the same block.
        assert_eq!(store.set("user.small", b"ok", 0), Ok(()));
        assert_eq!(
            store.list(None),
            Ok("user.big".len() + 1 + "user.small".len() + 1)
        );

        // Shrink `big` so the whole set fits the inode again: the block must be
        // freed and the pointer cleared, or the space leaks (and e2fsck would
        // find a block claimed by an inode that no longer names it).
        assert_eq!(store.set("user.big", b"tiny", 0), Ok(()));
        let data2 = InodeData::parse(&fs.core.inode_record(ino).expect("the record"));
        assert_eq!(
            data2.file_acl, 0,
            "the block was freed when it fit the inode"
        );
        assert_eq!(store.get("user.big", None), Ok(4));

        fs.flush_all();
        drop(store);
        drop(file);
        drop(fs);

        // A fresh mount reads both values off the disk; an in-memory-only
        // store would answer ENODATA here.
        let fs2 = mounted(dev);
        let file2 = fs2.root().lookup("big").expect("the file survived");
        let store2 = file2.xattr_store().expect("the store survived");
        let mut tail = [0u8; 4];
        assert_eq!(store2.get("user.big", Some(&mut tail)), Ok(4));
        assert_eq!(&tail, b"tiny");
        assert_eq!(store2.get("user.small", None), Ok(2));
        assert_eq!(store2.remove("user.big"), Ok(()));
        assert_eq!(store2.remove("user.small"), Ok(()));
        assert_eq!(store2.list(None), Ok(0));
    }

    /// The measure behind §3.52e: `h_blocks` is a count of one. A set that
    /// does not fit one block is answered `ENOSPC` - that is exactly what
    /// Linux and libext2fs do when the volume carries no `ea_inode` (measured:
    /// `EXT2_ET_EA_NO_SPACE`, and `e2fsck` rejects a block whose `h_blocks` is
    /// 2), so no chain is written and the refused set leaves the stored one
    /// alone.
    #[test]
    fn a_set_no_single_block_holds_is_refused_rather_than_chained() {
        use crate::vfs::xattr::{Error, XattrOps};
        let dev = Arc::new(format_ext4());
        let fs = mounted(dev.clone());
        let file = {
            let root = fs.root();
            root.create("fill", NodeKind::File, None).expect("create")
        };
        let store = file.xattr_store().expect("a 256-byte inode keeps a store");
        let value = vec![0x5au8; 300];
        for name in ["user.a", "user.b", "user.c"] {
            assert_eq!(store.set(name, &value, 0), Ok(()), "{name}");
        }
        let ino = file.number() as u32;
        let data = InodeData::parse(&fs.core.inode_record(ino).expect("the record"));
        let block = fs
            .core
            .xattr_block(u64::from(data.file_acl))
            .expect("the block");
        assert_eq!(le32(&block, 8), 1, "h_blocks is the number of blocks: one");

        // A fourth 300-byte value fits neither the block's left-over space nor
        // the inode, and this fixture does not advertise `ea_inode`.
        assert_eq!(store.set("user.d", &value, 0), Err(Error::NoSpace));
        assert_eq!(
            store.get("user.a", None),
            Ok(300),
            "the refusal changed nothing"
        );
        assert_eq!(store.get("user.d", None), Err(Error::NoData));
        assert_eq!(store.list(None), Ok(3 * ("user.a".len() + 1)));
        assert_eq!(
            le32(
                &fs.core
                    .xattr_block(u64::from(
                        InodeData::parse(&fs.core.inode_record(ino).expect("the record")).file_acl
                    ))
                    .expect("the block"),
                8
            ),
            1,
            "a refused set did not grow a second block"
        );
    }

    #[test]
    fn a_device_node_keeps_its_number_in_both_encodings() {
        // The measured rows from a real mke2fs image (crates/ext4's
        // `device_tests` pin the words): a pair under 256 uses the old form;
        // a wide minor or major uses the full 32-bit word. The point here is
        // the whole door: create through the VFS, read back through `rdev`,
        // remount, and read it again from the disk rather than the cache.
        let dev = Arc::new(format());
        let fs = mounted(dev.clone());
        {
            let root = fs.root();
            root.create("null", NodeKind::CharDev, Some((1, 3)))
                .expect("an old-encoded character node");
            root.create("pts300", NodeKind::CharDev, Some((136, 300)))
                .expect("a new-encoded character node");
            root.create("sda1", NodeKind::BlockDev, Some((8, 1)))
                .expect("an old-encoded block node");
            root.create("wide", NodeKind::BlockDev, Some((4095, 1_048_575)))
                .expect("a new-encoded block node");

            for (name, pair, kind) in [
                ("null", (1, 3), NodeKind::CharDev),
                ("pts300", (136, 300), NodeKind::CharDev),
                ("sda1", (8, 1), NodeKind::BlockDev),
                ("wide", (4095, 1_048_575), NodeKind::BlockDev),
            ] {
                let node = root.lookup(name).expect("the node is on the disk");
                assert_eq!(node.rdev(), Some(pair), "{name} carries its number");
                assert_eq!(node.metadata().kind, kind, "{name} keeps its kind");
            }
        }
        fs.flush_all();

        // A fresh mount reads the number from the inode's block-pointer area,
        // so a driver that stored it only in memory would answer `None` here.
        let fs2 = mounted(dev);
        let root = fs2.root();
        let pts = root.lookup("pts300").expect("the node survived a remount");
        assert_eq!(pts.rdev(), Some((136, 300)));
        assert_eq!(pts.metadata().kind, NodeKind::CharDev);
        let wide = root.lookup("wide").expect("the block node survived");
        assert_eq!(wide.rdev(), Some((4095, 1_048_575)));
        assert_eq!(wide.metadata().kind, NodeKind::BlockDev);
    }

    #[test]
    fn unlinking_a_symlink_gives_back_only_what_it_took() {
        let dev = Arc::new(format());
        assert_eq!(free_counts(&dev), (115, 62));
        let fs = mounted(dev.clone());
        let root = fs.root();

        // A fast link's "block pointers" are the text of its target. Freeing
        // them as if they were block numbers takes blocks out of whatever else
        // is on the filesystem - or, when the text is not a plausible number,
        // walks off the group table and panics. `/bin/busybox` reads as one.
        root.symlink("fast", "/bin/busybox").expect("fast link");
        assert_eq!(
            flushed_counts(&fs, &dev),
            (115, 61),
            "an inode, and nothing else"
        );
        root.unlink("fast").expect("unlink the fast link");
        assert_eq!(
            flushed_counts(&fs, &dev),
            (115, 62),
            "the inode came back and no block was ever touched"
        );

        // The same for a link whose target needed a block: that block *is* its
        // own, and does come back.
        let long = "/usr/libexec/some/very/long/path/that/does/not/fit/in/an/inode/busybox";
        root.symlink("slow", long).expect("slow link");
        assert_eq!(
            flushed_counts(&fs, &dev),
            (114, 61),
            "the block and the inode"
        );
        root.unlink("slow").expect("unlink the slow link");
        assert_eq!(flushed_counts(&fs, &dev), (115, 62), "both came back");
    }

    #[test]
    fn rmdir_takes_an_empty_directory_and_puts_the_books_back() {
        let dev = Arc::new(format());
        assert_eq!(free_counts(&dev), (115, 62));
        let fs = mounted(dev.clone());
        let root = fs.root();
        let root_links = fs.core.read_inode(ROOT_INO).links;

        let dir = root.create("d", NodeKind::Dir, None).expect("create dir");
        // A new subdirectory is a name in its parent *and* a `..` pointing
        // back at it, so the parent gains a link as well as the child.
        assert_eq!(fs.core.read_inode(ROOT_INO).links, root_links + 1);
        assert_eq!(
            flushed_counts(&fs, &dev),
            (114, 61),
            "one block and one inode"
        );

        // Not empty, and it must say so rather than take what is inside with
        // it: that is the whole difference between `rmdir` and a recursive
        // delete wearing the wrong name.
        let inner = dir
            .create("inner", NodeKind::File, None)
            .expect("create inner");
        inner.write_at(0, b"x").unwrap();
        assert_eq!(root.rmdir("d").err(), Some(VfsError::NotEmpty));
        assert!(root.lookup("d").is_ok(), "the directory is still there");

        // Emptying it is the caller's job, one name at a time.
        dir.unlink("inner").expect("unlink what was inside");
        root.rmdir("d").expect("rmdir the empty directory");
        assert_eq!(
            fs.core.read_inode(ROOT_INO).links,
            root_links,
            "the parent's link came back"
        );
        assert_eq!(
            flushed_counts(&fs, &dev),
            (115, 62),
            "and so did the child's block and inode"
        );

        // A file is not a directory, and a name that is not there is not one.
        root.create("f", NodeKind::File, None).expect("create file");
        assert_eq!(root.rmdir("f").err(), Some(VfsError::NotDir));
        assert_eq!(root.rmdir("gone").err(), Some(VfsError::NoEntry));
    }

    #[test]
    fn a_write_past_eof_leaves_zeros_in_the_gap() {
        let dev = Arc::new(format());
        let fs = mounted(dev);
        let root = fs.root();
        let file = root.create("sparse", NodeKind::File, None).expect("create");
        assert_eq!(file.write_at(5000, b"abc").unwrap(), 3);
        assert_eq!(file.metadata().size, 5003);

        let bytes = read_all(&*file, 5010);
        assert_eq!(bytes.len(), 5003);
        assert!(bytes[..5000].iter().all(|&b| b == 0), "the gap is zeros");
        assert_eq!(&bytes[5000..], b"abc");
    }

    #[test]
    fn creating_twice_is_exists_and_directories_get_dot_entries() {
        let dev = Arc::new(format());
        let fs = mounted(dev.clone());
        let root = fs.root();
        let dir = root.create("d", NodeKind::Dir, None).expect("create dir");
        assert_eq!(
            root.create("d", NodeKind::Dir, None).err(),
            Some(VfsError::Exists)
        );

        let inner = dir
            .create("f", NodeKind::File, None)
            .expect("create in dir");
        assert_eq!(inner.write_at(0, b"nested").unwrap(), 6);
        assert_eq!(dir.metadata().kind, NodeKind::Dir);
        // A directory's size is the byte length of its dirent blocks - what
        // Linux's own ext2 reports and `ls -l` prints. A fresh directory
        // holds "." and ".." in its one first block, so the size is the
        // block size. Zeroing it (as this test once asserted) made every
        // directory read as empty of content as a stat could suggest.
        assert_eq!(dir.metadata().size, fs.core.block_size() as u64);

        // "." and ".." resolve to the right inodes, through the real parser.
        assert_eq!(
            dir.lookup(".").expect(".").metadata().ino,
            dir.metadata().ino
        );
        assert_eq!(
            dir.lookup("..").expect("..").metadata().ino,
            root.metadata().ino
        );

        // The nested file is reachable from the root on a fresh mount, which
        // also proves the directory metadata hit the disk.
        drop(inner);
        drop(dir);
        drop(root);
        // The cache is write-back: a cold mount can only see what a flush
        // has pushed out, which is the durability point `fsync` gives a
        // program.
        fs.flush_all();
        drop(fs);
        let fs2 = mounted(dev);
        let found = fs2.root().lookup("d").unwrap().lookup("f").unwrap();
        let mut buf = [0u8; 6];
        assert_eq!(found.read_at(0, &mut buf).unwrap(), 6);
        assert_eq!(&buf, b"nested");
    }

    #[test]
    fn read_dir_walks_every_entry_including_the_dots() {
        let fs = mounted(Arc::new(format()));
        let root = fs.root();
        root.create("note", NodeKind::File, None)
            .expect("create file");
        root.create("docs", NodeKind::Dir, None)
            .expect("create dir");

        let listed = root.read_dir().expect("list the root");
        // "." and ".." come with the block, as POSIX readdir reports them.
        assert_eq!(listed.len(), 4, "got {listed:?}");
        assert!(listed.contains(&(String::from("."), NodeKind::Dir)));
        assert!(listed.contains(&(String::from(".."), NodeKind::Dir)));
        assert!(listed.contains(&(String::from("note"), NodeKind::File)));
        assert!(listed.contains(&(String::from("docs"), NodeKind::Dir)));

        // A file lists nothing.
        let file = root.lookup("note").unwrap();
        assert_eq!(file.read_dir().unwrap_err(), VfsError::NotDir);
    }

    /// A directory's position is the **record's offset**, not its ordinal:
    /// removing an entry the caller has already passed must not move the
    /// position of one it has not.
    ///
    /// The counterfactual is a listing that renumbers: with ordinals, dropping
    /// the first name moves every later name down one, and a reader resuming
    /// from the old ordinal skips the name that took its place - the measured
    /// `rm -rf` defect (`docs/notes/` §3.36, item 349). This pins the address,
    /// so a change back to a count reddens here without a guest boot.
    #[test]
    fn read_dir_positioned_cookies_are_record_offsets_that_survive_a_deletion() {
        let fs = mounted(Arc::new(format()));
        let root = fs.root();
        for name in ["alpha", "beta", "gamma"] {
            root.create(name, NodeKind::File, None)
                .expect("create file");
        }

        let positioned = root.read_dir_positioned().expect("positioned listing");
        let at = |listed: &[(u64, String, NodeKind)], want: &str| -> Option<u64> {
            listed
                .iter()
                .find(|(_, name, _)| name == want)
                .map(|(at, _, _)| *at)
        };
        // Linux's ext4 puts the first record at 0 and the second at 12 (both
        // short names); the rest advance by each record's own length, so the
        // claim that survives a different name is "strictly ascending from a
        // fixed start", not "the stride is 12".
        assert_eq!(at(&positioned, "."), Some(0));
        assert_eq!(at(&positioned, ".."), Some(12));
        let ascending = positioned.windows(2).all(|pair| pair[0].0 < pair[1].0);
        assert!(ascending, "positions must ascend: {positioned:?}");

        // Drop the first name and ask again: every survivor's position is a
        // fact about where its record lives, so it does not move even though
        // the listing is now one name shorter.
        let before: Vec<(u64, String)> = positioned
            .iter()
            .map(|(at, name, _)| (*at, name.clone()))
            .collect();
        root.unlink("alpha").expect("unlink alpha");
        let after = root
            .read_dir_positioned()
            .expect("listing after the unlink");
        let after_map: Vec<(u64, String)> = after
            .iter()
            .map(|(at, name, _)| (*at, name.clone()))
            .collect();
        assert_eq!(at(&after, "alpha"), None);
        for (at, name) in &after_map {
            if name == "alpha" {
                continue;
            }
            let was = before
                .iter()
                .find(|(_, was)| was == name)
                .map(|(at, _)| *at);
            assert_eq!(Some(*at), was, "position of {name} moved");
        }
        // And the plain listing is the projection the rest of the kernel reads.
        let plain = root.read_dir().expect("plain listing");
        assert_eq!(plain.len(), 4, "got {plain:?}");
        assert!(plain.contains(&(String::from("beta"), NodeKind::File)));
    }

    /// The image's own free counts **after** the cache has been pushed to it.
    /// The cache is write-back (§3.37), so a raw read of the device is only a
    /// question about the filesystem once a flush has happened - the same
    /// point `fsync` gives a program.
    fn flushed_counts(fs: &Ext4Fs, dev: &MemDev) -> (u32, u32) {
        fs.flush_all();
        free_counts(dev)
    }

    /// Whether the image's block bitmap still marks `block` used. The
    /// fixtures are one group with the descriptor at block 2, so the bitmap is
    /// its first word and the bit counts from the first data block.
    fn block_used(dev: &MemDev, block: u64) -> bool {
        crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            let bs = 1024usize;
            let bitmap = le32(&disk, bs * 2) as usize;
            let first = u64::from(le32(&disk, 1024 + 20));
            let bit = (block - first) as usize;
            disk[bitmap * bs + bit / 8] & (1 << (bit % 8)) != 0
        })
    }

    /// The image's own free counts, as the superblock reports them.
    fn free_counts(dev: &MemDev) -> (u32, u32) {
        crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            (le32(&disk, 1024 + 12), le32(&disk, 1024 + 16))
        })
    }

    #[test]
    fn unlink_gives_the_name_the_blocks_and_the_inode_back() {
        const LEN: usize = 20 * 1024; // 12 direct blocks + 8 through one indirect
        let dev = Arc::new(format());
        assert_eq!(free_counts(&dev), (115, 62));

        let fs = mounted(dev.clone());
        let root = fs.root();
        let out = root
            .create("out.bin", NodeKind::File, None)
            .expect("create");
        let bytes: Vec<u8> = (0..LEN).map(pattern).collect();
        assert_eq!(out.write_at(0, &bytes).unwrap(), LEN);
        assert_eq!(
            flushed_counts(&fs, &dev),
            (115 - 21, 61),
            "20 data, one indirect"
        );

        root.unlink("out.bin").expect("unlink");
        assert_eq!(
            flushed_counts(&fs, &dev),
            (115, 62),
            "every block and the inode went back to the bitmaps"
        );

        drop(out);
        drop(root);
        drop(fs);
        // A cold mount is the only witness that can tell the disk from the
        // cache of the mount that did the writing.
        let fs2 = mounted(dev);
        assert_eq!(
            fs2.root().lookup("out.bin").err(),
            Some(VfsError::NoEntry),
            "the name left the disk"
        );
    }

    #[test]
    fn a_removed_name_can_be_created_again() {
        let dev = Arc::new(format());
        let fs = mounted(dev);
        let root = fs.root();
        let file = root
            .create("scratch", NodeKind::File, None)
            .expect("create");
        assert_eq!(file.write_at(0, b"first").unwrap(), 5);
        root.unlink("scratch").expect("unlink");

        // What a second boot over the same image does: the create must not
        // answer Exists, and the inode it is handed must be a clean one.
        let again = root
            .create("scratch", NodeKind::File, None)
            .expect("create the same name again");
        assert_eq!(again.metadata().size, 0, "the reused inode starts empty");
        assert_eq!(read_all(&*again, 16), Vec::new());
    }

    #[test]
    fn unlink_refuses_directories_and_unknown_names() {
        let fs = mounted(Arc::new(format()));
        let root = fs.root();
        root.create("d", NodeKind::Dir, None).expect("create dir");
        assert_eq!(root.unlink("d").err(), Some(VfsError::IsDir));
        assert_eq!(root.unlink("nope").err(), Some(VfsError::NoEntry));

        // Neither refusal touched anything.
        root.lookup("d").expect("the directory is still there");
        assert!(
            root.read_dir()
                .expect("list the root")
                .contains(&(String::from("d"), NodeKind::Dir))
        );
    }

    #[test]
    fn directory_entry_removal_hands_the_space_to_the_entry_before() {
        let mut page = [0u8; 64];
        write_dirent(&mut page, 0, 2, 12, ".", FT_DIR);
        write_dirent(&mut page, 12, 2, 24, "..", FT_DIR);
        write_dirent(&mut page, 36, 7, 28, "gone", FT_REG);

        let mut found = None;
        assert!(dir_take(&mut page, "gone", &mut found));
        assert_eq!(found, Some(7));
        // ".." grew over the gap; "." never moved.
        assert_eq!(le16(&page, 16), 52);
        assert_eq!(le16(&page, 4), 12);
        let mut found = None;
        assert!(!dir_take(&mut page, "gone", &mut found), "it is gone");

        // The first entry of a block has nothing before it, so it becomes a
        // hole: the zero inode a walk skips and a later insert reuses.
        let mut found = None;
        assert!(dir_take(&mut page, ".", &mut found));
        assert_eq!(found, Some(2));
        assert_eq!(le32(&page, 0), 0);
        let mut seen = Vec::new();
        dir_walk(&page, |ino, _ft, name| {
            seen.push((ino, String::from_utf8(name.to_vec()).expect("utf8")));
            true
        });
        assert_eq!(seen, vec![(2u32, String::from(".."))]);
    }

    #[test]
    fn directory_entry_insertion_carves_slack_exactly() {
        // 64 bytes: "." (12) then ".." owning the rest (52). Entries insert
        // into live entries' slack, and each new entry's record spans what
        // is left, exactly as ext2 lays them out.
        let mut page = [0u8; 64];
        write_dirent(&mut page, 0, 2, dirent_len(1), ".", FT_DIR);
        write_dirent(
            &mut page,
            dirent_len(1),
            2,
            64 - dirent_len(1),
            "..",
            FT_DIR,
        );

        {
            let lim = page.len();
            assert!(dir_try_insert(&mut page, lim, "newly", 7, FT_REG));
        }
        assert_eq!(le32(&page, 24), 7, "inserted behind ..");
        assert_eq!(le16(&page, 28), 64 - 24, "its record owns the rest");
        assert_eq!(page[30], 5, "name_len");
        assert_eq!(le16(&page, 16), 12, ".. shrank to its real length");

        // A second one shrinks the first inserted entry instead.
        {
            let lim = page.len();
            assert!(dir_try_insert(&mut page, lim, "ab", 8, FT_REG));
        }
        assert_eq!(le32(&page, 40), 8);
        assert_eq!(le16(&page, 44), 24, "the new entry owns what remained");
        assert_eq!(le16(&page, 28), 16, "newly shrank to its real length");

        // Nothing left but "ab"'s 12-byte slack: a 20-byte entry cannot fit.
        {
            let lim = page.len();
            assert!(!dir_try_insert(&mut page, lim, "toolongname", 9, FT_REG));
        }
        // But a 12-byte one fits exactly, taking the whole remainder.
        {
            let lim = page.len();
            assert!(dir_try_insert(&mut page, lim, "cd", 9, FT_REG));
        }
        assert_eq!(le16(&page, 44), 12, "ab shrank to its real length");
        assert_eq!(le32(&page, 52), 9);
        assert_eq!(le16(&page, 56), 12, "cd owns what ab's record gave up");
    }

    /// apk's install, replayed in the order that broke it: a package lays
    /// every file down under a `.apk.<digest>` temp name and commits them
    /// one by one, and within a directory the `.so` symlink sorts before the
    /// real library it points at. So the symlink's rename runs while its
    /// target still lives under its own temp name - resolving the link would
    /// go looking for the target's real name and die with ENOENT, which is
    /// exactly what `apk add eza` showed: every regular file committed,
    /// every symlink failed. A rename must move the name un-followed.
    #[test]
    fn an_apk_style_symlink_commit_resolves() {
        let fs = mounted(Arc::new(format()));
        let vfs = alloc::sync::Arc::new(crate::vfs::mount::MountTable::new());
        vfs.mount_root(alloc::sync::Arc::new(fs));

        let root = vfs.resolve("/").expect("root");
        root.create("usr", NodeKind::Dir, None).expect("usr");
        let usr = root.lookup("usr").expect("usr");
        usr.create("lib", NodeKind::Dir, None).expect("lib");
        let lib = usr.lookup("lib").expect("lib");

        let tmpname = ".apk.0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let bodytmp = ".apk.1111111111111111111111111111111111111111111111111111111111111111";

        // Extract: the symlink first - dangling, because the library under
        // it has not been laid down yet - then the library's own temp file.
        lib.symlink(tmpname, "libllhttp.so.9.4.1")
            .expect("symlinkat the temp name");
        let body = lib
            .create(bodytmp, NodeKind::File, None)
            .expect("the real library's temp file");
        crate::vfs::File::new(body.clone())
            .write(&vec![0x42u8; 63088])
            .expect("write the library body");

        // Commit the symlink first, as the db order does. What renameat2
        // must do: look the old name up un-followed, read the link's own
        // target text, and lay the same link under the real name.
        let old = lib.lookup(tmpname).expect("the temp link is there");
        assert_eq!(old.metadata().kind, NodeKind::Symlink);
        assert_eq!(old.readlink().expect("readlink"), "libllhttp.so.9.4.1");
        lib.symlink("libllhttp.so.9.4", "libllhttp.so.9.4.1")
            .expect("rename lays the link under its real name");
        lib.unlink(tmpname).expect("the temp name goes");

        // Commit the library itself.
        lib.link("libllhttp.so.9.4.1", &body)
            .expect("rename the body");
        lib.unlink(bodytmp).expect("the body's temp name goes");

        // The end state apk expects: the library body, plus a link chain
        // that resolves to it.
        let lib9 = lib.lookup("libllhttp.so.9.4").expect("the .so.9.4 link");
        assert_eq!(lib9.metadata().kind, NodeKind::Symlink);
        assert_eq!(lib9.readlink().expect("readlink"), "libllhttp.so.9.4.1");
        let real = lib.lookup("libllhttp.so.9.4.1").expect("the library");
        assert_eq!(real.metadata().kind, NodeKind::File);
        assert_eq!(real.metadata().size, 63088);
    }

    // ---- the directory hash tree ----

    #[test]
    fn dx_hash_matches_the_reference_implementation() {
        // Goldens from e2fsprogs 1.47.4's debugfs `dx_hash`, half_md4 salted
        // with this seed - the one /usr/lib of the real image carries. The
        // third name is full of bytes above 127, the one place the signed and
        // unsigned flavors of the algorithm part ways.
        let seed = [0x0450_54d6, 0x9e4e_2290, 0xe5a0_1da8, 0xbc0d_2838];
        assert_eq!(
            dx_hash_name(b"libpsx.so.2", 1, seed, false),
            Some(0x2d8a_cbda)
        );
        assert_eq!(
            dx_hash_name(b"modules-load.d", 1, seed, false),
            Some(0x26d5_4824)
        );
        assert_eq!(
            dx_hash_name(&[0xff, 0x80, 0x7f, 0x01, b'a', b'b'], 1, seed, false),
            Some(0xbbed_4542)
        );
        assert_eq!(
            dx_hash_name(&[0xff, 0x80, 0x7f, 0x01, b'a', b'b'], 1, seed, true),
            Some(0xf8d3_c940)
        );
        // The other two algorithms, from the same source. The legacy hash
        // takes no seed; TEA does.
        assert_eq!(
            dx_hash_name(b"libpsx.so.2", 0, [0; 4], false),
            Some(0xd417_b560)
        );
        assert_eq!(
            dx_hash_name(b"libpsx.so.2", 2, seed, false),
            Some(0x9b01_6660)
        );
    }

    /// A directory made indexed by [`make_indexed`], plus its on-disk inode
    /// number and the device, for the raw reads the tree checks need.
    fn indexed_dir(total_blocks: usize) -> (Arc<MemDev>, Ext4Fs, Arc<dyn Inode>, u32, u32) {
        let dev = Arc::new(format_sized(total_blocks));
        let ino = {
            let fs = mounted(dev.clone());
            let dir = fs.root().create("d", NodeKind::Dir, None).expect("mkdir");
            // The inode's block pointer is read off the device below, and the
            // cache is write-back now: the creation has to reach the disk
            // before the raw surgery can name the leaf.
            fs.flush_all();
            dir.metadata().ino as u32
        };
        // The leaf goes right after the block the directory already owns -
        // on this little image that first block is always block 14, and a
        // leaf dropped on it would be the root indexing itself.
        let leaf_block = inode_word(&dev, ino, 40) + 1;
        make_indexed(&dev, ino, leaf_block);
        // A fresh mount: the first mount's slots still hold the blocks the
        // raw surgery just rewrote underneath it.
        let fs = mounted(dev.clone());
        let dir = fs.root().lookup("d").expect("the directory");
        (dev, fs, dir, ino, leaf_block)
    }

    #[test]
    fn an_indexed_directory_takes_an_insert() {
        let (dev, fs, dir, ino, _leaf_block) = indexed_dir(128);

        // The apk shape that started all this: a versioned library under a
        // symlink chain, laid into /usr/lib the way symlinkat does.
        dir.symlink("libllhttp.so.9.4", "libllhttp.so.9.4.1")
            .expect("insert into the indexed directory");
        let link = dir
            .lookup("libllhttp.so.9.4")
            .expect("the link resolves through the index");
        assert_eq!(link.readlink().expect("readlink"), "libllhttp.so.9.4.1");

        // The entry landed in the leaf the index names, not in the root
        // block's dead slack, and the index still counts its alias only.
        // The cache is write-back, so the raw device read below waits for a
        // flush - the bytes are only on the disk after one.
        fs.flush_all();
        let root_block = inode_word(&dev, ino, 40);
        let leaf = inode_word(&dev, ino, 44) as usize * 1024;
        crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            assert_eq!(
                dir_find(&disk[leaf..leaf + 1024], "libllhttp.so.9.4").is_some(),
                true
            );
            assert_eq!(
                dir_find(
                    &disk[root_block as usize * 1024..root_block as usize * 1024 + 1024],
                    "libllhttp.so.9.4"
                ),
                None
            );
            assert_eq!(le16(&disk, root_block as usize * 1024 + 34), 1); // count
        });
    }

    #[test]
    fn a_growing_indexed_directory_splits_leaves_and_stays_consistent() {
        let (_dev, fs, dir, ino, _leaf) = indexed_dir(512);

        let names: Vec<String> = (0..200)
            .map(|i| alloc::format!("entry-{i:04}-padpadpad"))
            .collect();
        for name in &names {
            dir.create(name, NodeKind::File, None).expect("insert");
        }
        for name in &names {
            dir.lookup(name).expect("every name is findable");
        }

        // The tree agrees with itself: for every name, the leaf the index
        // probe names for its hash is the leaf the name actually lives in -
        // which is exactly the property a Linux lookup depends on.
        let core = &fs.core;
        let data = core.read_inode(ino);
        let blocks = data.size as u64 / 1024;
        assert!(blocks > 2, "the test must have forced leaf splits");
        for name in &names {
            let hash = dx_hash_name(name.as_bytes(), 1, [0; 4], false).expect("hash");
            let path = core.dx_probe(&data, ino, hash).expect("probe");
            let mut home = None;
            for l in 0..blocks {
                let block = core.bmap_lookup(&data, l).expect("mapped");
                let mut page = vec![0u8; 1024];
                core.read_bytes(block, 0, &mut page);
                if dir_find(&page, name).is_some() {
                    home = Some(l);
                    break;
                }
            }
            assert_eq!(home, Some(path.leaf), "{name} lives outside its leaf");
        }
    }

    #[test]
    fn a_full_root_index_answers_enospc_like_linux() {
        let (_dev, _fs, dir, _ino, _leaf) = indexed_dir(512);

        // 100-byte names: 108-byte entries, nine to a 1 KiB leaf. The root's
        // index limit at this block size is 124 entries, so the tree tops
        // out at 124 leaves and the next split is refused - with ENOSPC,
        // exactly what Linux ("directory index full") answers here.
        let name = |i: usize| alloc::format!("n{:0>99}", i);
        let mut inserted = 0;
        loop {
            match dir.create(&name(inserted), NodeKind::File, None) {
                Ok(_) => inserted += 1,
                Err(VfsError::NoSpace) => break,
                Err(e) => panic!("unexpected error at {inserted}: {e:?}"),
            }
        }
        assert!(inserted > 500, "only {inserted} entries before ENOSPC");
        // The refusal is clean: everything already inserted is intact, and
        // the refusal repeats.
        for i in 0..inserted {
            dir.lookup(&name(i)).expect("still there");
        }
        assert!(matches!(
            dir.create(&name(inserted), NodeKind::File, None),
            Err(VfsError::NoSpace)
        ));
    }

    #[test]
    fn removing_from_an_indexed_directory_leaves_the_index_alone() {
        let (dev, fs, dir, ino, _leaf) = indexed_dir(512);

        let names: Vec<String> = (0..40)
            .map(|i| alloc::format!("victim-{i:03}-padding"))
            .collect();
        for name in &names {
            dir.create(name, NodeKind::File, None).expect("insert");
        }
        fs.flush_all();
        let root_block = inode_word(&dev, ino, 40);
        let count_before = crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            le16(&disk, root_block as usize * 1024 + 34) as usize
        });
        assert!(count_before > 1, "the inserts must have split leaves");

        // Half the names go. A removal never touches the index - it cannot
        // move an entry between leaves - so the root's count is untouched.
        for name in names.iter().take(20) {
            dir.unlink(name).expect("unlink");
        }
        let count_after = crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            le16(&disk, root_block as usize * 1024 + 34) as usize
        });
        assert_eq!(count_after, count_before);
        for name in names.iter().skip(20) {
            dir.lookup(name).expect("survivor");
        }
        for name in names.iter().take(20) {
            assert!(dir.lookup(name).is_err(), "{name} should be gone");
        }
    }

    #[test]
    fn a_corrupt_index_degrades_to_a_linear_directory() {
        let (dev, _fs, _dir, ino, _leaf) = indexed_dir(128);
        // Scramble the index: a hash version nothing implements.
        let root_block = inode_word(&dev, ino, 40) as usize * 1024;
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            disk[root_block + 28] = 9;
        });
        // A fresh mount, so the fs reads the scrambled block rather than the
        // cached copy from before the surgery.
        let fs = mounted(dev.clone());
        let dir = fs.root().lookup("d").expect("the directory");

        dir.create("after", NodeKind::File, None)
            .expect("a bad index does not stop inserts");
        dir.lookup("after").expect("the name is there");
        // The flag went with the fallback, and the directory is linear now.
        // The inode read is raw, so the write-back cache must reach the disk
        // first.
        fs.flush_all();
        assert_eq!(inode_word(&dev, ino, 32) & INODE_INDEX_FL, 0);
    }

    #[test]
    fn a_full_index_node_splits_when_the_root_has_room() {
        let (dev, _fs, _dir, ino, _leaf) = indexed_dir(512);

        // Hand-build a two-level tree: root -> node -> leaf, the shape ext4
        // with `largedir` makes and the only way an intermediate level comes
        // to exist at all. The node is full: 127 entries, its exact limit.
        // Every entry hashes 0x10 and points at the one leaf, whose eight
        // 120-byte entries leave no slack.
        let dir_block = inode_word(&dev, ino, 40) as usize;
        let (node_block, leaf_block) = (dir_block + 2, dir_block + 3);
        put32_wrapper(&dev, ino, 44, node_block as u32); // block[1] = node
        put32_wrapper(&dev, ino, 48, leaf_block as u32); // block[2] = leaf
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let base = dir_block * 1024;
            // Inode: two more blocks.
            let iat = TABLE + (ino as usize - 1) * 128;
            put32(&mut disk, iat + 4, 3 * 1024);
            put32(&mut disk, iat + 28, 6);
            // Root info: one intermediate level below the root.
            disk[base + 30] = 1;
            // Node: fake dirent over the whole block; limit 127 and count
            // 127 - the slot count `debugfs htree_dump` prints on a real
            // 1 KiB image (§3.92, item 417).
            let node = node_block * 1024;
            put16(&mut disk, node + 4, 1024);
            put16(&mut disk, node + 8, 127); // limit
            put16(&mut disk, node + 10, 127); // count
            // Index entries hold LOGICAL block numbers: the leaf is
            // block[2], logical 2.
            put32(&mut disk, node + 12, 2); // alias block: the leaf
            for j in 1..127usize {
                put32(&mut disk, node + 8 + j * 8, 0x10); // hash
                put32(&mut disk, node + 8 + j * 8 + 4, 2);
            }
            // Leaf: eight maximal entries, no slack, no holes.
            let leaf = leaf_block * 1024;
            for i in 0..8u32 {
                let at = leaf + i as usize * 128;
                put32(&mut disk, at, 100 + i); // a plausible inode
                put16(&mut disk, at + 4, 128);
                disk[at + 6] = 120;
                disk[at + 7] = FT_REG;
                for (j, b) in disk[at + 8..at + 8 + 120].iter_mut().enumerate() {
                    *b = if j < 3 { b'0' + i as u8 } else { b'x' };
                }
            }
            for b in [node_block, leaf_block] {
                disk[3 * 1024 + (b - 1) / 8] |= 1 << ((b - 1) % 8);
            }
            for free in [2 * 1024 + 12, 1024 + 12] {
                let n = le16(&disk, free) - 1;
                put16(&mut disk, free, n);
            }
        });
        // A fresh mount, past the cached blocks the surgery rewrote.
        let fs = mounted(dev.clone());
        let core = &fs.core;
        let dir = fs.root().lookup("d").expect("the directory");

        // The name hashes past every 0x10 entry of the node, so the probe
        // lands in the last leaf - full - with the node above it full too,
        // and the root (one entry, limit 124) holding the only slot. The
        // insert has to split the node, restart, and split the leaf.
        dir.create("new-name", NodeKind::File, None)
            .expect("the insert goes through the two splits");
        dir.lookup("new-name").expect("the name is findable");

        // Root gained the sibling node; the node's halves split 63/63; the
        // leaf gained a sibling; the directory grew by two blocks.
        fs.flush_all();
        let data = core.read_inode(ino);
        let base = data.block[0] as usize * 1024;
        let (root_count, node_count) = crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            (
                le16(&disk, base + 34),
                le16(&disk, data.block[1] as usize * 1024 + 8 + 2),
            )
        });
        assert_eq!(root_count, 2);
        assert_eq!(node_count, 63);
        assert_eq!(data.size, 5 * 1024);
        // And the filler entries of the original leaf are all still there.
        let mut found = 0;
        for l in 1..data.size as u64 / 1024 {
            let block = core.bmap_lookup(&data, l).expect("mapped");
            let mut page = vec![0u8; 1024];
            core.read_bytes(block, 0, &mut page);
            let mut at = 0;
            while at + 8 <= page.len() {
                let rec = le16(&page, at + 4) as usize;
                if rec < 8 {
                    break;
                }
                if le32(&page, at) != 0 && page[at + 6] != 0 {
                    found += 1;
                }
                at += rec;
            }
        }
        assert_eq!(found, 9); // eight fillers plus the new name
    }

    /// The test fixture's disk writes: one raw word into inode `ino`.
    fn put32_wrapper(dev: &MemDev, ino: u32, offset: usize, value: u32) {
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            put32(&mut disk, TABLE + (ino as usize - 1) * 128 + offset, value);
        });
    }

    // ---- ext4 ----
    //
    // The same one-group, 1 KiB-block skeleton as above with the four things
    // ext4 changes written into it by hand: 64-byte group descriptors with
    // high halves, 256-byte inodes, files mapped by extent trees, and a file
    // whose size needs its high word. Nothing here is produced by mke2fs,
    // which is the point - a fixture built from the spec cannot agree with a
    // bug in the reader.

    const EXT4_INODE_SIZE: usize = 256;
    const EXT4_INODES: u32 = 32;
    const EXT4_TABLE: usize = 5 * 1024;
    const EXT4_INODE_BLOCKS: usize = EXT4_INODES as usize * EXT4_INODE_SIZE / 1024;
    const EXT4_ROOT_BLOCK: u32 = (5 + EXT4_INODE_BLOCKS) as u32;
    /// Where "hello"'s two-block extent starts.
    const EXT4_HELLO_BLOCK: u32 = EXT4_ROOT_BLOCK + 2;
    const EXT4_USED: usize = EXT4_ROOT_BLOCK as usize + 2;

    fn ext4_inode_at(ino: u32) -> usize {
        EXT4_TABLE + (ino as usize - 1) * EXT4_INODE_SIZE
    }

    /// Write an extent header into an inode's i_block, the way a filesystem
    /// that has been sitting on a disk has it.
    fn ext4_put_header(disk: &mut [u8], ino: u32, entries: u16, depth: u16) {
        let at = ext4_inode_at(ino) + 40;
        put16(disk, at, EXTENT_MAGIC);
        put16(disk, at + 2, entries);
        put16(disk, at + 4, 4);
        put16(disk, at + 6, depth);
        put32(disk, at + 8, 0);
    }

    fn ext4_put_extent(disk: &mut [u8], ino: u32, i: usize, first: u32, len: u16, start: u64) {
        let at = ext4_inode_at(ino) + 40 + EXTENT_HEADER + i * EXTENT_ENTRY;
        put32(disk, at, first);
        put16(disk, at + 4, len);
        put16(disk, at + 6, (start >> 32) as u16);
        put32(disk, at + 8, start as u32);
    }

    /// §3.59: `inline_data` keeps a small file's bytes in the inode record
    /// itself (the first 60 are `i_block`) and a directory's parent word plus
    /// entries in the same place, with no `.`/`..` entries on disk. The fixture
    /// is patched rather than created, because creating one is the conversion
    /// write this driver does not have - which is why the volume mounts
    /// read-only.
    #[test]
    fn an_inline_file_and_directory_read_their_record_bodies() {
        let dev = Arc::new(format_ext4());
        ext4_feature(&dev, 1024 + 96, mpos_ext4::superblock::INCOMPAT_INLINE_DATA);
        crate::sync::irq::with(|cs| {
            let mut guard = dev.bytes.borrow(cs).borrow_mut();
            let disk = &mut *guard;
            // Inode 11: the measured three-byte inline file (data in i_block).
            let f = ext4_inode_at(11);
            put16(disk, f, S_IFREG | 0o644);
            put32(disk, f + 4, 3);
            put16(disk, f + 26, 1);
            put32(disk, f + 28, 0);
            put32(disk, f + 32, FS_INLINE_DATA_FL);
            disk[f + 40..f + 100].fill(0);
            disk[f + 40..f + 43].copy_from_slice(b"inl");
            // Inode 12: the measured two-entry inline directory body.
            let d = ext4_inode_at(12);
            put16(disk, d, S_IFDIR | 0o755);
            put32(disk, d + 4, 60);
            put16(disk, d + 26, 2);
            put32(disk, d + 28, 0);
            put32(disk, d + 32, FS_INLINE_DATA_FL);
            disk[d + 40..d + 100].fill(0);
            put32(disk, d + 40, 2); // the parent word
            write_dirent(disk, d + 44, 11, 12, "a", FT_REG);
            write_dirent(disk, d + 56, 11, 44, "b", FT_REG);
            // Root: name the inline directory in the slack hello's record
            // leaves, the same carve a real insert would make.
            let base = EXT4_ROOT_BLOCK as usize * 1024;
            write_dirent(disk, base + 2 * dirent_len(1), 11, 16, "hello", FT_REG);
            write_dirent(
                disk,
                base + 2 * dirent_len(1) + 16,
                12,
                1000 - 16,
                "inline",
                FT_DIR,
            );
        });
        let fs = mounted(dev);
        assert!(
            fs.core.writable().is_ok(),
            "an inline_data volume is writable: a body that fits is patched in place and one that grows is converted (item 442)"
        );
        let root = fs.root();
        let file = root.lookup("hello").expect("inode 11 is named hello");
        let mut buf = [0u8; 8];
        assert_eq!(file.read_at(0, &mut buf).expect("read"), 3);
        assert_eq!(
            &buf[..3],
            b"inl",
            "the bytes come from i_block, not a block"
        );
        let dir = root.lookup("inline").expect("inode 12 is a directory");
        let listing: Vec<(String, NodeKind)> = dir.read_dir().expect("readdir");
        assert_eq!(
            listing
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            [".", "..", "a", "b"],
            "the dots are synthesized; a and b are the stored entries"
        );
        assert_eq!(dir.lookup("a").expect("a").metadata().ino, 11);
        let positioned = dir.read_dir_positioned().expect("cookies");
        assert_eq!(positioned[0].0, 0, ". is the first cookie");
        assert_eq!(positioned[1].0, 1, ".. is the second");
    }

    /// A fixture volume with a clean, empty eight-block journal at inode 8.
    fn journaled_volume() -> Arc<MemDev> {
        let dev = Arc::new(format_ext4());
        let mut log = [[0u8; 1024]; 8];
        log[0] = journal_header(mpos_ext4::journal::SUPERBLOCK_V2, 1);
        log[0][16..20].copy_from_slice(&8u32.to_be_bytes());
        log[0][20..24].copy_from_slice(&1u32.to_be_bytes());
        log[0][24..28].copy_from_slice(&1u32.to_be_bytes());
        install_journal(&dev, &log);
        dev
    }

    /// The journal superblock's `(s_sequence, s_start)`, off the medium.
    fn journal_super(dev: &MemDev) -> (u32, u32) {
        crate::sync::irq::with(|cs| {
            let bytes = dev.bytes.borrow(cs).borrow();
            let at = 100 * 1024;
            let be = |o: usize| {
                u32::from_be_bytes([
                    bytes[at + o],
                    bytes[at + o + 1],
                    bytes[at + o + 2],
                    bytes[at + o + 3],
                ])
            };
            (be(24), be(28))
        })
    }

    /// §3.129: a write's metadata and the inode that names its block reach
    /// the medium together. A file's `write_at` edits the block bitmap and
    /// the inode record in the ordinary cached path; the *next* create is an
    /// operation whose map reads its base through that cache. Without a
    /// committed earlier dirty set, the create's transaction folds the inode
    /// record into its own set while the bitmap bit stays in memory, and a
    /// power loss leaves the inode naming a block the bitmap calls free.
    #[test]
    fn a_power_loss_keeps_a_written_files_blocks_marked_in_the_bitmap() {
        let dev = journaled_volume();
        let fs = mounted(dev.clone());
        {
            let root = fs.root();
            for i in 0..12u32 {
                let f = root
                    .create(&alloc::format!("f{i}"), NodeKind::File, None)
                    .expect("create");
                f.write_at(0, b"hi").expect("write");
            }
        }
        // The power loss: the dirty cache is gone, only what the journal
        // committed and the device holds is left.
        drop(fs);
        let bytes = crate::sync::irq::with(|cs| dev.bytes.borrow(cs).borrow().clone());
        let bitmap = &bytes[3 * 1024..4 * 1024];
        let mut blocks_checked = 0usize;
        let mut files_persisted = 0usize;
        for ino in 1..=32u32 {
            // The fixture's journal inode names blocks 100..=107 without
            // setting their bits in its hand-built block bitmap; every other
            // live extent-mapped inode is checked.
            if ino == 8 {
                continue;
            }
            let at = ext4_inode_at(ino);
            let data = InodeData::parse(&bytes[at..at + INODE_PARSED]);
            if data.mode == 0 {
                continue;
            }
            let hdr = at + 40;
            let magic = u16::from_le_bytes([bytes[hdr], bytes[hdr + 1]]);
            let entries = u16::from_le_bytes([bytes[hdr + 2], bytes[hdr + 3]]);
            if magic != EXTENT_MAGIC {
                continue;
            }
            for e in 0..entries as usize {
                let base = hdr + 12 + e * 12;
                let len = u16::from_le_bytes([bytes[base + 4], bytes[base + 5]]) as u64;
                let high = u16::from_le_bytes([bytes[base + 6], bytes[base + 7]]) as u64;
                let low = u32::from_le_bytes([
                    bytes[base + 8],
                    bytes[base + 9],
                    bytes[base + 10],
                    bytes[base + 11],
                ]) as u64;
                let first = low | (high << 32);
                for block in first..first + len {
                    let bit = bitmap[((block - 1) / 8) as usize] & (1 << ((block - 1) % 8)) != 0;
                    assert!(
                        bit,
                        "inode {ino} names block {block} whose bitmap bit is clear after the power loss"
                    );
                    blocks_checked += 1;
                }
            }
            if (13..=23).contains(&ino) && data.size == 2 {
                files_persisted += 1;
            }
        }
        assert!(
            blocks_checked >= 10,
            "the create/write pattern mapped the files' blocks: {blocks_checked} checked"
        );
        assert!(
            files_persisted >= 1,
            "at least one write survived the flush into the next operation: {files_persisted} files"
        );
    }

    #[test]
    fn a_write_on_a_journaled_volume_goes_through_its_log() {
        use crate::vfs::xattr::XattrOps;

        // The whole point of the writer: a write-back batch is one committed
        // transaction, checkpointed before the home blocks land (§3.62). The
        // log's own sequence is the observable - a direct write leaves it 1.
        let dev = journaled_volume();
        assert_eq!(journal_super(&dev), (1, 0), "a fresh log");
        let fs = mounted(dev.clone());
        assert!(
            fs.core.writable().is_ok(),
            "a clean log leaves the volume writable"
        );
        let file = {
            fs.root()
                .create("jf", NodeKind::File, None)
                .expect("create")
        };
        let store = file.xattr_store().expect("a store");
        assert_eq!(store.set("user.a", b"one", 0), Ok(()));
        fs.flush_all();
        let (sequence, start) = journal_super(&dev);
        assert_eq!(start, 0, "the writer checkpoints what it committed");
        assert!(
            sequence > 1,
            "a batch larger than the log's free range is committed in chunks, and a direct write leaves the sequence at 1"
        );
        drop(fs);
        let again = mounted(dev);
        let survived = again.root().lookup("jf").expect("the file");
        let store = survived.xattr_store().expect("a store");
        let mut buf = [0u8; 8];
        assert_eq!(store.get("user.a", Some(&mut buf)), Ok(3));
        assert_eq!(&buf[..3], b"one");
    }

    /// A journaled volume that also advertises `ea_inode`, so an oversized
    /// attribute is written through a hidden inode of its own (§3.52c).
    fn journaled_ea_volume() -> Arc<MemDev> {
        let dev = journaled_volume();
        ext4_feature(&dev, 1024 + 96, mpos_ext4::superblock::INCOMPAT_EA_INODE);
        dev
    }

    #[test]
    fn a_batch_that_exceeds_one_transaction_is_committed_in_chunks() {
        use crate::vfs::xattr::XattrOps;

        // The eight-block log holds five data blocks per transaction (descriptor
        // and commit take the other two). A 6000-byte value becomes a hidden
        // inode with six data blocks, so the storage batch alone cannot be one
        // transaction - and it must not silently fall back to direct writes
        // (§3.63). The log's sequence is the observable.
        let dev = journaled_ea_volume();
        assert_eq!(journal_super(&dev), (1, 0), "a fresh log");
        let fs = mounted(dev.clone());
        assert!(fs.core.writable().is_ok(), "a clean log is writable");
        let file = {
            fs.root()
                .create("big", NodeKind::File, None)
                .expect("create")
        };
        let store = file.xattr_store().expect("a store");
        assert_eq!(store.set("user.small", b"old", 0), Ok(()));
        fs.flush_all();
        let before = journal_super(&dev).0;
        let value = vec![0x5au8; 6000];
        assert_eq!(store.set("user.big", &value, 0), Ok(()));
        fs.flush_all();
        let (sequence, start) = journal_super(&dev);
        assert_eq!(start, 0, "every chunk is checkpointed");
        assert!(
            sequence >= before + 3,
            "a storage batch of seven blocks plus the parent's own transaction is committed in several chunks (before {before}, after {sequence})"
        );
        drop(fs);
        let again = mounted(dev);
        let survived = again.root().lookup("big").expect("the file");
        let store = survived.xattr_store().expect("a store");
        let mut buf = vec![0u8; 6000];
        assert_eq!(store.get("user.big", Some(&mut buf)), Ok(6000));
        assert_eq!(buf, value, "the chunked batch reads back whole");
    }

    #[test]
    fn a_crash_on_a_chunked_batch_leaves_the_old_or_new_value() {
        use crate::vfs::xattr::XattrOps;
        use core::sync::atomic::Ordering;

        // A durable baseline: the file and its old attribute are on the medium.
        fn baseline() -> Arc<MemDev> {
            let dev = journaled_ea_volume();
            let fs = mounted(dev.clone());
            let file = { fs.root().create("f", NodeKind::File, None).expect("create") };
            assert_eq!(
                file.xattr_store()
                    .expect("store")
                    .set("user.small", b"old", 0),
                Ok(())
            );
            fs.flush_all();
            drop(fs);
            dev
        }
        fn value_after(dev: Arc<MemDev>) -> Vec<u8> {
            let fs = mounted(dev);
            let file = fs.root().lookup("f").expect("the file survived the crash");
            let store = file.xattr_store().expect("store");
            let mut buf = vec![0u8; 6000];
            let n = store
                .get("user.small", Some(&mut buf))
                .expect("the attribute survives");
            buf.truncate(n);
            buf
        }
        let new_value = vec![0x5au8; 6000];

        // A clean run first: how many device writes does the chunked set take?
        let image = baseline();
        let crashing = Arc::new(CrashingDev {
            inner: image.clone(),
            writes: AtomicUsize::new(0),
            crash_after: usize::MAX,
        });
        let fs = mounted(crashing.clone());
        let file = fs.root().lookup("f").expect("the file");
        assert_eq!(
            file.xattr_store()
                .expect("store")
                .set("user.small", &new_value, 0),
            Ok(())
        );
        fs.flush_all();
        let count = crashing.writes.load(Ordering::SeqCst);
        drop(fs);
        assert_eq!(value_after(image), new_value);

        // Every crash point: the committed chunks replay, the rest never
        // landed, and the value reads old or new - the hidden inode's size and
        // hash are what keep a half-landed one from ever being served.
        for crash_after in crash_points(count) {
            let image = baseline();
            let crashing = Arc::new(CrashingDev {
                inner: image.clone(),
                writes: AtomicUsize::new(0),
                crash_after,
            });
            let fs = mounted(crashing.clone());
            let file = fs.root().lookup("f").expect("the file");
            assert_eq!(
                file.xattr_store()
                    .expect("store")
                    .set("user.small", &new_value, 0),
                Ok(())
            );
            fs.flush_all();
            drop(fs);
            let value = value_after(image);
            assert!(
                value == b"old" || value == new_value,
                "crash after {crash_after} of {count} writes left neither the old nor the new value"
            );
        }
    }

    #[test]
    fn a_crash_on_a_journaled_write_leaves_the_old_or_new_state() {
        use crate::vfs::xattr::XattrOps;
        use core::sync::atomic::Ordering;

        // A durable baseline on a journaled volume: the file and its old value
        // are on the medium, the log is clean.
        fn baseline() -> Arc<MemDev> {
            let dev = journaled_volume();
            let fs = mounted(dev.clone());
            let file = { fs.root().create("f", NodeKind::File, None).expect("create") };
            assert_eq!(
                file.xattr_store()
                    .expect("store")
                    .set("user.small", b"old", 0),
                Ok(())
            );
            fs.flush_all();
            drop(fs);
            dev
        }

        fn frozen_read(dev: Arc<MemDev>) -> Vec<u8> {
            let fs = mounted(dev);
            let file = fs.root().lookup("f").expect("the file survived the crash");
            let store = file.xattr_store().expect("store");
            let mut buf = vec![0u8; 64];
            let n = store
                .get("user.small", Some(&mut buf))
                .expect("a value survives the crash");
            buf.truncate(n);
            buf
        }

        // Count a clean run's device writes first.
        let image = baseline();
        let crashing = Arc::new(CrashingDev {
            inner: image.clone(),
            writes: AtomicUsize::new(0),
            crash_after: usize::MAX,
        });
        let fs = mounted(crashing.clone());
        let file = fs.root().lookup("f").expect("the file");
        assert_eq!(
            file.xattr_store()
                .expect("store")
                .set("user.small", b"new", 0),
            Ok(())
        );
        fs.flush_all();
        let count = crashing.writes.load(Ordering::SeqCst);
        drop(fs);
        assert_eq!(frozen_read(image), b"new");

        // Every crash point: the medium holds the old or the new value, never
        // a state a reader cannot interpret.
        for crash_after in crash_points(count) {
            let image = baseline();
            let crashing = Arc::new(CrashingDev {
                inner: image.clone(),
                writes: AtomicUsize::new(0),
                crash_after,
            });
            let fs = mounted(crashing.clone());
            let file = fs.root().lookup("f").expect("the file");
            assert_eq!(
                file.xattr_store()
                    .expect("store")
                    .set("user.small", b"new", 0),
                Ok(())
            );
            fs.flush_all();
            drop(fs);
            let value = frozen_read(image);
            assert!(
                value == b"old" || value == b"new",
                "crash after {crash_after} of {count} writes left {value:?}"
            );
        }
    }

    /// §3.82: a rename is one journal transaction, so a crash between its two
    /// directory-block edits leaves the old name or the new one - the two torn
    /// states §3.80 measured by hand.
    /// `RENAME_WHITEOUT` on ext4: the name moves and a `rdev 0` character node
    /// takes its place, both in one transaction.
    ///
    /// The measurement it follows is `wout2.c`'s (Linux 7.3.4): the node left
    /// behind reads `mode 0000`, `S_ISCHR`, `rdev 0`, and a taken target is
    /// replaced. This filesystem answered `Unsupported` while a device node had
    /// nowhere to live in its records; item 372 gave it `i_rdev`, so the only
    /// missing piece was the method (`docs/BUGS.md` BUG-008).
    #[test]
    fn a_whiteout_moves_the_name_and_leaves_a_device_node() {
        // The roomy log, for the reason the create test uses it: a whiteout is
        // a name moved plus an inode made, and the eight-block fixture log
        // cannot hold either edit as one transaction (it chunks, and a chunked
        // batch is what "the log cannot hold it" means - not a second
        // operation).
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone());
        let root = fs.root();
        let before = journal_super(&dev);
        root.create("a", NodeKind::File, None).expect("create a");
        root.whiteout_rename("a", "b").expect("whiteout a -> b");
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(after.1, 0, "the log checkpoints before the call returns");
        assert_eq!(
            after.0,
            before.0 + 2,
            "one transaction for the create and one for the whiteout \
             (before {before:?}, after {after:?})"
        );
        // The moved node is at `b`, and `a` names a character device numbered 0.
        let moved = root.lookup("b").expect("b names the moved node");
        assert_eq!(moved.metadata().kind, NodeKind::File, "b holds what a held");
        let white = root.lookup("a").expect("a names the whiteout");
        assert_eq!(
            white.metadata().kind,
            NodeKind::CharDev,
            "a whiteouts with S_IFCHR"
        );
        // The number and the mode are the inode's, which `Metadata` does not
        // carry: asked of the node itself, as `mknod`'s own tests do.
        assert_eq!(white.rdev(), Some((0, 0)), "and its number is zero");
        assert_eq!(white.mode() & 0o7777, 0, "at mknod's whiteout mode 0000");
        fs.flush_all();
        drop(fs);
        // A remount reads the same tree: the two records are on the medium.
        let fs = mounted(dev as Arc<dyn BlockDev>);
        let root = fs.root();
        assert_eq!(
            root.lookup("b").expect("b after remount").metadata().kind,
            NodeKind::File
        );
        assert_eq!(
            root.lookup("a").expect("a after remount").metadata().kind,
            NodeKind::CharDev
        );
    }

    #[test]
    fn a_rename_is_one_journal_transaction() {
        let dev = journaled_volume();
        let fs = mounted(dev.clone());
        let root = fs.root();
        let d1 = root.create("d1", NodeKind::Dir, None).expect("d1");
        let d2 = root.create("d2", NodeKind::Dir, None).expect("d2");
        d1.create("s", NodeKind::Dir, None).expect("the subtree");
        fs.flush_all();
        let before = journal_super(&dev);
        d1.rename_dir_into("s", &d2, "s").expect("rename");
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(
            after.1, 0,
            "the transaction is checkpointed before the call returns"
        );
        assert_eq!(
            after.0,
            before.0 + 1,
            "the whole rename is one transaction (before {before:?}, after {after:?})"
        );
        drop(fs);
        let fs = mounted(dev.clone());
        let d1 = fs.root().lookup("d1").expect("d1");
        let d2 = fs.root().lookup("d2").expect("d2");
        assert_eq!(
            d1.lookup("s").err(),
            Some(VfsError::NoEntry),
            "the old name is gone"
        );
        assert!(d2.lookup("s").is_ok(), "the new name is there");
    }

    #[test]
    fn a_crash_in_a_rename_leaves_one_name_never_two() {
        use core::sync::atomic::Ordering;

        // The durable baseline: two directories, one file in the first, the
        // log clean.
        fn baseline() -> Arc<MemDev> {
            let dev = journaled_volume();
            let fs = mounted(dev.clone());
            let root = fs.root();
            let d1 = root.create("d1", NodeKind::Dir, None).expect("d1");
            root.create("d2", NodeKind::Dir, None).expect("d2");
            d1.create("s", NodeKind::Dir, None).expect("the subtree");
            fs.flush_all();
            drop(fs);
            dev
        }

        // Which name the frozen medium carries: `(old, new)`, exactly one true.
        fn frozen_names(dev: Arc<MemDev>) -> (bool, bool) {
            let fs = mounted(dev);
            let d1 = fs.root().lookup("d1").expect("d1");
            let d2 = fs.root().lookup("d2").expect("d2");
            (d1.lookup("s").is_ok(), d2.lookup("s").is_ok())
        }

        // A clean run's device writes, then every crash point.
        let image = baseline();
        let crashing = Arc::new(CrashingDev {
            inner: image.clone(),
            writes: AtomicUsize::new(0),
            crash_after: usize::MAX,
        });
        let fs = mounted(crashing.clone());
        let d1 = fs.root().lookup("d1").expect("d1");
        let d2 = fs.root().lookup("d2").expect("d2");
        d1.rename_dir_into("s", &d2, "s").expect("rename");
        let count = crashing.writes.load(Ordering::SeqCst);
        drop(fs);
        assert_eq!(frozen_names(image), (false, true), "a clean rename");

        for crash_after in crash_points(count) {
            let image = baseline();
            let crashing = Arc::new(CrashingDev {
                inner: image.clone(),
                writes: AtomicUsize::new(0),
                crash_after,
            });
            let fs = mounted(crashing.clone());
            let d1 = fs.root().lookup("d1").expect("d1");
            let d2 = fs.root().lookup("d2").expect("d2");
            d1.rename_dir_into("s", &d2, "s").expect("rename");
            drop(fs);
            let (old, new) = frozen_names(image.clone());
            assert!(
                old != new,
                "crash after {crash_after} of {count} writes left old={old} new={new}: \
                 a rename is one transaction, so exactly one name must survive"
            );
        }
    }

    /// A journal big enough for a last-name unlink: the eight-block log's five
    /// payload blocks cannot hold the inode, its bitmaps, the group descriptor
    /// and the superblock that freeing one touches, so the sweep uses a
    /// twenty-block log (blocks 100..=119 are free in this fixture).
    fn roomy_journaled_volume() -> Arc<MemDev> {
        let dev = Arc::new(format_ext4());
        let mut log = [[0u8; 1024]; 20];
        log[0] = journal_header(mpos_ext4::journal::SUPERBLOCK_V2, 1);
        log[0][16..20].copy_from_slice(&20u32.to_be_bytes());
        log[0][20..24].copy_from_slice(&1u32.to_be_bytes());
        log[0][24..28].copy_from_slice(&1u32.to_be_bytes());
        install_journal(&dev, &log);
        dev
    }

    /// The same log with the journal's own `64BIT` feature, which is the shape
    /// `mke2fs` lays on a 64-bit filesystem - the installed image's shape
    /// (§3.128). A transaction on it carries 12-byte tags.
    fn roomy_journaled_volume_wide() -> Arc<MemDev> {
        let dev = Arc::new(format_ext4());
        let mut log = [[0u8; 1024]; 20];
        log[0] = journal_header(mpos_ext4::journal::SUPERBLOCK_V2, 1);
        log[0][16..20].copy_from_slice(&20u32.to_be_bytes());
        log[0][20..24].copy_from_slice(&1u32.to_be_bytes());
        log[0][24..28].copy_from_slice(&1u32.to_be_bytes());
        log[0][40..44].copy_from_slice(&mpos_ext4::journal::INCOMPAT_64BIT.to_be_bytes());
        install_journal(&dev, &log);
        dev
    }

    /// The inode record's link count, read the way a checker reads it.
    fn inode_links(fs: &Ext4Fs, ino: u32) -> u16 {
        InodeData::parse(&fs.core.inode_record(ino).expect("a record")).links
    }

    /// §3.83: a hard link adds a name and increments the count - two places
    /// that must arrive together, or the volume is either missing a name or
    /// carrying a count e2fsck calls too high.
    #[test]
    fn a_hard_link_is_one_journal_transaction() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone());
        let a = fs
            .root()
            .create("a", NodeKind::File, None)
            .expect("create a");
        fs.flush_all();
        let before = journal_super(&dev);
        fs.root().link("b", &a).expect("link b");
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(after.1, 0, "the operation is checkpointed");
        assert_eq!(
            after.0,
            before.0 + 1,
            "a link is one transaction (before {before:?}, after {after:?})"
        );
        drop(fs);
        let fs = mounted(dev.clone());
        let a = fs.root().lookup("a").expect("a");
        let b = fs.root().lookup("b").expect("b");
        assert_eq!(a.metadata().ino, b.metadata().ino, "one inode, two names");
        assert_eq!(inode_links(&fs, a.metadata().ino as u32), 2);
    }

    #[test]
    fn a_crash_in_a_link_never_leaves_a_count_behind() {
        use core::sync::atomic::Ordering;

        fn baseline() -> Arc<MemDev> {
            let dev = roomy_journaled_volume();
            let fs = mounted(dev.clone());
            fs.root()
                .create("a", NodeKind::File, None)
                .expect("create a");
            fs.flush_all();
            drop(fs);
            dev
        }

        let image = baseline();
        let crashing = Arc::new(CrashingDev {
            inner: image.clone(),
            writes: AtomicUsize::new(0),
            crash_after: usize::MAX,
        });
        let fs = mounted(crashing.clone());
        let a = fs.root().lookup("a").expect("a");
        fs.root().link("b", &a).expect("link b");
        let count = crashing.writes.load(Ordering::SeqCst);
        drop(fs);

        for crash_after in crash_points(count) {
            let image = baseline();
            let crashing = Arc::new(CrashingDev {
                inner: image.clone(),
                writes: AtomicUsize::new(0),
                crash_after,
            });
            let fs = mounted(crashing.clone());
            let a = fs.root().lookup("a").expect("a");
            fs.root().link("b", &a).expect("link b");
            drop(fs);
            let fs = mounted(image.clone());
            let a = fs.root().lookup("a").expect("the old name is durable");
            let ino = a.metadata().ino as u32;
            let has_new = fs.root().lookup("b").is_ok();
            let links = inode_links(&fs, ino);
            assert_eq!(
                has_new,
                links == 2,
                "crash after {crash_after} of {count} writes: name={has_new} links={links}"
            );
        }
    }

    /// §3.83: removing one of two names must take the count down in the same
    /// transaction; a crash must never leave the surviving name with the count
    /// the removed name held.
    #[test]
    fn an_unlink_is_one_journal_transaction() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone());
        let a = fs
            .root()
            .create("a", NodeKind::File, None)
            .expect("create a");
        fs.root().link("b", &a).expect("link b");
        fs.flush_all();
        let before = journal_super(&dev);
        fs.root().unlink("a").expect("unlink a");
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(after.1, 0);
        assert_eq!(
            after.0,
            before.0 + 1,
            "an unlink is one transaction (before {before:?}, after {after:?})"
        );
        drop(fs);
        let fs = mounted(dev.clone());
        assert_eq!(
            fs.root().lookup("a").err(),
            Some(VfsError::NoEntry),
            "the name went"
        );
        let b = fs.root().lookup("b").expect("b");
        assert_eq!(inode_links(&fs, b.metadata().ino as u32), 1);
    }

    #[test]
    fn a_crash_in_an_unlink_never_leaves_a_count_behind() {
        use core::sync::atomic::Ordering;

        fn baseline() -> Arc<MemDev> {
            let dev = roomy_journaled_volume();
            let fs = mounted(dev.clone());
            let a = fs
                .root()
                .create("a", NodeKind::File, None)
                .expect("create a");
            fs.root().link("b", &a).expect("link b");
            fs.flush_all();
            drop(fs);
            dev
        }

        let image = baseline();
        let crashing = Arc::new(CrashingDev {
            inner: image.clone(),
            writes: AtomicUsize::new(0),
            crash_after: usize::MAX,
        });
        let fs = mounted(crashing.clone());
        fs.root().unlink("a").expect("unlink a");
        let count = crashing.writes.load(Ordering::SeqCst);
        drop(fs);

        for crash_after in crash_points(count) {
            let image = baseline();
            let crashing = Arc::new(CrashingDev {
                inner: image.clone(),
                writes: AtomicUsize::new(0),
                crash_after,
            });
            let fs = mounted(crashing.clone());
            fs.root().unlink("a").expect("unlink a");
            drop(fs);
            let fs = mounted(image.clone());
            let b = fs.root().lookup("b").expect("b survives");
            let links = inode_links(&fs, b.metadata().ino as u32);
            let still_named = fs.root().lookup("a").is_ok();
            assert!(
                still_named == (links == 2),
                "crash after {crash_after} of {count} writes: a={still_named} links={links}"
            );
        }
    }

    /// The last name's unlink frees the inode - the inode bitmap, the block
    /// bitmap, the group descriptor and the superblock all move, and they must
    /// move in the same transaction as the name (§3.83).
    #[test]
    fn a_last_name_unlink_is_one_journal_transaction() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone());
        let f = fs
            .root()
            .create("c", NodeKind::File, None)
            .expect("create c");
        f.write_at(0, b"DATA").expect("write");
        fs.flush_all();
        let ino = f.metadata().ino as u32;
        let before = journal_super(&dev);
        fs.root().unlink("c").expect("unlink c");
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(after.1, 0);
        assert_eq!(
            after.0,
            before.0 + 1,
            "one transaction for the name, the bitmap and the group (before {before:?}, after {after:?})"
        );
        drop(fs);
        let fs = mounted(dev.clone());
        assert_eq!(
            fs.root().lookup("c").err(),
            Some(VfsError::NoEntry),
            "the name went"
        );
        let record = fs.core.inode_record(ino).expect("the record");
        let data = InodeData::parse(&record);
        assert_eq!(data.links, 0);
        assert!(data.blocks == 0 || data.size == 0);
    }

    /// §3.84: a create writes the inode's record and bitmaps, its data blocks,
    /// the parent's count and the directory entry that names it. Wrapped in one
    /// operation, that set is one committed transaction, so a crash leaves the
    /// name and an inode the name can reach - never a directory entry naming an
    /// inode that was never written.
    #[test]
    fn a_create_is_one_journal_transaction() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone());
        let before = journal_super(&dev);
        let file = fs
            .root()
            .create("nf", NodeKind::File, None)
            .expect("create nf");
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(after.1, 0);
        assert_eq!(
            after.0,
            before.0 + 1,
            "one transaction for the inode, its bitmaps and the name (before {before:?}, after {after:?})"
        );
        file.write_at(0, b"NEW-BODY").expect("write");
        fs.flush_all();
        drop(fs);
        let fs = mounted(dev.clone());
        let file = fs.root().lookup("nf").expect("the name came back");
        let mut got = [0u8; 8];
        assert_eq!(file.read_at(0, &mut got).expect("read"), 8);
        assert_eq!(&got, b"NEW-BODY");
    }

    /// §3.84: every device-write point of a create, frozen and remounted. The
    /// name either is there and reads its body, or is absent and the inode the
    /// allocator would have handed out still looks unused - the two shapes a
    /// checker can tell apart (a dirent naming an inode with no record is
    /// `含有已删除或未使用的 inode`, an allocated record with no name is
    /// `独立的 inode`).
    #[test]
    fn a_crash_in_a_create_leaves_the_name_and_its_inode_together() {
        fn names_and_inode(dev: &Arc<MemDev>) -> (bool, bool) {
            let fs = mounted(dev.clone());
            let present = fs.root().lookup("nf").is_ok();
            let fresh = fs.core.read_inode(13);
            let allocated = fresh.mode != 0 && fresh.links != 0;
            (present, allocated)
        }
        let clean = roomy_journaled_volume();
        let fs = mounted(clean.clone() as Arc<dyn BlockDev>);
        let file = fs
            .root()
            .create("nf", NodeKind::File, None)
            .expect("create nf");
        file.write_at(0, b"NEW-BODY").expect("write");
        fs.flush_all();
        drop(fs);
        let crash_after = 20;
        for n in crash_points(crash_after) {
            let dev = Arc::new(CrashingDev {
                inner: roomy_journaled_volume(),
                writes: AtomicUsize::new(0),
                crash_after: n,
            });
            let fs = mounted(dev.clone());
            let file = fs
                .root()
                .create("nf", NodeKind::File, None)
                .expect("create nf");
            file.write_at(0, b"NEW-BODY").expect("write");
            fs.flush_all();
            drop(fs);
            let (present, allocated) = names_and_inode(&dev.inner);
            if present != allocated {
                panic!(
                    "crash after {n} writes left name={present} inode={allocated}: a create is one transaction"
                );
            }
        }
    }

    /// §3.88: the journal is a ring from `first` to `maxlen - 1` - a transaction
    /// whose descriptor sits on the last log block continues at block 1.
    /// Measured with e2fsprogs (probe section O) and replayed here on the same
    /// image: the file the log names comes back with the log's bytes.
    #[test]
    fn a_wrapped_transaction_on_a_real_image_is_replayed() {
        let Some(path) = std::env::var_os("MPOS_EXT4_WRAP_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the wrapped image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert!(!fs.read_only(), "a replayed journal means writes");
        assert_eq!(
            read_all(&*fs.root().lookup("f").expect("f"), 17),
            b"NEW-WRAP-CONTENT\n".to_vec(),
            "the wrapped transaction landed before the mount was handed out"
        );
        let (journal, _) = fs.core.read_journal().expect("the journal");
        assert_eq!(
            u32::from_be_bytes([journal[28], journal[29], journal[30], journal[31]]),
            0,
            "start is checkpointed"
        );
    }

    /// §3.113: the journal's ring on a `bigalloc` volume - a transaction whose
    /// descriptor sits on the last log block, continues at log block 1; and a
    /// write through the driver then opens a new transaction whose home blocks
    /// are clusters. Measured with e2fsprogs (probe section U).
    #[test]
    fn a_wrapped_transaction_on_a_bigalloc_volume_is_replayed() {
        let Some(path) = std::env::var_os("MPOS_EXT4_WRAP_BA_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the bigalloc-wrapped image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev.clone());
        assert_eq!(
            read_all(&*fs.root().lookup("f").expect("f"), 17),
            b"NEW-WRAP-CONTENT\n".to_vec(),
            "the wrapped transaction landed before the mount was handed out"
        );
        let (journal, _) = fs.core.read_journal().expect("the journal");
        assert_eq!(
            u32::from_be_bytes([journal[28], journal[29], journal[30], journal[31]]),
            0,
            "start is checkpointed"
        );
        let w = fs
            .root()
            .create("w2", NodeKind::File, None)
            .expect("create on a bigalloc volume");
        w.write_at(0, &vec![0x5a; 20_000]).expect("write");
        fs.flush_all();
        drop(fs);
        let again = mounted(dev);
        assert_eq!(
            read_all(&*again.root().lookup("w2").expect("w2"), 20_000).len(),
            20_000
        );
    }

    /// §3.93: the cluster unit is derived from both size words, so a 2 KiB
    /// -block volume's 16 KiB cluster (ratio 8) and a 4 KiB-block volume's
    /// 1 MiB cluster (ratio 256) take the same write path as the 1 KiB/16 KiB
    /// pair item 414 measured. Measured with e2fsprogs (probe section M):
    /// `mke2fs -b 2048 -C 16384` leaves `Blockcount: 32` (one 16 KiB unit) and
    /// `-b 4096 -C 1048576` leaves `Blockcount: 2048` (one 1 MiB unit), both
    /// `e2fsck -fn` clean.
    #[test]
    fn a_two_kilobyte_bigalloc_volume_writes_in_clusters() {
        let Ok(path) = std::env::var("MPOS_EXT4_B2K_BIGALLOC_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the 2 KiB bigalloc image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert_eq!(fs.core.block_size(), 2048, "the image's block size");
        assert_eq!(fs.core.sb.blocks_per_cluster(), 8, "16 KiB over 2 KiB");
        assert!(fs.core.writable().is_ok(), "a bigalloc volume takes writes");
        let before = fs.statfs().expect("statfs").bfree;
        assert_eq!(
            read_all(&*fs.root().lookup("g").expect("g"), 22),
            b"two-kilo cluster body\n".to_vec(),
            "the probe's file"
        );
        let grow = fs
            .root()
            .create("grow", NodeKind::File, None)
            .expect("create");
        let ino = grow.metadata().ino as u32;
        let want = vec![0x5a; 40_000];
        assert_eq!(grow.write_at(0, &want), Ok(40_000));
        drop(grow);
        let d = fs.core.read_inode(ino);
        assert_eq!(d.blocks, 96, "three 16 KiB clusters, in 512-byte sectors");
        assert_eq!(
            fs.core.extent_lookup(&d, 0).expect("the extent") % 8,
            0,
            "an extent's start block is cluster-aligned"
        );
        assert_eq!(
            fs.statfs().expect("statfs").bfree,
            before - 24,
            "three clusters of eight blocks"
        );
        assert_eq!(
            read_all(&*fs.root().lookup("grow").expect("grow"), 40_000),
            want
        );
        fs.root().unlink("grow").expect("unlink");
        assert_eq!(
            fs.statfs().expect("statfs").bfree,
            before,
            "all three clusters returned"
        );
        fs.flush_all();
    }

    /// §3.93: a 256-block cluster is still one allocation unit - a write that
    /// fits it takes exactly one, so `i_blocks` is a multiple of 2048 sectors.
    #[test]
    fn a_large_cluster_bigalloc_volume_writes_in_clusters() {
        let Ok(path) = std::env::var("MPOS_EXT4_B4K_1M_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the 1 MiB-cluster image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert_eq!(fs.core.block_size(), 4096, "the image's block size");
        assert_eq!(fs.core.sb.blocks_per_cluster(), 256, "1 MiB over 4 KiB");
        assert!(fs.core.writable().is_ok(), "a bigalloc volume takes writes");
        let before = fs.statfs().expect("statfs").bfree;
        assert_eq!(
            read_all(&*fs.root().lookup("g").expect("g"), 22),
            b"two-kilo cluster body\n".to_vec(),
            "the probe's file"
        );
        let grow = fs
            .root()
            .create("grow", NodeKind::File, None)
            .expect("create");
        let ino = grow.metadata().ino as u32;
        let want = vec![0x6b; 100_000];
        assert_eq!(grow.write_at(0, &want), Ok(100_000));
        drop(grow);
        let d = fs.core.read_inode(ino);
        assert_eq!(d.blocks, 2048, "one 1 MiB cluster, in 512-byte sectors");
        assert_eq!(
            fs.core.extent_lookup(&d, 0).expect("the extent") % 256,
            0,
            "an extent's start block is cluster-aligned"
        );
        assert_eq!(
            fs.statfs().expect("statfs").bfree,
            before - 256,
            "one cluster of 256 blocks"
        );
        assert_eq!(
            read_all(&*fs.root().lookup("grow").expect("grow"), 100_000),
            want
        );
        fs.flush_all();
    }

    /// §3.96: an inode marked `huge_file` counts its `i_blocks` in
    /// **filesystem blocks**, not 512-byte sectors - the same quantity in a
    /// different unit, and the mistake that makes a 4 KiB file read as eight
    /// times its size. Measured with e2fsprogs (probe section P): the flag on a
    /// one-block file makes e2fsck answer `i_blocks 为 8，应为 1`, and `blocks 1`
    /// is clean - so the pin writes one more block through the block map and
    /// requires the record to say 2, not 9 or 16.
    #[test]
    fn a_huge_file_inode_counts_its_blocks_in_filesystem_blocks() {
        let Ok(path) = std::env::var("MPOS_EXT4_HUGE_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the huge_file image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert_eq!(fs.core.block_size(), 4096);
        let h = fs.root().lookup("h").expect("the probe's file");
        assert_eq!(h.metadata().size, 39);
        assert_eq!(
            read_all(&*h, 39),
            b"huge file body, forty bytes of padding\n"
        );
        drop(h);
        let f = fs.root().lookup("h").expect("the file");
        assert_eq!(f.write_at(39, &[0x00u8; 4096]), Ok(4096));
        drop(f);
        fs.flush_all();
        let record = fs.core.inode_record(12).expect("inode 12 is on the volume");
        let data = InodeData::parse(&record);
        assert_eq!(
            data.blocks, 2,
            "a huge_file inode counts filesystem blocks: one before, one more"
        );
        assert_eq!(
            read_all(&*fs.root().lookup("h").expect("the file"), 4135)[..39],
            *b"huge file body, forty bytes of padding\n"
        );
    }

    /// §3.95: the fourth level of a block map is the **triple**-indirect
    /// pointer (`i_block[14]`): 12 direct + 256 + 65 536 blocks before it, so
    /// the first triple-indirect block is logical 65 804 (~64.3 MiB at 1 KiB).
    /// Measured with e2fsprogs (probe section O): a 70 000 000-byte file on a
    /// 1 KiB block-mapped image lands `(65548-65803):…, (TIND):…, (DIND):…,
    /// (IND):…, (65804-66059):…`, `e2fsck -fn` clean; the pin reads across all
    /// four levels and appends through the triple-indirect allocator.
    #[test]
    fn a_block_map_reaches_the_triple_indirect_level() {
        let Ok(path) = std::env::var("MPOS_EXT4_BMAP3_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the triple-indirect image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert_eq!(fs.core.block_size(), 1024);
        let big = fs.root().lookup("big3").expect("the probe's file");
        assert_eq!(big.metadata().size, 70_000_000);
        let want: Vec<u8> = (0..70_000_000usize)
            .map(|i| ((i * 11 + 5) & 0xff) as u8)
            .collect();
        let got = read_all(&*big, 70_000_000);
        // The first byte that needs the triple-indirect pointer is block 65 804.
        assert_eq!(
            &got[65_804 * 1024..],
            &want[65_804 * 1024..],
            "every byte past the double-indirect range, through (TIND)"
        );
        assert_eq!(got, want, "and every byte before it");
        drop(big);
        let f = fs.root().lookup("big3").expect("the file");
        assert_eq!(f.write_at(67_584_000, &vec![0x3c; 4096]), Ok(4096));
        assert_eq!(f.write_at(70_000_000, &vec![0x4d; 4096]), Ok(4096));
        drop(f);
        let mut want2 = want.clone();
        want2[67_584_000..67_588_096].fill(0x3c);
        want2.extend(vec![0x4d; 4096]);
        assert_eq!(
            read_all(&*fs.root().lookup("big3").expect("the file"), 70_004_096),
            want2,
            "a write inside the triple range and an append through it"
        );
        fs.flush_all();
    }

    /// §3.94: a volume without the `extents` feature is a **block map** - the
    /// inode's fifteen words are direct, single-, double- and triple-indirect
    /// pointers - and this driver's read and write paths both take it
    /// (`bmap_lookup`/`bmap_ensure` choose by the inode's extent bit).
    /// Measured with e2fsprogs (probe section N): a 1 200 000-byte file on a
    /// 1 KiB-block block-mapped image is `(0-11):direct, (IND), (12-267),
    /// (DIND), (IND), (268-523), …`, and `e2fsck -fn` is clean; the pin reads
    /// every byte back and appends through the double-indirect path.
    #[test]
    fn a_block_mapped_volume_reads_and_writes_through_indirect_blocks() {
        let Ok(path) = std::env::var("MPOS_EXT4_BMAP_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the block-mapped image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert_eq!(fs.core.block_size(), 1024, "the image's block size");
        let big = fs.root().lookup("big").expect("the probe's file");
        assert_eq!(big.metadata().size, 1_200_000, "the file the probe wrote");
        let want: Vec<u8> = (0..1_200_000usize)
            .map(|i| ((i * 7 + 3) & 0xff) as u8)
            .collect();
        assert_eq!(
            read_all(&*big, 1_200_000),
            want,
            "every byte, through direct, single- and double-indirect blocks"
        );
        drop(big);
        // A write at 300000 lies in the double-indirect region; appending past
        // the end exercises the allocator's double-indirect path too.
        let f = fs.root().lookup("big").expect("the file");
        assert_eq!(f.write_at(300_000, &vec![0x77; 4096]), Ok(4096));
        assert_eq!(f.write_at(1_200_000, &vec![0x66; 4096]), Ok(4096));
        drop(f);
        let mut want2 = want.clone();
        want2[300_000..304_096].fill(0x77);
        want2.extend(vec![0x66; 4096]);
        assert_eq!(
            read_all(&*fs.root().lookup("big").expect("the file"), 1_204_096),
            want2,
            "the written range and the appended block"
        );
        fs.flush_all();
    }

    /// §3.92: an htree root records its entry limit at the same word the
    /// driver compares against, so being one low refused every real index and
    /// made every insert fall back to the linear walk. Measured on the
    /// 9 000-name image `debugfs htree_dump` reports (`Indirect levels: 1`,
    /// root limit 124, node limit 127): the probe walks the tree.
    #[test]
    fn an_indexed_directory_is_probed_against_the_limit_the_format_records() {
        let Ok(path) = std::env::var("MPOS_EXT4_HTREE_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .open(&path)
            .expect("the indexed image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        // Inode 12 is the directory the probe made; its logical block 0 is
        // the index root the walker reads first.
        let dir = fs.core.read_inode(12);
        let walked = fs
            .core
            .dx_probe(&dir, 12, 0xffff_ffff)
            .expect("the index is walked, not treated as foreign");
        let root_disk = fs.core.bmap_lookup(&dir, 0).expect("the root block");
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(root_disk, 0, &mut page);
        let root = dx::DxRoot::parse(&page).expect("an htree root");
        assert_eq!(
            dx::dx_limit(&page, root.entries_at),
            124,
            "the limit a real 1 KiB root records"
        );
        assert_eq!(walked.frames[0].block, 0, "the walk starts at the root");
        assert!(
            fs.core.bmap_lookup(&dir, walked.leaf).is_some(),
            "the leaf the walk names is a block the directory maps"
        );
        let d = fs.root().lookup("d").expect("the directory");
        assert!(d.lookup("f00042").is_ok(), "a name in the index resolves");
    }

    /// The decisive pin for the unsorted-listing bug, on real htree
    /// geometry: two leaves are put out of block order in the index (hash
    /// order says leaf 2 first, leaf 1 second), so a walk in index order
    /// hands back cookies that do not ascend - which is exactly what a large
    /// real directory does to `getdents64`. Before the listing was published
    /// sorted, the syscall's binary search restarted at the first record on
    /// every call and python's start-up listing never ended (measured
    /// 2026-12-04: `getdents64(fd, .., 2048) = 2032` for ever, no REPL).
    #[test]
    fn two_out_of_order_leaves_are_still_listed_in_cookie_order() {
        let Ok(path) = std::env::var("MPOS_EXT4_HTREE_IMG") else {
            return;
        };
        let bytes = std::fs::read(&path).expect("the indexed image");
        let mem = Arc::new(MemDev {
            bytes: RefLock::new(bytes),
        });
        let dev: Arc<dyn BlockDev> = mem.clone();
        let bs = {
            let fs = mounted(dev.clone());
            let dir = fs.core.read_inode(12);
            let root_disk = fs.core.bmap_lookup(&dir, 0).expect("the root block");
            let mut page = alloc::vec![0u8; fs.core.block_size()];
            fs.core.read_bytes(root_disk, 0, &mut page);
            let root = dx::DxRoot::parse(&page).expect("an htree root");
            let at = root.entries_at;
            // Swap the first two children: the index now names the later
            // leaf first, the way hash order does on a real directory.
            let b0 = dx::dx_entry_block(&page, at, 0);
            let b1 = dx::dx_entry_block(&page, at, 1);
            assert_ne!(b0, b1, "the image has two distinct leaves");
            put32(&mut page, at + 4, b1);
            put32(&mut page, at + 12, b0);
            fs.core.stamp_dx_tail(&mut page, at, 12, dir.generation);
            let bs = fs.core.block_size();
            crate::sync::irq::with(|cs| {
                let mut disk = mem.bytes.borrow(cs).borrow_mut();
                let off = root_disk as usize * bs;
                disk[off..off + bs].copy_from_slice(&page);
            });
            bs
        };
        let _ = bs;
        // A fresh mount reads the surgery; the walk must still ascend.
        let fs = mounted(dev.clone());
        let dir = fs.core.read_inode(12);
        let leaves = fs.core.dx_leaf_blocks(&dir, 12).expect("the index walks");
        assert!(
            leaves.windows(2).any(|pair| pair[0] > pair[1]),
            "the fixture really is out of block order: {leaves:?}"
        );
        let entries = fs
            .core
            .dir_entries_positioned(12, &dir)
            .expect("a positioned listing");
        assert!(
            entries.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "cookies must ascend, the walk order is {}",
            leaves.len()
        );
        let mut pos = 0u64;
        let mut steps = 0usize;
        loop {
            let first = entries.partition_point(|(at, _, _)| *at < pos);
            if first >= entries.len() {
                break;
            }
            steps += 1;
            assert!(
                steps <= entries.len(),
                "the walk restarted after {steps} steps"
            );
            pos = entries
                .get(first + 1)
                .map(|(at, _, _)| *at)
                .unwrap_or(u64::MAX);
        }
        assert_eq!(steps, entries.len());
    }

    /// §3.92: a name added to a real indexed directory is written into the
    /// leaf the index names for its hash, not appended past the end of the
    /// linear walk. Before the limit word matched, every insert took the
    /// fallback and the index went stale - the new name was readable but the
    /// index could not find it.
    #[test]
    fn a_name_added_to_an_indexed_directory_is_written_into_the_leaf_the_index_names() {
        let Ok(path) = std::env::var("MPOS_EXT4_HTREE_RW_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the writable indexed image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let name = "zzz-indexed-name";
        let mut dir = fs.core.read_inode(12);
        let root_disk = fs.core.bmap_lookup(&dir, 0).expect("the root block");
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(root_disk, 0, &mut page);
        let root = dx::DxRoot::parse(&page).expect("an htree root");
        let hash = dx_hash_name(
            name.as_bytes(),
            root.hash_version,
            fs.core.sb.hash_seed,
            fs.core.sb.hash_unsigned,
        )
        .expect("a hash");
        let before = fs
            .core
            .dx_probe(&dir, 12, hash)
            .expect("the index is walked");
        let d = fs.root().lookup("d").expect("the directory");
        d.create(name, NodeKind::File, None).expect("create");
        dir = fs.core.read_inode(12);
        let after = fs
            .core
            .dx_probe(&dir, 12, hash)
            .expect("the index is walked");
        assert_eq!(
            after.leaf, before.leaf,
            "the hash still names the same leaf"
        );
        let leaf_disk = fs
            .core
            .bmap_lookup(&dir, after.leaf)
            .expect("the leaf block");
        let mut leaf = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(leaf_disk, 0, &mut leaf);
        assert!(
            dir_find(&leaf, name).is_some(),
            "the entry sits in the leaf the index names for its hash"
        );
        assert!(d.lookup(name).is_ok(), "and the name resolves");
    }

    /// §3.100: a directory index two levels deep - the shape the format's
    /// `largedir` bit names and this driver's `HTREE_MAX_LEVELS` bounds - is
    /// walked through an interior node, not treated as foreign. The image is
    /// probe `probe-ext4-htree.sh` §S: the one-level tree's root entry moved
    /// down into a node the root names, `indirect_levels = 2`.
    #[test]
    fn a_directory_index_two_levels_deep_is_walked() {
        let Ok(path) = std::env::var("MPOS_EXT4_HTREE2_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .open(&path)
            .expect("the two-level image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let dir = fs.core.read_inode(12);
        let root_disk = fs.core.bmap_lookup(&dir, 0).expect("the root block");
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(root_disk, 0, &mut page);
        let root = dx::DxRoot::parse(&page).expect("an htree root");
        assert_eq!(root.indirect_levels, 2, "the image is two levels deep");
        let d = fs.root().lookup("d").expect("the directory");
        for name in ["f00042", "f08999"] {
            assert!(d.lookup(name).is_ok(), "a name in the index resolves");
        }
        let entries = d.read_dir().expect("a listing of the leaves");
        assert_eq!(
            entries.len(),
            9002,
            "9000 names plus `.` and `..` in the leaves the index names"
        );
        assert!(
            entries.iter().any(|e| e.0 == "f08999"),
            "and the last name is in the listing"
        );
    }

    /// §3.100: a name added to a two-level index goes into the leaf the
    /// second level names, and the split writes its entry into that node.
    /// Restored by item 429: item 427's commit lost the test while keeping
    /// §3.100's claim, so the pin existed in the record but not in the tree.
    #[test]
    fn a_name_added_to_a_two_level_index_is_written_into_its_leaf() {
        let Ok(path) = std::env::var("MPOS_EXT4_HTREE2_RW_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the writable two-level image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let name = "zz-depth-two";
        let mut dir = fs.core.read_inode(12);
        let root_disk = fs.core.bmap_lookup(&dir, 0).expect("the root block");
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(root_disk, 0, &mut page);
        let root = dx::DxRoot::parse(&page).expect("an htree root");
        let hash = dx_hash_name(
            name.as_bytes(),
            root.hash_version,
            fs.core.sb.hash_seed,
            fs.core.sb.hash_unsigned,
        )
        .expect("a hash");
        let d = fs.root().lookup("d").expect("the directory");
        d.create(name, NodeKind::File, None).expect("create");
        dir = fs.core.read_inode(12);
        let after = fs
            .core
            .dx_probe(&dir, 12, hash)
            .expect("the index is walked after");
        let leaf_disk = fs
            .core
            .bmap_lookup(&dir, after.leaf)
            .expect("the leaf the index names");
        let mut leaf = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(leaf_disk, 0, &mut leaf);
        assert!(
            dir_find(&leaf, name).is_some(),
            "the entry sits in the leaf the second level names for its hash"
        );
        assert!(d.lookup(name).is_ok(), "and the name resolves");
        assert!(
            fs.core.bmap_lookup(&dir, after.leaf).is_some(),
            "the index entry names a block the directory maps"
        );
        fs.core.flush_all();
    }

    /// §3.104: a full node one level below the root halves, and the node that
    /// names it gains the entry for the new sibling - the "split at two
    /// levels" gap item 425 named. Until item 429 every call of
    /// `dx_split_node` had a one-level tree's root as its parent, so the lift
    /// had no pin; the root itself only fills after 127 such children, which
    /// is the one-to-two-level growth this driver still names.
    #[test]
    fn a_full_node_below_the_root_splits_into_its_parent() {
        let Ok(path) = std::env::var("MPOS_EXT4_HTREE2_RW_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the two-level image to grow");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev.clone());
        let dir = fs.core.read_inode(12);
        let root_disk = fs.core.bmap_lookup(&dir, 0).expect("the root block");
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(root_disk, 0, &mut page);
        let root = dx::DxRoot::parse(&page).expect("an htree root");
        assert_eq!(root.indirect_levels, 2, "the image is two levels deep");
        assert_eq!(
            dx::dx_count(&page, root.entries_at),
            1,
            "one node under the root"
        );
        assert_eq!(
            dx::dx_limit(&page, root.entries_at),
            dx::dx_root_limit(1024, 8, dx::csum_tail(false)),
            "the root's recorded limit is the format's"
        );
        let d = fs.root().lookup("d").expect("the directory");
        for i in 0..8000 {
            let name = alloc::format!("zz{i:05}");
            d.create(&name, NodeKind::File, None)
                .unwrap_or_else(|e| panic!("a create {name}: {e:?}"));
        }
        fs.core.flush_all();
        fs.core.read_bytes(root_disk, 0, &mut page);
        let root = dx::DxRoot::parse(&page).expect("the root after the splits");
        assert_eq!(
            root.indirect_levels, 2,
            "the tree stays two levels deep: the root names a node, that node names nodes"
        );
        assert_eq!(
            dx::dx_count(&page, root.entries_at),
            1,
            "the root still names one node - it fills only after 127 node children"
        );
        assert_eq!(
            dx::dx_limit(&page, root.entries_at),
            dx::dx_root_limit(1024, 8, dx::csum_tail(false)),
            "and its limit is still the root's, not a node's"
        );
        // The node the root names is the frame the leaf splits lifted into.
        // Every split of a full second-level node halves it and files the new
        // node next to it, so this one's count grows; the hashes stay
        // ascending because each entry names its child by the hash of the
        // child's *first* entry (the measured rule: a clean tree's entry for
        // a leaf equals `dx_hash` of that leaf's first name).
        let spine_logical = u64::from(dx::dx_entry_block(&page, root.entries_at, 0));
        let spine_disk = fs
            .core
            .bmap_lookup(&dir, spine_logical)
            .expect("the spine's block");
        let mut spine = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(spine_disk, 0, &mut spine);
        let spine_count = dx::dx_count(&spine, 8);
        assert!(
            spine_count > 2,
            "the spine gained the nodes the splits lifted (count {spine_count})"
        );
        assert_eq!(
            dx::dx_limit(&spine, 8),
            dx::dx_node_limit(1024, dx::csum_tail(false)),
            "a node's recorded limit is the node's"
        );
        let mut previous = 0u32;
        for entry in 1..spine_count {
            let hash = dx::dx_entry_hash(&spine, 8, entry);
            assert!(
                hash > previous,
                "the spine's entry hashes ascend (entry {entry})"
            );
            previous = hash;
            let logical = u64::from(dx::dx_entry_block(&spine, 8, entry));
            let disk = fs
                .core
                .bmap_lookup(&dir, logical)
                .expect("the child node's block");
            let mut child = alloc::vec![0u8; fs.core.block_size()];
            fs.core.read_bytes(disk, 0, &mut child);
            assert_eq!(
                dx::dx_limit(&child, 8),
                dx::dx_node_limit(1024, dx::csum_tail(false)),
                "a child node's recorded limit is the node's"
            );
            let count = dx::dx_count(&child, 8);
            assert!(
                count >= 2 && count <= dx::dx_limit(&child, 8),
                "a child node is a node"
            );
            // The hash on the spine is the child's minimum: the hash of the
            // first dirent of the first leaf the child names.
            let leaf_logical = u64::from(dx::dx_entry_block(&child, 8, 0));
            let leaf_disk = fs
                .core
                .bmap_lookup(&dir, leaf_logical)
                .expect("the first leaf");
            let mut leaf = alloc::vec![0u8; fs.core.block_size()];
            fs.core.read_bytes(leaf_disk, 0, &mut leaf);
            let name_len = leaf[6] as usize;
            let first = crate::vfs::ext4::dx_hash_name(
                &leaf[8..8 + name_len],
                1,
                fs.core.sb.hash_seed,
                fs.core.sb.hash_unsigned,
            )
            .expect("the image's hash version");
            assert_eq!(
                hash, first,
                "the spine names its child by the child's minimum hash"
            );
        }
        let after = mounted(dev);
        let d = after
            .root()
            .lookup("d")
            .expect("the directory still resolves");
        assert_eq!(
            d.read_dir().expect("the listing").len(),
            9002 + 8000,
            "9000 names, `.` and `..`, and the 8000 new names"
        );
        for name in ["f00042", "f08999", "zz00000", "zz07999"] {
            d.lookup(name)
                .unwrap_or_else(|e| panic!("a name {name} in either half resolves: {e:?}"));
        }
    }

    /// §3.102: the first inode taken from a group whose descriptor still says
    /// its inode bitmap and table are uninitialized lays them down - zeroed
    /// bitmap, padding bits set, table zeroed when the descriptor does not
    /// promise it, the flag cleared, the descriptor re-checksummed. `mke2fs`
    /// leaves most groups virgin, and a name pointing into one that still says
    /// so is what e2fsck names (`...但该组被设置了 _INODE_UNINIT 标志。`).
    #[test]
    fn a_write_that_crosses_into_an_uninitialized_inode_group_lays_it_down() {
        let Ok(path) = std::env::var("MPOS_EXT4_UNINIT_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the uninitialized-group image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev.clone());
        let mut virgin = None;
        let mut before_free = 0u64;
        for g in 0..fs.core.groups {
            let group = fs.core.group(g);
            if group.flags & mpos_ext4::superblock::GROUP_INODE_UNINIT != 0 {
                virgin = Some(g);
                break;
            }
            before_free += u64::from(group.free_inodes);
        }
        let virgin = virgin.expect("an image with a virgin inode group");
        assert_eq!(
            fs.core.group(virgin).free_inodes,
            fs.core.sb.inodes_per_group,
            "a virgin group records every inode free"
        );
        for i in 0..before_free {
            let name = alloc::format!("u{i}");
            fs.root().create(&name, NodeKind::File, None).expect("fill");
        }
        let name = alloc::format!("u{before_free}");
        fs.root()
            .create(&name, NodeKind::File, None)
            .expect("cross");
        let group = fs.core.group(virgin);
        assert_eq!(
            group.flags & mpos_ext4::superblock::GROUP_INODE_UNINIT,
            0,
            "the group that served the allocation is no longer virgin"
        );
        assert_eq!(
            group.free_inodes,
            fs.core.sb.inodes_per_group - 1,
            "and its count moved by exactly the one inode taken"
        );
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(group.inode_bitmap, 0, &mut page);
        let ino_len = (fs.core.sb.inodes_per_group as usize).div_ceil(8);
        assert_eq!(page[0], 1, "the taken inode is the group's first bit");
        assert!(
            page[ino_len..].iter().all(|b| *b == 0xff),
            "the bits past inodes_per_group are padding, set"
        );
        fs.core.flush_all();
        let again = mounted(dev);
        assert!(again.root().lookup(&name).is_ok());
    }

    /// §3.104: the first block taken from a group whose descriptor still says
    /// its block bitmap is uninitialized lays the bitmap down - the group's
    /// own metadata marked used, the tail set as padding, the flag cleared,
    /// the descriptor re-checksummed. Without it the allocator's scan finds
    /// bit 0 clear on a virgin bitmap and hands out the group's own bitmap
    /// block as data (`docs/notes/` §3.104 measured the layout: 514 bits for
    /// the local metadata on a 1 KiB volume, 772 with a backup).
    #[test]
    fn a_write_that_crosses_into_an_uninitialized_group_lays_its_bitmap_down() {
        let Ok(path) = std::env::var("MPOS_EXT4_BLOCK_UNINIT_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the block-uninitialized-group image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev.clone());
        // The libtest registration runs this test twice on one image; a name
        // left by the first pass is removed so the second starts where the
        // probe made it start.
        let _ = fs.root().unlink("fill");
        let mut virgin = None;
        let mut before = 0u64;
        for g in 0..fs.core.groups {
            let group = fs.core.group(g);
            if group.flags & mpos_ext4::superblock::GROUP_BLOCK_UNINIT != 0 {
                virgin = Some(g);
                break;
            }
            before += u64::from(group.free_blocks);
        }
        let virgin = virgin.expect("an image with a virgin block bitmap");
        let group = fs.core.group(virgin);
        assert_eq!(
            u64::from(group.free_blocks) + 514,
            u64::from(fs.core.sb.blocks_per_group),
            "a virgin group records every block it can hand out free - its own 514 metadata blocks are already excluded from the count ({})",
            group.free_blocks
        );
        // One block past the groups already initialized takes the first block
        // from the virgin one.
        let fill = (before as usize + 1) * 1024;
        let bytes: alloc::vec::Vec<u8> = (0..fill).map(|i| (i * 7 + 3) as u8).collect();
        let f = fs
            .root()
            .create("fill", NodeKind::File, None)
            .expect("create");
        f.write_at(0, &bytes).expect("fill the earlier groups");
        let ino = f
            .as_any()
            .downcast_ref::<Ext4Ino>()
            .expect("an ext4 inode")
            .ino;
        let data = fs.core.read_inode(ino);
        let last = fs
            .core
            .extent_lookup(&data, before)
            .expect("the crossing block");
        let group = fs.core.group(virgin);
        assert_eq!(
            group.flags & mpos_ext4::superblock::GROUP_BLOCK_UNINIT,
            0,
            "the group that served the allocation is no longer virgin"
        );
        assert_eq!(
            last,
            fs.core.sb.first_data_block as u64
                + u64::from(virgin) * u64::from(fs.core.sb.blocks_per_group)
                + 514,
            "the first data block is past the 514 blocks the bitmap now marks"
        );
        assert_eq!(
            group.free_blocks,
            fs.core.sb.blocks_per_group - 514 - 1,
            "the count moves by the block taken, not by the metadata it hid"
        );
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(group.block_bitmap, 0, &mut page);
        assert_eq!(
            &page[..64],
            &[0xffu8; 64],
            "the group's own metadata is now marked used"
        );
        assert_eq!(page[64] & 0b11, 0b11, "the last two of the 514 bits");
        assert_eq!(
            page[64] & 0b1111_1000,
            0,
            "and the data bits past the block handed out are free"
        );
        assert_eq!(
            page[64] & 0b100,
            0b100,
            "the crossing block is the group's first data bit"
        );
        if virgin + 1 == fs.core.groups {
            assert_eq!(
                page[1023] & 0x80,
                0x80,
                "the padding bit past the volume's last block is set"
            );
        } else {
            assert_eq!(
                page[1023] & 0x80,
                0,
                "a full group has no padding bit to set"
            );
        }
        fs.core.flush_all();
        let again = mounted(dev);
        let f = again.root().lookup("fill").expect("the filled file");
        let mut back = alloc::vec![0u8; fill];
        f.read_at(0, &mut back).expect("read the fill back");
        assert_eq!(back, bytes, "the crossing write reads back");
    }

    /// §3.101: an indexed directory on a `metadata_csum` volume spends eight
    /// tail bytes of every index block on the index's own checksum, so the
    /// root's limit is 123 and a node's 126. The walk has to compare against
    /// those, not the 124/127 a `^metadata_csum` volume records, or every
    /// real index reads as foreign. Probe `probe-ext4-htree.sh` §3.101.
    ///
    /// Restored by item 430: item 426's commit lost this test while keeping
    /// §3.101's claim about it, so the pin existed in the record but not in
    /// the tree.
    #[test]
    fn a_metadata_csum_index_is_walked_to_its_leaves() {
        let Ok(path) = std::env::var("MPOS_EXT4_HTREE_CSUM_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .open(&path)
            .expect("the metadata_csum image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let dir = fs.core.read_inode(12);
        let root_disk = fs.core.bmap_lookup(&dir, 0).expect("the root block");
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(root_disk, 0, &mut page);
        let root = dx::DxRoot::parse(&page).expect("an htree root");
        assert_eq!(root.indirect_levels, 1, "the image is one level deep");
        assert_eq!(
            dx::dx_root_limit(
                fs.core.block_size(),
                root.entries_at - 24,
                dx::csum_tail(true)
            ),
            123,
            "the root spends eight bytes on its dx_tail"
        );
        assert_eq!(
            dx::dx_node_limit(fs.core.block_size(), dx::csum_tail(true)),
            126,
            "and so does every node"
        );
        let d = fs.root().lookup("d").expect("the directory");
        for name in ["f0042", "f8999"] {
            let r = d.lookup(name);
            assert!(
                r.is_ok(),
                "a name in the index resolves ({name}: {:?})",
                r.err()
            );
        }
        let entries = d.read_dir().expect("a listing of the leaves");
        assert_eq!(
            entries.len(),
            9002,
            "9000 names plus `.` and `..` in the leaves the index names"
        );
    }

    /// §3.105: the same volume with a second index level - root -> node ->
    /// leaves - is walked through its interior node, and the limits it
    /// carries are the checksummed ones all the way down. Probe
    /// `probe-ext4-htree.sh` §3.105 wraps §3.101's image by hand (the format
    /// cannot be built this way from names alone at 9000 entries).
    #[test]
    fn a_two_level_index_on_a_metadata_csum_volume_is_walked() {
        let Ok(path) = std::env::var("MPOS_EXT4_HTREE_CSUM2_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .open(&path)
            .expect("the two-level metadata_csum image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let dir = fs.core.read_inode(12);
        let root_disk = fs.core.bmap_lookup(&dir, 0).expect("the root block");
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(root_disk, 0, &mut page);
        let root = dx::DxRoot::parse(&page).expect("an htree root");
        assert_eq!(root.indirect_levels, 2, "the image is two levels deep");
        assert_eq!(
            dx::dx_count(&page, root.entries_at),
            1,
            "the root names one node"
        );
        let spine = fs.core.bmap_lookup(
            &dir,
            u64::from(dx::dx_entry_block(&page, root.entries_at, 0)),
        );
        let spine_disk = spine.expect("the spine block");
        let mut spine_page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(spine_disk, 0, &mut spine_page);
        assert_eq!(
            dx::dx_limit(&spine_page, crate::vfs::ext4::dirent::DIRENT_HEADER),
            126,
            "a checksummed node keeps its eight-byte tail"
        );
        let d = fs.root().lookup("d").expect("the directory");
        for name in ["f0042", "f8999"] {
            assert!(d.lookup(name).is_ok(), "a name two levels down resolves");
        }
        let entries = d.read_dir().expect("a listing of the leaves");
        assert_eq!(entries.len(), 9002, "the same names as the one-level tree");
    }

    /// §3.105: filling hash leaves under a full spine splits the spine into
    /// its parent on a `metadata_csum` volume too - the spine grows a child,
    /// both the new node and the root entries carry their dx_tails, and the
    /// extent and inode checksums are restamped for every block the split
    /// appends. Probe `probe-ext4-htree.sh` §3.105 builds the image (the
    /// format needs ~9000 names, then a hand-wrapped second level, then this
    /// test fills it).
    #[test]
    fn a_split_toward_a_two_level_metadata_csum_index_stamps_its_tails() {
        let Ok(path) = std::env::var("MPOS_EXT4_HTREE_CSUM2_RW_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the writable two-level metadata_csum image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev.clone());
        let d = fs.root().lookup("d").expect("the directory");
        for i in 0..8000 {
            let name = alloc::format!("zz000{i:02}");
            d.create(&name, NodeKind::File, None)
                .expect("a name that fills hash leaves");
        }
        let entries = d.read_dir().expect("a listing after the splits");
        assert_eq!(entries.len(), 17002, "9000 names, `.`, `..`, and 8000 more");
        let dir = fs.core.read_inode(12);
        let root_disk = fs.core.bmap_lookup(&dir, 0).expect("the root block");
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(root_disk, 0, &mut page);
        let root = dx::DxRoot::parse(&page).expect("an htree root");
        assert_eq!(root.indirect_levels, 2, "the tree is still two levels");
        assert_eq!(
            dx::dx_count(&page, root.entries_at),
            1,
            "and the root still names the spine"
        );
        let spine_disk = fs
            .core
            .bmap_lookup(
                &dir,
                u64::from(dx::dx_entry_block(&page, root.entries_at, 0)),
            )
            .expect("the spine block");
        let mut spine_page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(spine_disk, 0, &mut spine_page);
        assert!(
            dx::dx_count(&spine_page, crate::vfs::ext4::dirent::DIRENT_HEADER) > 2,
            "the spine grew by a child: count {}",
            dx::dx_count(&spine_page, crate::vfs::ext4::dirent::DIRENT_HEADER)
        );
        assert_eq!(
            dx::dx_limit(&spine_page, crate::vfs::ext4::dirent::DIRENT_HEADER),
            126,
            "with the checksummed limit"
        );
        for name in ["f0042", "f8999", "zz00000", "zz0007999"] {
            let r = d.lookup(name);
            assert!(
                r.is_ok(),
                "a name on either side resolves ({name}: {:?})",
                r.err()
            );
        }
        fs.core.flush_all();
        let again = mounted(dev);
        let d = again.root().lookup("d").expect("the directory again");
        assert_eq!(
            d.read_dir().expect("a listing after a remount").len(),
            17002,
            "the written image reads back"
        );
    }

    /// §3.107: a virgin group of a `bigalloc` volume is laid down in the unit
    /// its bitmap counts - clusters. `mke2fs` leaves most groups on a 1 KiB /
    /// 16 KiB-cluster volume `_BLOCK_UNINIT` (descriptor free already net of
    /// the 129 clusters this group's bitmap, inode bitmap and 2048-block inode
    /// table touch); `alloc_block` used to skip such a group entirely, so the
    /// first allocation that should land in one walked past it into the next
    /// initialised group - the fixture is filled to exactly that boundary
    /// (`build/xprobe-bbu/nf2-fill.img`, probe section T).
    #[test]
    fn a_bigalloc_volume_lays_a_virgin_groups_bitmap_down_in_clusters() {
        let Some(path) = std::env::var_os("MPOS_EXT4_BIGALLOC_UNINIT_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the filled bigalloc image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let again = dev.clone();
        let fs = mounted(dev);
        assert!(fs.core.writable().is_ok(), "bigalloc takes writes");
        assert_eq!(fs.core.sb.blocks_per_cluster(), 16, "a 16 KiB cluster");
        let group_start = |g: u32| {
            fs.core.sb.first_data_block as u64 + g as u64 * fs.core.sb.blocks_per_group as u64
        };
        // The fixture is filled to leave a handful of clusters in group 1 and
        // group 2 virgin (the probe fills it from the free counts it reads).
        let left = fs.core.group(1).free_blocks;
        assert!(
            left > 0 && left < 64,
            "group 1 is nearly full: {left} clusters"
        );
        assert_ne!(fs.core.group(2).flags & GROUP_BLOCK_UNINIT, 0);
        let fill = fs
            .root()
            .create("fill", NodeKind::File, None)
            .expect("create");
        fill.write_at(0, &alloc::vec![0x41u8; left as usize * 16384])
            .expect("fill the last clusters");
        fs.flush_all();
        assert_eq!(fs.core.group(1).free_blocks, 0, "group 1 has nothing left");
        // The next allocation has nowhere to go but group 2, which no write has
        // touched: the driver must lay its bitmap down before taking a cluster.
        let next = fs
            .root()
            .create("next", NodeKind::File, None)
            .expect("create");
        next.write_at(0, &[0x42u8; 1])
            .expect("write into the virgin group");
        fs.flush_all();
        let data = fs.core.read_inode(
            next.as_any()
                .downcast_ref::<Ext4Ino>()
                .expect("an ext4 node")
                .ino,
        );
        let first = fs
            .core
            .extent_lookup(&data, 0)
            .expect("the cluster is mapped");
        assert!(
            (group_start(2)..group_start(3)).contains(&first),
            "the first allocation in group 2 comes from group 2, not group 3: {first}"
        );
        assert_eq!(
            fs.core.group(2).flags & GROUP_BLOCK_UNINIT,
            0,
            "the group is no longer virgin"
        );
        assert_eq!(fs.core.group(2).free_blocks, 8062, "one cluster was taken");
        assert_eq!(read_all(&*next, 1), b"B".to_vec(), "the byte was written");
        drop(fs);
        let again = mounted(again);
        assert_eq!(
            read_all(&*again.root().lookup("next").expect("next"), 1),
            b"B".to_vec()
        );
    }

    /// §3.106: an index page whose `dx_tail` disagrees with its bytes names a
    /// leaf no hash can be trusted to point at, so a lookup refuses it with
    /// `EUCLEAN` - and the refusal comes from the tail, not from the leaf
    /// fold, because the index page is never handed to `dir_page`.
    #[test]
    fn a_directory_index_whose_tail_disagrees_is_refused() {
        let Ok(path) = std::env::var("MPOS_EXT4_HTREE_CSUM_BAD_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the corrupted metadata_csum image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let d = fs.root().lookup("d").expect("the directory");
        // The probe image is clean: the index tail it carries is the one
        // e2fsprogs wrote, so the name resolves before the corruption below.
        assert!(d.lookup("f0042").is_ok(), "the clean index names its leaf");
        let dir = fs.core.read_inode(12);
        let root = fs.core.bmap_lookup(&dir, 0).expect("the root block");
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(root, 0, &mut page);
        let tail = 32 + dx::dx_limit(&page, 32) * 8;
        // One bit of the stored `dt_checksum` is enough: the fold seeds from
        // the directory's inode and generation, so a reader that checks it
        // cannot mistake this page for a tree.
        page[tail + 4] ^= 0x01;
        fs.core.write_bytes(root, 0, &page);
        let r = d.lookup("f0042");
        match r {
            Err(crate::vfs::VfsError::Unclean) => {}
            Err(e) => panic!("a wrong index tail is EUCLEAN, not {e:?}"),
            Ok(_) => panic!("a checksummed index with a wrong tail is not walked"),
        }
    }

    /// §3.101: a name added to a `metadata_csum` indexed directory goes
    /// through the index (the leaf the hash names), and the split writes the
    /// leaf trailer the leaf fold describes while the index keeps its own.
    #[test]
    fn a_name_added_to_a_metadata_csum_index_lands_in_its_leaf() {
        let Ok(path) = std::env::var("MPOS_EXT4_HTREE_CSUM_RW_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the writable metadata_csum image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev.clone());
        let d = fs.root().lookup("d").expect("the directory");
        let name = "zz-meta-csum";
        d.create(name, NodeKind::File, None).expect("create");
        assert!(d.lookup(name).is_ok(), "the new name resolves");
        let entries = d.read_dir().expect("a listing after the create");
        assert_eq!(
            entries.len(),
            9003,
            "9000 names, `.`, `..`, and the new one"
        );
        // Fill the hash leaves until the tree has to split one, so the write
        // path stamps both a leaf trailer and the index's own `dx_tail` on a
        // metadata_csum volume (§3.101).
        for i in 0..6000 {
            let more = alloc::format!("zz-meta-{i:03}");
            d.create(&more, NodeKind::File, None)
                .expect("create a splitter");
        }
        let entries = d.read_dir().expect("a listing after the splitters");
        assert_eq!(
            entries.len(),
            15003,
            "9000 names, `.`, `..`, the probe and 6000 splitters"
        );
        fs.core.flush_all();
        let again = mounted(dev);
        let d = again
            .root()
            .lookup("d")
            .expect("the directory after a remount");
        assert_eq!(
            d.read_dir().expect("the written image reads back").len(),
            15003,
            "every splitter is on the medium"
        );
    }

    /// §3.87: a symlink writes the link inode's record (and, for a long
    /// target, its data block) and the directory entry that names it as one
    /// transaction - measured torn shapes are the same two §3.84 classes
    /// (`独立的 inode` for a record without a name, `含有已删除或未使用的
    /// inode` for a name without a record).
    #[test]
    fn a_symlink_is_one_journal_transaction() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        let before = journal_super(&dev);
        let link = fs.root().symlink("ln", "target/one").expect("symlink ln");
        assert_eq!(link.metadata().ino, 13);
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(after.1, 0);
        assert_eq!(
            after.0,
            before.0 + 1,
            "one transaction for the record and the name (before {before:?}, after {after:?})"
        );
        drop(link);
        fs.flush_all();
        drop(fs);
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        assert_eq!(
            fs.root()
                .lookup("ln")
                .expect("the name")
                .readlink()
                .expect("readlink"),
            "target/one"
        );
    }

    /// §3.87: every device-write point of a symlink, frozen and remounted: the
    /// name is present iff inode 13 is an allocated record, and a present link
    /// still reads its target.
    #[test]
    fn a_crash_in_a_symlink_leaves_the_name_and_its_inode_together() {
        let clean = roomy_journaled_volume();
        let fs = mounted(clean.clone() as Arc<dyn BlockDev>);
        fs.root().symlink("ln", "target/one").expect("symlink ln");
        fs.flush_all();
        drop(fs);
        for n in crash_points(16) {
            let dev = Arc::new(CrashingDev {
                inner: roomy_journaled_volume(),
                writes: AtomicUsize::new(0),
                crash_after: n,
            });
            let fs = mounted(dev.clone());
            fs.root().symlink("ln", "target/one").expect("symlink ln");
            fs.flush_all();
            drop(fs);
            let fs = mounted(dev.inner.clone() as Arc<dyn BlockDev>);
            let present = fs.root().lookup("ln");
            let fresh = fs.core.read_inode(13);
            let allocated = fresh.mode != 0 && fresh.links != 0;
            match present {
                Ok(link) => {
                    assert!(allocated, "crash after {n}: a name that reads");
                    assert_eq!(link.readlink().expect("readlink"), "target/one");
                }
                Err(VfsError::NoEntry) => {
                    assert!(!allocated, "crash after {n}: no name, an allocation");
                }
                Err(other) => panic!("crash after {n}: unexpected {other:?}"),
            }
        }
    }

    /// §3.86: an `O_TMPFILE` inode is born with no name; the record, its
    /// bitmap bit and the group/superblock counts are one transaction, so a
    /// crash leaves a whole unnamed inode or no allocation - the checker shape
    /// `独立的 inode` is a record with a bitmap bit, and either both are there
    /// or neither is.
    #[test]
    fn a_create_tmpfile_is_one_journal_transaction() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        let before = journal_super(&dev);
        let tmp = fs.root().create_tmpfile().expect("tmpfile");
        assert_eq!(tmp.metadata().ino, 13);
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(after.1, 0);
        assert_eq!(
            after.0,
            before.0 + 1,
            "one transaction for the record, its bitmap bit and the counts (before {before:?}, after {after:?})"
        );
        drop(tmp);
        fs.flush_all();
        drop(fs);
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        let record = InodeData::parse(&fs.core.inode_record(13).expect("the record"));
        assert_ne!(record.mode, 0);
        assert_eq!(record.links, 0, "an unnamed inode lives by no name");
    }

    /// The inode bitmap's bit for `ino`, straight off the fixture's disk.
    fn inode_bit(dev: &MemDev, ino: u32) -> bool {
        crate::sync::irq::with(|cs| {
            let guard = dev.bytes.borrow(cs).borrow();
            let disk = &*guard;
            let byte = u32::from_le_bytes([
                disk[2048 + 4],
                disk[2048 + 5],
                disk[2048 + 6],
                disk[2048 + 7],
            ]) as u64;
            let bitmap = byte * 1024;
            let at = bitmap as usize + (ino as usize - 1) / 8;
            disk[at] & (1 << ((ino - 1) % 8)) != 0
        })
    }

    #[test]
    fn a_crash_in_a_create_tmpfile_leaves_it_whole_or_absent() {
        for n in crash_points(12) {
            let dev = Arc::new(CrashingDev {
                inner: roomy_journaled_volume(),
                writes: AtomicUsize::new(0),
                crash_after: n,
            });
            let fs = mounted(dev.clone());
            let tmp = fs.root().create_tmpfile().expect("tmpfile");
            tmp.write_at(0, b"TMP").expect("write");
            fs.flush_all();
            drop(tmp);
            drop(fs);
            let inner: &MemDev = &dev.inner;
            let fs = mounted(dev.inner.clone() as Arc<dyn BlockDev>);
            let fresh = fs.core.read_inode(13);
            let allocated = fresh.mode != 0;
            let bit = inode_bit(inner, 13);
            if allocated != bit {
                panic!(
                    "crash after {n} writes left record={allocated} bitmap={bit}: an O_TMPFILE inode is one transaction"
                );
            }
            if allocated {
                assert_eq!(fresh.links, 0, "a whole unnamed inode has no links");
            }
        }
    }

    /// §3.85: an rmdir takes the name, the parent's count, the child's record
    /// and the child's own directory block and bitmaps apart in one
    /// transaction. Measured torn states (checker `e2fsck -fn`): the name gone
    /// with the child still allocated reads `未被连接的目录 inode 12（之前位于
    /// /???）`, `... (12) 中的 ".." 为 / (2)，应为 <NULL inode> (0)。`,
    /// `Inode 12 的引用计数为 2，应为 1。`; the name alive naming a freed
    /// inode reads `位于 / (2) 的项 "d" 含有已删除或未使用的 inode 12` and
    /// `Inode 2 的引用计数为 4，应为 3。`.
    #[test]
    fn an_rmdir_is_one_journal_transaction() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        let link_count = |fs: &Ext4Fs, ino: u32| fs.core.read_inode(ino).links;
        let root_before = link_count(&fs, 2);
        let dir = fs
            .root()
            .create("rd", NodeKind::Dir, None)
            .expect("create rd");
        fs.flush_all();
        let ino = dir.metadata().ino as u32;
        assert_eq!(link_count(&fs, 2), root_before + 1);
        drop(dir);
        let before = journal_super(&dev);
        fs.root().rmdir("rd").expect("rmdir rd");
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(after.1, 0);
        assert_eq!(
            after.0,
            before.0 + 1,
            "one transaction for the name, the count, the record and the bitmaps (before {before:?}, after {after:?})"
        );
        drop(fs);
        let fs = mounted(dev.clone());
        assert_eq!(fs.root().lookup("rd").err(), Some(VfsError::NoEntry));
        let record = InodeData::parse(&fs.core.inode_record(ino).expect("the record"));
        assert_eq!(record.links, 0);
        assert_eq!(link_count(&fs, 2), root_before);
    }

    /// §3.127: the commit point is durable only after the log's data is.
    ///
    /// The crash-prefix pins replay one issue order; they cannot see a device
    /// that is free to reorder writes inside an unflushed window, which is
    /// exactly the freedom a write-back cache (QEMU's disk, a real disk) has.
    /// What makes the transaction safe under that freedom is the sequence of
    /// *flushes*: the journal superblock naming the transaction (`s_start`
    /// non-zero) is issued only after a flush of the descriptor, its data and
    /// the commit block, and the home blocks only after a flush of the
    /// superblock. The old writer dirtied every block and let one cache-scan
    /// pass write them, so no such flush existed.
    #[test]
    fn a_journal_transaction_flushes_its_data_before_it_names_the_log() {
        let inner = roomy_journaled_volume();
        let dev = Arc::new(RecordingDev::new(inner));
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        fs.root()
            .create("rd", NodeKind::Dir, None)
            .expect("create rd");
        fs.flush_all();
        // The window under test is the rmdir's own transaction.
        dev.take();
        fs.root().rmdir("rd").expect("rmdir rd");
        fs.flush_all();
        let events = dev.take();

        // The fixture's journal is blocks 100..=119: 100 is the journal
        // superblock, 101 the descriptor, 102.. the data, then the commit.
        let log_first = 100u64 * 1024;
        let log_last = 120u64 * 1024;
        let in_log = |offset: u64| (log_first..log_last).contains(&offset);
        let is_head =
            |event: &Event| matches!(event, Event::Write { offset, .. } if *offset == log_first);
        // `s_start` at 28..32 is the commit point: non-zero means the log
        // names the transaction.
        let start_of = |event: &Event| match event {
            Event::Write { head, .. } if head.len() >= 32 => {
                u32::from_be_bytes([head[28], head[29], head[30], head[31]])
            }
            _ => 0,
        };
        let commit = events
            .iter()
            .position(|event| is_head(event) && start_of(event) != 0)
            .expect("the transaction names itself in the journal superblock");
        let flush_before = events[..commit]
            .iter()
            .rposition(|event| *event == Event::Flush)
            .expect("a flush before the commit point");
        let last_log_write = events[..commit]
            .iter()
            .rposition(|event| match event {
                Event::Write { offset, .. } => in_log(*offset) && *offset != log_first,
                Event::Flush => false,
            })
            .expect("the descriptor, data and commit block reached the log");
        assert!(
            last_log_write < flush_before,
            "the commit point (event {commit}) was issued before the log's data was flushed (last log write {last_log_write}, last flush {flush_before})"
        );
        // The home blocks are written only after the commit point is durable.
        let first_home = events[commit + 1..]
            .iter()
            .position(|event| match event {
                Event::Write { offset, .. } => !in_log(*offset),
                Event::Flush => false,
            })
            .map(|at| commit + 1 + at)
            .expect("the transaction applies its home blocks");
        assert!(
            events[commit + 1..first_home]
                .iter()
                .any(|event| *event == Event::Flush),
            "home block {first_home} was written before the commit point was flushed"
        );
        // And the log is declared clean afterwards, once the home blocks are
        // durable.
        let checkpoint = events[first_home..]
            .iter()
            .position(|event| is_head(event) && start_of(event) == 0)
            .map(|at| first_home + at)
            .expect("the log is checkpointed");
        let last_home = events[..checkpoint]
            .iter()
            .rposition(|event| match event {
                Event::Write { offset, .. } => !in_log(*offset),
                Event::Flush => false,
            })
            .expect("home blocks");
        assert!(
            events[last_home..checkpoint]
                .iter()
                .any(|event| *event == Event::Flush),
            "the log was declared clean before its home blocks were flushed"
        );
    }

    /// §3.127: an operation's edits are its own map, not the cache's dirty set.
    ///
    /// A write-back pass running beside a multi-block operation is exactly the
    /// torn commit the journal exists to prevent: it can send the inode-free
    /// block without the directory block that removed the name. The map takes
    /// the edits out of the flusher's reach, so no pass can commit a subset,
    /// and the remount at the end proves one transaction carried them.
    #[test]
    fn an_operation_holds_its_blocks_out_of_the_write_back_set() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        fs.flush_all();
        let block = 90u64;
        let at = block as usize * 1024;
        let before = fs.core.cached_block(block, |page| page[..8].to_vec());
        let on_disk = |dev: &MemDev| {
            crate::sync::irq::with(|cs| dev.bytes.borrow(cs).borrow()[at..at + 8].to_vec())
        };
        assert_eq!(on_disk(&dev), before);
        fs.core.begin_operation();
        fs.core.write_bytes(block, 0, b"op-bytes");
        // Nothing of the operation is in the dirty set, so even the widest
        // pass (`flush_all`) has nothing of it to send.
        assert_eq!(fs.core.with_cache(|cache| cache.dirty_len()), 0);
        fs.core.flush_all();
        assert_eq!(
            on_disk(&dev),
            before,
            "a write-back pass sent an operation's block before its transaction"
        );
        // The owner reads its own bytes even if the way was evicted and would
        // refill with the medium's older copy.
        assert!(fs.core.has_operation_block(block));
        fs.core.with_cache_mut(|cache| cache.evict_for_test(block));
        assert_eq!(
            fs.core.cached_block(block, |page| page[..8].to_vec()),
            b"op-bytes",
            "the operation's own read fell back to the medium"
        );
        // A second edit builds on the first, not on the medium.
        fs.core.write_bytes(block, 8, b"second");
        assert!(fs.core.end_operation());
        drop(fs);
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        assert_eq!(
            fs.core.cached_block(block, |page| page[..14].to_vec()),
            b"op-bytessecond",
            "both edits are one committed block after a remount"
        );
    }

    /// §3.127: a nested operation only deepens the hold; the outermost close is
    /// the one that commits, and the inner one must not ship half the set.
    #[test]
    fn a_nested_operation_commits_once() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        fs.flush_all();
        let block = 90u64;
        let at = block as usize * 1024;
        let before = journal_super(&dev);
        fs.core.begin_operation();
        fs.core.begin_operation();
        fs.core.write_bytes(block, 0, b"nested!!");
        assert!(
            fs.core.end_operation(),
            "closing the inner operation leaves the outer one open"
        );
        assert_eq!(
            crate::sync::irq::with(|cs| dev.bytes.borrow(cs).borrow()[at..at + 8].to_vec()),
            [0u8; 8],
            "the inner close committed the operation's edits"
        );
        assert!(fs.core.end_operation());
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(
            after.0,
            before.0 + 1,
            "the nested pair is one transaction (before {before:?}, after {after:?})"
        );
        assert_eq!(after.1, 0);
        assert_eq!(
            fs.core.cached_block(block, |page| page[..8].to_vec()),
            b"nested!!"
        );
    }

    /// §3.127: a set wider than the log goes as several committed transactions.
    ///
    /// The log's free range bounds one transaction, not one operation. A large
    /// `unlink` frees a bitmap block per group and every extent leaf it can
    /// reach, so a set that had to be one transaction would need a log as wide
    /// as the file. Each prefix is still the crash-safe half (the name before
    /// the inode, the inode before its blocks), so the set goes as a sequence
    /// of committed transactions and every block lands.
    #[test]
    fn a_set_wider_than_the_log_goes_as_committed_prefixes() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        fs.flush_all();
        let before = journal_super(&dev);
        // The fixture's log holds 17 home blocks per transaction (20 blocks,
        // `s_first` 1, less the descriptor and the commit). Thirty blocks
        // therefore cannot be one transaction, and the fixture's free range
        // (14..=99) is wide enough to name them.
        let claims: OperationEdits = (0..30u64)
            .map(|i| {
                let mut page = alloc::vec![0u8; 1024];
                page[..4].copy_from_slice(&(i as u32 + 1).to_be_bytes());
                (14 + i, page)
            })
            .collect();
        assert!(
            fs.core.commit_edits(claims),
            "every block went through the log"
        );
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(
            after.0,
            before.0 + 2,
            "thirty blocks are two committed transactions (before {before:?}, after {after:?})"
        );
        assert_eq!(after.1, 0, "the log is checkpointed");
        drop(fs);
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        for i in 0..30u64 {
            let mut got = [0u8; 4];
            fs.core.read_bytes(14 + i, 0, &mut got);
            assert_eq!(
                got,
                (i as u32 + 1).to_be_bytes(),
                "block {} did not survive the split",
                14 + i
            );
        }
    }

    /// §3.127: an operation that outgrows its memory bound commits a prefix and
    /// keeps going, and both halves are on the medium afterwards.
    #[test]
    fn an_operation_split_by_its_memory_bound_keeps_both_halves() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        fs.flush_all();
        let before = journal_super(&dev);
        fs.core.begin_operation();
        fs.core.write_bytes(90, 0, b"first");
        fs.core.commit_open_operation();
        let prefix = journal_super(&dev);
        assert_ne!(
            prefix.1, 0,
            "the prefix is a committed transaction in the log before the operation ends"
        );
        fs.core.write_bytes(91, 0, b"second");
        assert!(fs.core.end_operation());
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(
            after.0,
            before.0 + 2,
            "the prefix and the remainder are two transactions (before {before:?}, after {after:?})"
        );
        drop(fs);
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        assert_eq!(
            fs.core.cached_block(90, |page| page[..5].to_vec()),
            b"first"
        );
        assert_eq!(
            fs.core.cached_block(91, |page| page[..6].to_vec()),
            b"second"
        );
    }

    /// §3.128: a journal whose tags are 64-bit wide takes a transaction in
    /// that width - the shape the installed image's `mke2fs` journal declares -
    /// instead of falling back to direct writes. The descriptor in the log is
    /// read back with `wide_tags`, so the writer and the replay agree on the
    /// shape the superblock names.
    #[test]
    fn a_wide_tag_journal_takes_a_transaction_instead_of_writing_directly() {
        let dev = roomy_journaled_volume_wide();
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        fs.flush_all();
        let before = journal_super(&dev);
        let mut page = alloc::vec![0u8; 1024];
        page[..5].copy_from_slice(b"wide!");
        let claims = vec![(90u64, page)];
        assert!(
            fs.core.commit_edits(claims),
            "a wide-tag journal takes the transaction"
        );
        fs.core.checkpoint_pending();
        let after = journal_super(&dev);
        assert_eq!(
            after,
            (before.0 + 1, 0),
            "one committed transaction, checkpointed (before {before:?}, after {after:?})"
        );
        // The descriptor at log block 1 (physical 101: the journal file starts
        // at block 100) is the width the superblock names, and it names the
        // block the transaction claimed.
        let uuid = fs.core.sb.uuid;
        let descriptor = crate::sync::irq::with(|cs| {
            dev.bytes.borrow(cs).borrow()[101 * 1024..][..1024].to_vec()
        });
        let read = mpos_ext4::journal::descriptor_tags(&descriptor, &uuid, true)
            .expect("a wide descriptor");
        assert_eq!(read.sequence, before.0);
        assert_eq!(read.tags.len(), 1);
        assert_eq!(read.tags[0].block, 90);
        assert_eq!(
            crate::sync::irq::with(|cs| dev.bytes.borrow(cs).borrow()[90 * 1024..][..5].to_vec()),
            b"wide!",
            "the transaction reached its home block"
        );
    }

    /// §3.127: a block whose own first word is the journal magic is stored in
    /// the log with that word **zeroed**, so a scanner walking a torn tail
    /// cannot read the payload as a descriptor - and replay restores it.
    ///
    /// This is the measured e2fsprogs encoding (§3.58): the tag's `ESCAPE`
    /// flag means "the first word was removed because it was the magic", not
    /// "the first word is still the magic". Writing the magic into the log
    /// defeats the flag's only purpose; a crash between the descriptor and the
    /// commit would leave a data block a recovery scan could take for the next
    /// transaction.
    #[test]
    fn an_escaped_log_block_hides_the_magic_and_replay_puts_it_back() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        fs.flush_all();
        let magic = mpos_ext4::journal::MAGIC.to_be_bytes();
        let mut page = alloc::vec![0x5au8; 1024];
        page[..4].copy_from_slice(&magic);
        page[4..8].copy_from_slice(b"tail");
        assert!(fs.core.commit_edits(vec![(90u64, page.clone())]));
        // `s_first` = 1 names the descriptor (whose own magic is expected), so
        // the transaction's first *data* block is log block 2, physical 102 in
        // this fixture where the journal file starts at block 100.
        let logged =
            crate::sync::irq::with(|cs| dev.bytes.borrow(cs).borrow()[102 * 1024..][..8].to_vec());
        assert_eq!(
            &logged[..4],
            &[0, 0, 0, 0],
            "the escaped copy must not carry the magic a scanner looks for"
        );
        assert_eq!(&logged[4..8], b"tail");
        drop(fs);
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        let home = fs.core.cached_block(90, |page| page[..8].to_vec());
        assert_eq!(&home[..4], &magic, "replay put the magic word back");
        assert_eq!(&home[4..8], b"tail");
    }

    /// §3.127: a clean journal with `INCOMPAT_RECOVER` still set is a state
    /// whose recovery is already complete; the mount clears the flag, so the
    /// next checker does not look for a log this mount checkpointed.
    #[test]
    fn a_stale_recovery_flag_is_cleared_when_the_log_is_clean() {
        let dev = roomy_journaled_volume();
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let at = 1024 + 96;
            let incompat = le32(&disk, at);
            put32(&mut disk, at, incompat | INCOMPAT_RECOVER);
        });
        assert_eq!(journal_super(&dev).1, 0, "the log has nothing to replay");
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        assert!(fs.core.sb.metadata_csum_ok);
        drop(fs);
        let incompat = crate::sync::irq::with(|cs| le32(&dev.bytes.borrow(cs).borrow(), 1024 + 96));
        assert_eq!(
            incompat & INCOMPAT_RECOVER,
            0,
            "the mount cleared the stale recovery bit"
        );
    }

    /// §3.85: every device-write point of an rmdir on `volume`, frozen and
    /// remounted: the name is present iff inode 13 is an allocated record - the
    /// two shapes the checker above names.
    fn rmdir_crash_sweep(volume: fn() -> Arc<MemDev>) {
        // The setup is not the subject under test: every replay starts from
        // the same medium, with `rd` already durable and no write of the
        // create inside the crash window. Counting it would let a crash before
        // the create finished answer "the name is gone" for the wrong reason.
        let baseline = || {
            let dev = volume();
            let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
            fs.root()
                .create("rd", NodeKind::Dir, None)
                .expect("create rd");
            fs.flush_all();
            drop(fs);
            dev
        };
        // A clean run names the window's width: how many writes one rmdir
        // issues.
        let clean = Arc::new(CrashingDev {
            inner: baseline(),
            writes: AtomicUsize::new(0),
            crash_after: usize::MAX,
        });
        let fs = mounted(clean.clone());
        fs.root().rmdir("rd").expect("rmdir rd");
        fs.flush_all();
        let crash_after = clean.writes.load(Ordering::SeqCst);
        drop(fs);
        for n in crash_points(crash_after) {
            let dev = Arc::new(CrashingDev {
                inner: baseline(),
                writes: AtomicUsize::new(0),
                crash_after: n,
            });
            let fs = mounted(dev.clone());
            fs.root().rmdir("rd").expect("rmdir rd");
            fs.flush_all();
            drop(fs);
            let fs = mounted(dev.inner.clone() as Arc<dyn BlockDev>);
            let present = fs.root().lookup("rd").is_ok();
            let fresh = fs.core.read_inode(13);
            let allocated = fresh.mode != 0 && fresh.links != 0;
            if present != allocated {
                panic!(
                    "crash after {n} writes left name={present} inode={allocated}: an rmdir is one transaction"
                );
            }
            if present {
                let names: Vec<String> = fs
                    .root()
                    .lookup("rd")
                    .expect("the name")
                    .read_dir()
                    .expect("read_dir")
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect();
                assert_eq!(names, [".", ".."], "the survived name is still a directory");
            }
        }
    }

    #[test]
    fn a_crash_in_an_rmdir_leaves_the_name_and_the_inode_together() {
        rmdir_crash_sweep(roomy_journaled_volume);
    }

    /// §3.128: the same sweep on a `64BIT` journal, which is the shape the
    /// installed image's journal has. Before the writer laid wide tags, every
    /// edit on this journal fell back to direct writes and this sweep found
    /// the split the guest reports as `Data consistency error`: a name left
    /// pointing at a freed inode.
    #[test]
    fn a_crash_in_an_rmdir_on_a_wide_tag_journal_is_one_transaction() {
        rmdir_crash_sweep(roomy_journaled_volume_wide);
    }

    /// §3.130: an exchange's two names and their directory's block are one
    /// transaction. Before the exchange doors took the operation, their
    /// four-byte entry rewrites rode the cache's dirty set and a write-back
    /// pass wrote them direct, and a hard poweroff in that window left the
    /// directory block a mix of two versions - the entries' bytes shifted
    /// past the holes the rewrites leave - which the next `stat` of the
    /// directory answered `EUCLEAN` (`Data consistency error`), measured on
    /// the installed image's `rm -rf .rustup/`. The sweep freezes every write
    /// point of one exchange and requires the pair of names to be either
    /// wholly swapped or wholly as it was - never a half-exchanged pair, and
    /// never a name the exchange's first step cleared left behind.
    fn exchange_crash_sweep(volume: fn() -> Arc<MemDev>) {
        // The setup is not the subject under test: both names exist, carry
        // distinct content, and are durable before the crash window opens.
        let baseline = || {
            let dev = volume();
            let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
            let a = fs
                .root()
                .create("a", NodeKind::File, None)
                .expect("create a");
            let b = fs
                .root()
                .create("b", NodeKind::File, None)
                .expect("create b");
            a.write_at(0, b"AAA").expect("write a");
            b.write_at(0, b"BBB").expect("write b");
            fs.flush_all();
            drop(fs);
            dev
        };
        // A clean run names the window's width: how many writes one exchange
        // issues.
        let clean = Arc::new(CrashingDev {
            inner: baseline(),
            writes: AtomicUsize::new(0),
            crash_after: usize::MAX,
        });
        let fs = mounted(clean.clone());
        fs.root()
            .exchange_children("a", "b")
            .expect("exchange a and b");
        fs.flush_all();
        let crash_after = clean.writes.load(Ordering::SeqCst);
        drop(fs);
        for n in crash_points(crash_after) {
            let dev = Arc::new(CrashingDev {
                inner: baseline(),
                writes: AtomicUsize::new(0),
                crash_after: n,
            });
            let fs = mounted(dev.clone());
            fs.root()
                .exchange_children("a", "b")
                .expect("exchange a and b");
            fs.flush_all();
            drop(fs);
            let fs = mounted(dev.inner.clone() as Arc<dyn BlockDev>);
            // Both names survive: the exchange's first step clears one entry,
            // and a crash must not leave that cleared name behind.
            let a = fs.root().lookup("a").expect("a survives the crash");
            let b = fs.root().lookup("b").expect("b survives the crash");
            let mut buf_a = [0u8; 3];
            a.read_at(0, &mut buf_a).expect("read a");
            let mut buf_b = [0u8; 3];
            b.read_at(0, &mut buf_b).expect("read b");
            if (&buf_a, &buf_b) != (b"AAA", b"BBB") && (&buf_a, &buf_b) != (b"BBB", b"AAA") {
                panic!(
                    "crash after {n} writes left a={buf_a:?} b={buf_b:?}: an exchange is one transaction"
                );
            }
        }
    }

    #[test]
    fn a_crash_in_an_exchange_leaves_the_two_names_together() {
        exchange_crash_sweep(roomy_journaled_volume);
    }

    /// §3.73: a file written many times can leave its tree with a second
    /// level of index blocks (`eh_depth` 2). The reader walks index nodes at
    /// any depth; measured on a real image, and pinned here with a fixture
    /// that keeps "hello world" behind one.
    #[test]
    fn a_depth_two_extent_tree_is_read_through_its_index() {
        let dev = Arc::new(format_ext4());
        crate::sync::irq::with(|cs| {
            let mut guard = dev.bytes.borrow(cs).borrow_mut();
            let disk = &mut *guard;
            // Inode 11's root, now depth 2, one index naming block 60.
            ext4_put_header(disk, 11, 1, 2);
            let at = ext4_inode_at(11) + 40 + EXTENT_HEADER;
            put32(disk, at, 0);
            put32(disk, at + 4, 60);
            put16(disk, at + 8, 0);
            put16(disk, at + 10, 0);
            // The index node: one leaf per logical block.
            let node = 60 * 1024;
            put16(disk, node, EXTENT_MAGIC);
            put16(disk, node + 2, 2);
            put16(disk, node + 4, ((1024 - EXTENT_HEADER) / 12) as u16);
            put16(disk, node + 6, 1); // depth 1
            put32(disk, node + 8, 0);
            for (i, (first, leaf)) in [(0u32, 61u32), (1, 62)].iter().enumerate() {
                let e = node + EXTENT_HEADER + i * EXTENT_ENTRY;
                put32(disk, e, *first);
                put32(disk, e + 4, *leaf);
                put16(disk, e + 8, 0);
                put16(disk, e + 10, 0);
            }
            // Two one-entry leaves naming the two data blocks.
            for (leaf, first, start) in [
                (61u32, 0u32, EXT4_HELLO_BLOCK),
                (62, 1, EXT4_HELLO_BLOCK + 1),
            ] {
                let l = leaf as usize * 1024;
                put16(disk, l, EXTENT_MAGIC);
                put16(disk, l + 2, 1);
                put16(disk, l + 4, 4);
                put16(disk, l + 6, 0); // depth 0
                put32(disk, l + 8, 0);
                put32(disk, l + EXTENT_HEADER, first);
                put16(disk, l + EXTENT_HEADER + 4, 1);
                put16(disk, l + EXTENT_HEADER + 6, 0);
                put32(disk, l + EXTENT_HEADER + 8, start);
            }
        });
        let fs = mounted(dev);
        let hello = fs.root().lookup("hello").expect("inode 11 is named hello");
        let mut buf = [0u8; 11];
        assert_eq!(hello.read_at(0, &mut buf).expect("a read"), 11);
        assert_eq!(&buf, b"hello world", "the bytes come through the index");
    }

    /// §3.74: a tree gets deeper only by splitting its root, and a root
    /// splits only when every index entry is taken. The fixture is crafted
    /// into that shape - one index entry per full leaf - so one more write
    /// has to split a leaf, then the four-entry root, then grow it.
    #[test]
    fn a_full_root_splits_and_the_tree_grows_to_depth_two() {
        let dev = Arc::new(format_ext4());
        const LEAF_ENTRIES: u32 = 84;
        crate::sync::irq::with(|cs| {
            let mut guard = dev.bytes.borrow(cs).borrow_mut();
            let disk = &mut *guard;
            // Inode 13: a file whose root is a full index over four leaves.
            let f = ext4_inode_at(13);
            put16(disk, f, S_IFREG | 0o644);
            put32(disk, f + 4, 0); // size: nothing written yet
            put16(disk, f + 26, 1);
            put32(disk, f + 32, INODE_EXTENTS_FL);
            ext4_put_header(disk, 13, 4, 1);
            for group in 0..4u32 {
                let logical = group * LEAF_ENTRIES;
                let leaf_block = 60 + group as usize; // 60..=63
                let at = ext4_inode_at(13) + 40 + EXTENT_HEADER + group as usize * EXTENT_ENTRY;
                put32(disk, at, logical);
                put32(disk, at + 4, leaf_block as u32);
                put16(disk, at + 8, 0);
                put16(disk, at + 10, 0);
                // The leaf: LEAF_ENTRIES one-block extents, full.
                let l = leaf_block * 1024;
                put16(disk, l, EXTENT_MAGIC);
                put16(disk, l + 2, LEAF_ENTRIES as u16);
                put16(disk, l + 4, LEAF_ENTRIES as u16);
                put16(disk, l + 6, 0);
                put32(disk, l + 8, 0);
                for i in 0..LEAF_ENTRIES {
                    let e = l + EXTENT_HEADER + i as usize * EXTENT_ENTRY;
                    put32(disk, e, logical + i);
                    put16(disk, e + 4, 1);
                    put16(disk, e + 6, 0);
                    put32(disk, e + 8, 17 + (i % 100));
                }
            }
            // Inode 13 is taken, and the root names it.
            disk[4 * 1024 + (13 - 1) / 8] |= 1 << ((13 - 1) % 8);
            let base = EXT4_ROOT_BLOCK as usize * 1024;
            write_dirent(disk, base + 2 * dirent_len(1), 11, 16, "hello", FT_REG);
            write_dirent(
                disk,
                base + 2 * dirent_len(1) + 16,
                13,
                1000 - 16,
                "frag",
                FT_REG,
            );
        });
        let fs = mounted(dev);
        let frag = fs.root().lookup("frag").expect("inode 13 is named frag");
        // Logical block 4*84 is just past the last leaf, whose 84 entries are
        // all used: the insertion splits it, the root is already full, and the
        // root has to grow.
        let data = alloc::vec![0xab_u8; 1024];
        frag.write_at(4 * LEAF_ENTRIES as u64 * 1024, &data)
            .expect("the write that grows the tree");
        let record = fs.core.inode_record(13).expect("inode 13's record");
        let root = u16::from_le_bytes([record[46], record[47]]);
        assert_eq!(root, 2, "the root is an index over two index nodes");
        let entries = u16::from_le_bytes([record[42], record[43]]);
        assert_eq!(entries, 2, "and it names both children");
        let mut got = [0u8; 4];
        assert_eq!(
            u16::from_le_bytes([record[40], record[41]]),
            EXTENT_MAGIC,
            "the root still carries its header"
        );
        assert_eq!(
            frag.read_at(4 * LEAF_ENTRIES as u64 * 1024, &mut got)
                .expect("read"),
            4
        );
        assert_eq!(got, [0xab; 4], "the new block is in the tree");
    }

    fn format_ext4() -> MemDev {
        let total_blocks = 128usize;
        let dev = MemDev::new(total_blocks);
        crate::sync::irq::with(|cs| {
            let mut guard = dev.bytes.borrow(cs).borrow_mut();
            let disk = &mut *guard;
            let sb = 1024;
            put32(disk, sb, EXT4_INODES); // inodes_count
            put32(disk, sb + 4, total_blocks as u32); // blocks_count_lo
            put32(disk, sb + 12, (total_blocks - 1 - EXT4_USED) as u32);
            put32(disk, sb + 16, EXT4_INODES - 12); // inodes 1..12 are taken
            put32(disk, sb + 20, 1); // first_data_block
            put32(disk, sb + 24, 0); // log_block_size: 1024
            put32(disk, sb + 28, 0);
            put32(disk, sb + 32, 8192); // blocks_per_group
            put32(disk, sb + 36, 8192);
            put32(disk, sb + 40, EXT4_INODES); // inodes_per_group
            put16(disk, sb + 56, MAGIC);
            put16(disk, sb + 58, 0x0001); // s_state: cleanly unmounted
            put16(disk, sb + 58, 1); // clean
            put32(disk, sb + 76, 1); // rev 1
            put32(disk, sb + 84, 11); // first_ino
            put16(disk, sb + 88, EXT4_INODE_SIZE as u16);
            // compat: no journal, so nothing to replay. incompat: filetype,
            // extents, 64bit. ro_compat: sparse_super, large_file, dir_nlink,
            // extra_isize - every one of them is a thing this driver reads.
            put32(disk, sb + 92, 0);
            put32(
                disk,
                sb + 96,
                INCOMPAT_FILETYPE | INCOMPAT_EXTENTS | INCOMPAT_64BIT,
            );
            put32(disk, sb + 100, (1 << 0) | (1 << 1) | (1 << 5) | (1 << 6));
            put16(disk, sb + 254, 64); // desc_size
            put32(disk, sb + 336, 0); // blocks_count_hi

            // The 64-byte descriptor: the ext2 fields, then the high halves
            // of all three pointers and of both free counts.
            put32(disk, 2 * 1024, 3); // block bitmap
            put32(disk, 2 * 1024 + 4, 4); // inode bitmap
            put32(disk, 2 * 1024 + 8, 5); // inode table
            put16(disk, 2 * 1024 + 12, (total_blocks - 1 - EXT4_USED) as u16);
            put16(disk, 2 * 1024 + 14, (EXT4_INODES - 12) as u16);
            put16(disk, 2 * 1024 + 16, 1); // used dirs: the root
            put32(disk, 2 * 1024 + 32, 0); // block_bitmap_hi
            put32(disk, 2 * 1024 + 36, 0); // inode_bitmap_hi
            put32(disk, 2 * 1024 + 40, 0); // inode_table_hi
            put16(disk, 2 * 1024 + 44, 0); // free_blocks_hi
            put16(disk, 2 * 1024 + 46, 0); // free_inodes_hi

            // Blocks 1..=13 (metadata and the root directory) plus hello's
            // two. Bit b is block b + 1: block 0 is outside the group.
            for block in 1..=EXT4_ROOT_BLOCK {
                disk[3 * 1024 + (block - 1) as usize / 8] |= 1 << ((block - 1) % 8);
            }
            for block in EXT4_HELLO_BLOCK..EXT4_HELLO_BLOCK + 2 {
                disk[3 * 1024 + (block - 1) as usize / 8] |= 1 << ((block - 1) % 8);
            }
            put16(disk, 4 * 1024, 0x0fff); // inodes 1..12

            // Root: extent-mapped, one extent holding its only block.
            let root = ext4_inode_at(2);
            put16(disk, root, S_IFDIR | 0o755);
            put32(disk, root + 4, 1024);
            put16(disk, root + 26, 2);
            put32(disk, root + 28, 2);
            put32(disk, root + 32, INODE_EXTENTS_FL);
            ext4_put_header(disk, 2, 1, 0);
            ext4_put_extent(disk, 2, 0, 0, 1, EXT4_ROOT_BLOCK as u64);
            let base = EXT4_ROOT_BLOCK as usize * 1024;
            write_dirent(disk, base, 2, dirent_len(1), ".", FT_DIR);
            write_dirent(disk, base + dirent_len(1), 2, dirent_len(1), "..", FT_DIR);
            write_dirent(
                disk,
                base + 2 * dirent_len(1),
                11,
                1024 - 2 * dirent_len(1),
                "hello",
                FT_REG,
            );

            // "hello": eleven bytes in the first block of a two-block extent
            // and four more in its second, which is what an extent is - a run
            // of blocks, mapped by one entry.
            let hello = ext4_inode_at(11);
            put16(disk, hello, S_IFREG | 0o644);
            put32(disk, hello + 4, 1500);
            put16(disk, hello + 26, 1);
            put32(disk, hello + 28, 4);
            put32(disk, hello + 32, INODE_EXTENTS_FL);
            ext4_put_header(disk, 11, 1, 0);
            ext4_put_extent(disk, 11, 0, 0, 2, EXT4_HELLO_BLOCK as u64);
            disk[EXT4_HELLO_BLOCK as usize * 1024..][..11].copy_from_slice(b"hello world");
            disk[(EXT4_HELLO_BLOCK + 1) as usize * 1024..][..4].copy_from_slice(b"XXXX");

            // Inode 12: a file whose size is 4 GiB, all of it in the high
            // word at 108 - the word ext2 reads as i_dir_acl.
            let big = ext4_inode_at(12);
            put16(disk, big, S_IFREG | 0o644);
            put32(disk, big + 4, 0);
            put32(disk, big + INODE_SIZE_HIGH, 1);
            put16(disk, big + 26, 1);
            put32(disk, big + 32, INODE_EXTENTS_FL);
            ext4_put_header(disk, 12, 0, 0);
        });
        dev
    }

    /// Set one feature word in the ext4 fixture's superblock before mounting.
    /// A volume that ends up with `metadata_csum` also gets the superblock's
    /// own checksum recomputed, because a mount now verifies it - a fixture
    /// that flipped the bit silently is a fixture that mounts read-only.
    fn ext4_feature(dev: &MemDev, at: usize, bits: u32) {
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let was = le32(&disk, at);
            put32(&mut disk, at, was | bits);
            if le32(&disk, 1024 + 100) & ROCOMPAT_METADATA_CSUM != 0 {
                let c = csum::sb_csum(&disk[1024..1024 + 1020]);
                put32(&mut disk, 1024 + 1020, c);
            }
        });
    }

    /// Stamp every inode fixture record with the checksum its bytes and
    /// identity produce. `format_ext4()` builds a volume without
    /// `metadata_csum`, so a test that turns the feature on has to make the
    /// records it did not touch honest too - a fresh mount verifies them, which
    /// is the assertion `a_checksummed_volume_writes_and_leaves_its_checksums_true`
    /// relies on.
    fn stamp_inode_checksums(dev: &MemDev) {
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let mut uuid = [0u8; 16];
            uuid.copy_from_slice(&disk[1024 + 104..1024 + 120]);
            let seed = csum::csum_seed(None, &uuid);
            for ino in 1..=12u32 {
                let at = ext4_inode_at(ino);
                let rec = disk[at..at + EXT4_INODE_SIZE].to_vec();
                let gen_ = le32(&rec, 100);
                let (lo, hi) = csum::inode_csum(seed, ino, gen_, &mut rec.clone());
                put16(&mut disk, at + 124, lo);
                if le16(&disk, at + 128) >= 4 {
                    put16(&mut disk, at + 130, hi);
                }
            }
            // The root directory's leaf block needs its trailer too, and its
            // last entry must stop before the twelve bytes the trailer keeps.
            // A page without one is what a `metadata_csum` reader now refuses.
            let ino2 = ext4_inode_at(2);
            let rec2 = disk[ino2..ino2 + EXT4_INODE_SIZE].to_vec();
            let gen2 = le32(&rec2, 100);
            let base = EXT4_ROOT_BLOCK as usize * 1024;
            let limit = 1024 - 12;
            let mut walk = 0usize;
            let mut last = 0usize;
            while walk + 8 <= limit {
                let rec_len = le16(&disk, base + walk + 4) as usize;
                if rec_len < 8 {
                    break;
                }
                last = walk;
                walk += rec_len;
                if walk > limit {
                    break;
                }
            }
            put16(&mut disk, base + last + 4, (limit - last) as u16);
            disk[base + limit..base + 1024].fill(0);
            put16(&mut disk, base + limit + 4, 12);
            put16(&mut disk, base + limit + 6, 0xDE00);
            let page = disk[base..base + 1024].to_vec();
            let c = csum::dir_csum(seed, 2, gen2, &page);
            put32(&mut disk, base + limit + 8, c);
        });
    }

    #[test]
    fn an_extent_of_exactly_32768_blocks_is_a_run_and_not_a_hole() {
        // `ee_len` is not a length with a flag beside it: ext4 keeps the
        // unwritten bit *in* the length, where at most 32768 means a written
        // run of that many blocks and anything larger means an unwritten run
        // of `ee_len - 32768`. So 32768 - the longest run one entry can
        // describe, and the shape the allocator produces for any file big
        // enough to need capping - is a *written* extent.
        //
        // Testing the top bit instead makes exactly that extent a zero-length
        // hole, and a hole reads as zeros: 128 MiB of a shared library came
        // back blank that way, which is what "Exec format error" from a
        // `dlopen` of it looks like from userland.
        let dev = format_ext4();
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            ext4_put_header(&mut disk, 11, 1, 0);
            ext4_put_extent(
                &mut disk,
                11,
                0,
                0,
                EXTENT_INIT_MAX,
                EXT4_HELLO_BLOCK as u64,
            );
        });
        let fs = mounted(Arc::new(dev));
        let hello = fs.root().lookup("hello").expect("hello is there");
        assert_eq!(read_all(&*hello, 11), b"hello world".to_vec());
    }

    #[test]
    fn an_extent_longer_than_that_is_the_unwritten_one() {
        // The other side of the same rule: 32769 is not a written run of
        // 32769 blocks - it is an *unwritten* run of one, and its block reads
        // as zeros however much data the disk behind it happens to hold.
        let dev = format_ext4();
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            ext4_put_header(&mut disk, 11, 1, 0);
            ext4_put_extent(
                &mut disk,
                11,
                0,
                0,
                EXTENT_INIT_MAX + 1,
                EXT4_HELLO_BLOCK as u64,
            );
        });
        let fs = mounted(Arc::new(dev));
        let hello = fs.root().lookup("hello").expect("hello is there");
        assert_eq!(read_all(&*hello, 11), vec![0u8; 11]);
    }

    #[test]
    fn a_write_into_an_unwritten_extent_does_not_publish_its_old_bytes() {
        // §3.90: an unwritten run's blocks are allocated but their contents are
        // not data - Linux serves zeros however much the last owner left
        // behind. Writing into one must keep that promise for the blocks the
        // write did not cover: the old driver's "initialise" rewrote the whole
        // run's length as the written one, so one byte at the start made the
        // remaining seven blocks publish whatever 0xa5 had been left on the
        // disk.
        let dev = Arc::new(format_ext4());
        crate::sync::irq::with(|cs| {
            let mut guard = dev.bytes.borrow(cs).borrow_mut();
            let disk = &mut *guard;
            let f = ext4_inode_at(11);
            put16(disk, f, S_IFREG | 0o644);
            put32(disk, f + 4, 8192);
            put16(disk, f + 26, 1);
            put32(disk, f + 28, 16); // eight 1 KiB blocks, two sectors each
            ext4_put_header(disk, 11, 1, 0);
            ext4_put_extent(disk, 11, 0, 0, EXTENT_INIT_MAX + 8, 80);
            for n in 0..8u64 {
                let base = (80 + n) as usize * 1024;
                disk[base..base + 1024].fill(0xa5);
            }
        });
        let fs = mounted(dev.clone());
        let file = fs.root().lookup("hello").expect("hello is there");
        assert_eq!(
            read_all(&*file, 8192),
            vec![0u8; 8192],
            "an unwritten run reads as zeros, whoever wrote the disk first"
        );
        assert_eq!(
            file.write_at(0, b"X"),
            Ok(1),
            "the block is initialised by the write"
        );
        let mut want = vec![0u8; 8192];
        want[0] = b'X';
        assert_eq!(
            read_all(&*file, 8192),
            want,
            "only the bytes the write covered are data; the rest of the unit is still zeros"
        );
        fs.flush_all();
        drop(file);
        drop(fs);
        let fs = mounted(dev);
        let file = fs.root().lookup("hello").expect("hello is there");
        assert_eq!(
            read_all(&*file, 8192),
            want,
            "a fresh mount reads the initialised block and zeros for the rest of the run"
        );
    }

    #[test]
    fn the_unwritten_bit_is_the_length_and_nothing_else() {
        // The rule itself, at the boundaries: written up to and including
        // 32768, unwritten above it with the run one shorter than the field.
        assert_eq!(ext_len(0), (0, false));
        assert_eq!(ext_len(1), (1, false));
        assert_eq!(ext_len(EXTENT_INIT_MAX - 1), (32767, false));
        assert_eq!(ext_len(EXTENT_INIT_MAX), (32768, false));
        assert_eq!(ext_len(EXTENT_INIT_MAX + 1), (1, true));
        assert_eq!(ext_len(u16::MAX), (32767, true));
        // And a field written back is the field it was.
        for raw in [
            0u16,
            1,
            EXTENT_INIT_MAX - 1,
            EXTENT_INIT_MAX,
            EXTENT_INIT_MAX + 1,
            u16::MAX,
        ] {
            let (len, unwritten) = ext_len(raw);
            assert_eq!(ext_raw_len(len, unwritten), raw, "{raw} round-trips");
        }
    }

    #[test]
    fn truncating_a_file_with_a_hole_in_it_keeps_the_hole() {
        // The length field *is* the flag, so anything that copies an extent
        // entry has to copy it as the field it was. A truncate that rewrote a
        // hole as a plain length would turn it into a written run, and the
        // file would then read whatever the block's last owner left on the
        // disk.
        let dev = format_ext4();
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            ext4_put_header(&mut disk, 11, 1, 0);
            // Two blocks, unwritten: `ee_len` is the length plus 32768.
            ext4_put_extent(
                &mut disk,
                11,
                0,
                0,
                2 + EXTENT_INIT_MAX,
                EXT4_HELLO_BLOCK as u64,
            );
        });
        let fs = mounted(Arc::new(dev));
        let hello = fs.root().lookup("hello").expect("hello is there");
        assert_eq!(read_all(&*hello, 11), vec![0u8; 11]);

        // Shrink it, so the entry is rewritten to the head of the run...
        hello.truncate(1).expect("truncate");
        assert_eq!(read_all(&*hello, 1), vec![0u8; 1]);
        // ...and the head is still marked unwritten.
        let data = fs.core.read_inode(11);
        let root = ext_root(&data);
        let (_first, raw_len, _start) = ext_leaf(&root, 0);
        assert_eq!(ext_len(raw_len), (1, true));
    }

    #[test]
    fn an_ext4_image_mounts_and_reads_through_its_extent_tree() {
        let fs = mounted(Arc::new(format_ext4()));
        let root = fs.root();
        let names: Vec<String> = root
            .read_dir()
            .expect("readdir")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(names.contains(&String::from("hello")), "{names:?}");
        let hello = root.lookup("hello").expect("hello is there");
        assert_eq!(read_all(&*hello, 11), b"hello world".to_vec());
        // The second block of the run, four hundred and sixty-one bytes past
        // the end of the first block's data: one extent entry maps both, and
        // a lookup that only ever looked at the first would read a hole.
        let mut past = [0u8; 4];
        assert_eq!(hello.read_at(1024, &mut past).expect("read"), 4);
        assert_eq!(&past, b"XXXX");
    }

    #[test]
    fn a_64bit_descriptor_carries_its_high_halves() {
        let dev = format_ext4();
        // Put the inode table past the 4 GiB mark, which only the
        // descriptor's high half can say.
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            put32(&mut disk, 2 * 1024 + 40, 1);
        });
        let fs = mounted(Arc::new(dev));
        assert_eq!(fs.core.group(0).inode_table, (1u64 << 32) + 5);
    }

    #[test]
    fn a_files_size_is_the_two_words_ext4_splits_it_into() {
        let dev = Arc::new(format_ext4());
        let fs = mounted(dev.clone());
        assert_eq!(fs.inode_of(12).metadata().size, 1u64 << 32);
        // And a directory's word at 108 is not the top of a size: it is
        // i_dir_acl, and handing it back as one would make every directory
        // exabytes long.
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            put32(&mut disk, ext4_inode_at(2) + INODE_SIZE_HIGH, 7);
        });
        assert_eq!(fs.inode_of(2).metadata().size, 1024);
    }

    #[test]
    fn an_extent_tree_grows_past_the_four_extents_the_inode_holds() {
        let fs = mounted(Arc::new(format_ext4()));
        let core = &fs.core;
        let file = fs
            .root()
            .create("grown", NodeKind::File, None)
            .expect("the file is created");
        // Six extents nowhere near each other - near ones would merge into a
        // run - so the inode's four are outgrown: the fifth has to split it
        // and the root has to become an index over two leaves rather than a
        // leaf itself.
        for l in [10u64, 20, 30, 40, 50, 60] {
            let page = vec![b'a' + (l / 10) as u8; 1024];
            assert_eq!(file.write_at(l * 1024, &page).expect("write"), 1024);
        }
        let data = core.read_inode(file.metadata().ino as u32);
        assert!(
            data.flags & INODE_EXTENTS_FL != 0,
            "a file born on an extent filesystem stays extent-mapped"
        );
        let root = ext_root(&data);
        assert_eq!(ext_depth(&root), 1, "the root became an index");
        assert_eq!(ext_entries(&root), 2, "over the two halves it split into");
        for l in [10u64, 20, 30, 40, 50, 60] {
            let mut page = vec![0u8; 1024];
            assert_eq!(file.read_at(l * 1024, &mut page).expect("read"), 1024);
            assert!(
                page.iter().all(|b| *b == b'a' + (l / 10) as u8),
                "block {l} reads back what was written"
            );
        }
    }

    #[test]
    fn adjacent_blocks_join_the_extent_they_land_beside() {
        let fs = mounted(Arc::new(format_ext4()));
        let core = &fs.core;
        let file = fs
            .root()
            .create("run", NodeKind::File, None)
            .expect("the file is created");
        // Six blocks written one at a time, and the allocator hands them out
        // in a row: five entries saying so would be a list where one run
        // belongs, and the first thing a reference fsck says about it is
        // "narrower".
        for l in 0..6u64 {
            let page = vec![b'a' + l as u8; 1024];
            assert_eq!(file.write_at(l * 1024, &page).expect("write"), 1024);
        }
        let data = core.read_inode(file.metadata().ino as u32);
        let root = ext_root(&data);
        assert_eq!(ext_depth(&root), 0, "one run, no tree");
        assert_eq!(ext_entries(&root), 2, "block 0 apart, blocks 1..5 as a run");
        let (_first, len, _start) = ext_leaf(&root, 1);
        assert_eq!(len, 5, "five blocks, one extent");
        for l in 0..6u64 {
            let mut page = vec![0u8; 1024];
            assert_eq!(file.read_at(l * 1024, &mut page).expect("read"), 1024);
            assert!(
                page.iter().all(|b| *b == b'a' + l as u8),
                "block {l} reads back what was written"
            );
        }
    }

    #[test]
    fn a_split_that_lands_in_the_half_that_was_kept_still_indexes_both() {
        let fs = mounted(Arc::new(format_ext4()));
        let file = fs
            .root()
            .create("sparse", NodeKind::File, None)
            .expect("the file is created");
        // Four extents nowhere near each other, then a fifth that belongs
        // *before* all of them. The split has to hand the new one to the half
        // that stayed and still index the half that moved out - under the
        // block the moved half starts at, not the one that took the entry.
        for l in [10u64, 20, 30, 40] {
            let page = vec![b'a' + (l / 10) as u8; 1024];
            file.write_at(l * 1024, &page).expect("write");
        }
        file.write_at(5 * 1024, &vec![b'z'; 1024]).expect("write");
        for (l, want) in [(5u64, b'z'), (10, b'b'), (20, b'c'), (30, b'd'), (40, b'e')] {
            let mut page = vec![0u8; 1024];
            assert_eq!(file.read_at(l * 1024, &mut page).expect("read"), 1024);
            assert!(
                page.iter().all(|b| *b == want),
                "block {l} reads back what was written"
            );
        }
    }

    #[test]
    fn every_block_of_an_extent_tree_comes_back_on_truncate() {
        let dev = Arc::new(format_ext4());
        let before = mounted(dev.clone()).statfs().expect("statfs").bfree;
        let fs = mounted(dev.clone());
        let file = fs
            .root()
            .create("grown", NodeKind::File, None)
            .expect("the file is created");
        // Six extents nowhere near each other, so the tree has to split and
        // grow: six data blocks, the sibling the split made, and the block
        // the root's own entries moved into when it became an index.
        for l in [10u64, 20, 30, 40, 50, 60] {
            let page = vec![b'a' + (l / 10) as u8; 1024];
            file.write_at(l * 1024, &page).expect("write");
        }
        fs.flush_all();
        let spent = before - mounted(dev.clone()).statfs().expect("statfs").bfree;
        assert_eq!(spent, 8, "the tree costs its own blocks, and no more");
        file.truncate(0).expect("truncate");
        // A fresh mount: nothing of it is in this one's cache.
        fs.flush_all();
        let after = mounted(dev).statfs().expect("statfs").bfree;
        assert_eq!(after, before, "every block came back");
        assert_eq!(read_all(&*file, 32).len(), 0, "and the file is empty");
    }

    #[test]
    fn truncate_of_an_extent_file_gives_back_only_the_tail() {
        // A contiguous file is one depth-0 extent - the shape `apk` installs,
        // and the case the bounded tail-free covers. Shrinking must free just
        // the blocks past the new end and leave the kept bytes untouched, with
        // no allocation proportional to the file.
        let dev = Arc::new(format_ext4());
        let fs = mounted(dev.clone());
        let file = fs
            .root()
            .create("tail", NodeKind::File, None)
            .expect("create");
        for l in 0..5u64 {
            let page = vec![b'a' + l as u8; 1024];
            file.write_at(l * 1024, &page).expect("write");
        }
        fs.flush_all();
        let after_write = mounted(dev.clone()).statfs().expect("statfs").bfree;
        file.truncate(2 * 1024).expect("truncate to two blocks");
        assert_eq!(file.metadata().size, 2 * 1024, "the size shrank");
        fs.flush_all();
        let after_trunc = mounted(dev.clone()).statfs().expect("statfs").bfree;
        assert_eq!(
            after_trunc - after_write,
            3,
            "only the three tail blocks came back"
        );
        // The kept bytes are intact, and the file now ends at two blocks.
        let kept = read_all(&*file, 4096);
        assert_eq!(kept.len(), 2 * 1024);
        assert!(kept.iter().all(|&b| b == b'a' || b == b'b'));
    }

    #[test]
    fn a_feature_this_driver_cannot_read_is_refused_at_mount() {
        let dev = format_ext4();
        // ENCRYPT: an inode's block pointers are ciphertext until somebody
        // supplies a key, which is not a thing to read past.
        ext4_feature(&dev, 1024 + 96, 1 << 16);
        assert!(
            Ext4Fs::mount(Arc::new(dev)).is_err(),
            "a filesystem is refused rather than misread"
        );
    }

    #[test]
    fn a_checksummed_volume_writes_and_leaves_its_checksums_true() {
        // The retirement of the read-only gate, pinned: a `metadata_csum`
        // image is writable, every write recomputes what it touched, and a
        // *fresh mount* - whose verifier recomputes from the bytes alone -
        // accepts the result. A stale checksum would fail that second mount
        // exactly the way the kernel's would.
        let dev = Arc::new(format_ext4());
        ext4_feature(&dev, 1024 + 100, ROCOMPAT_METADATA_CSUM);
        stamp_inode_checksums(&dev);
        let fs = mounted(dev.clone());
        assert!(!fs.read_only(), "checksums we maintain mean writes");
        let file = fs
            .root()
            .create("summed", NodeKind::File, None)
            .expect("create");
        file.write_at(0, b"checksum payload").expect("write");
        // The verifier below recomputes from the bytes on the disk, and the
        // cache only puts them there on a flush.
        fs.flush_all();
        drop(fs);
        let again = mounted(dev);
        assert_eq!(
            read_all(&*again.root().lookup("summed").expect("found"), 16),
            b"checksum payload".to_vec(),
            "the file and its bookkeeping survive a remount"
        );
    }

    #[test]
    fn a_directory_whose_checksum_disagrees_is_refused() {
        let dev = Arc::new(format_ext4());
        ext4_feature(&dev, 1024 + 100, ROCOMPAT_METADATA_CSUM);
        stamp_inode_checksums(&dev);
        // One bit of the root leaf's stored trailer checksum: the entries
        // still parse, so only the checksum door can tell this page apart from
        // a sound one.
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let at = EXT4_ROOT_BLOCK as usize * 1024 + 1024 - 4;
            let was = le32(&disk, at);
            put32(&mut disk, at, was ^ 1);
        });
        let fs = mounted(dev.clone());
        match fs.root().read_dir() {
            Err(VfsError::Unclean) => {}
            Err(other) => panic!("a directory checksum that disagrees is EUCLEAN, got {other:?}"),
            Ok(_) => panic!("a page whose checksum disagrees must not be walked"),
        }
        match fs.root().lookup("hello") {
            Err(VfsError::Unclean) => {}
            Err(other) => panic!("a lookup through the damaged page is EUCLEAN, got {other:?}"),
            Ok(_) => panic!("a lookup through the damaged page must not resolve"),
        }
    }

    /// Mount a probe image read-write: the probes write the paths through env
    /// vars so the images stay out of the repository.
    fn probe_mount(path: &str) -> Ext4Fs {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .expect("the probe image opens");
        let sectors = file.metadata().expect("the image's length").len() / 512;
        mounted(Arc::new(FileDev { file, sectors }))
    }

    /// The directory half of the measured referee: the clean image's root
    /// lists normally, and the copy whose root leaf trailer checksum is one
    /// bit off is refused with `EUCLEAN`. The probe script prints both paths
    /// (`MPOS_EXT4_CSUM_OK_IMG`, `MPOS_EXT4_CSUM_DIR_IMG`).
    #[test]
    fn a_directory_whose_checksum_disagrees_is_refused_on_a_real_image() {
        let (Ok(ok_path), Ok(bad_path)) = (
            std::env::var("MPOS_EXT4_CSUM_OK_IMG"),
            std::env::var("MPOS_EXT4_CSUM_DIR_IMG"),
        ) else {
            return;
        };
        let good = probe_mount(&ok_path);
        let listing = good.root().read_dir().expect("the clean root lists");
        assert!(listing.iter().any(|(name, _)| name == "f"));
        drop(good);

        let bad = probe_mount(&bad_path);
        match bad.root().read_dir() {
            Err(VfsError::Unclean) => {}
            Err(other) => panic!("a directory checksum that disagrees is EUCLEAN, got {other:?}"),
            Ok(_) => panic!("a page whose checksum disagrees must not be walked"),
        }
    }

    /// The measured shape of an extent tree that leaves the inode record: a
    /// root index node in inode 11 naming block 100, whose leaf maps hello's
    /// two blocks. `corrupt` flips one bit of the leaf's stored tail word.
    fn extent_tree_volume(corrupt: bool) -> Arc<MemDev> {
        let dev = Arc::new(format_ext4());
        ext4_feature(&dev, 1024 + 100, ROCOMPAT_METADATA_CSUM);
        crate::sync::irq::with(|cs| {
            let mut guard = dev.bytes.borrow(cs).borrow_mut();
            let disk = &mut *guard;
            let mut uuid = [0u8; 16];
            uuid.copy_from_slice(&disk[1024 + 104..1024 + 120]);
            let seed = csum::csum_seed(None, &uuid);
            let at = ext4_inode_at(11);
            let gen_ = le32(disk, at + 100);
            // The leaf: one two-block extent, and its tail word.
            let b = 100 * 1024;
            put16(disk, b, EXTENT_MAGIC);
            put16(disk, b + 2, 1);
            put16(disk, b + 4, 4);
            put16(disk, b + 6, 0);
            put32(disk, b + 8, 0);
            put32(disk, b + 12, 0);
            put16(disk, b + 16, 2);
            put16(disk, b + 18, 0);
            put32(disk, b + 20, EXT4_HELLO_BLOCK);
            let c = csum::ext_csum(seed, 11, gen_, &disk[b..b + 1020]);
            put32(disk, b + 1020, if corrupt { c ^ 1 } else { c });
            // The root: header depth 1 with one index entry.
            put16(disk, at + 40, EXTENT_MAGIC);
            put16(disk, at + 42, 1);
            put16(disk, at + 44, 4);
            put16(disk, at + 46, 1);
            put32(disk, at + 48, 0);
            put32(disk, at + 52, 0);
            put32(disk, at + 56, 100);
            put16(disk, at + 60, 0);
        });
        stamp_inode_checksums(&dev);
        dev
    }

    /// The measured referee (`build/xprobe-ex/badext.img`): an extent block
    /// whose tail word is one bit off makes `e2fsck -fn` answer
    /// `Inode 13 extent 块通过了检查，但其校验和与 extent 不符` (§3.66). The
    /// reader refuses it the same way, `EUCLEAN`, rather than treating the
    /// damaged node as a hole.
    #[test]
    fn an_extent_block_whose_checksum_disagrees_is_refused() {
        let sound = mounted(extent_tree_volume(false));
        let mut buf = [0u8; 16];
        let hello = sound.root().lookup("hello").expect("the seeded file");
        let n = hello.read_at(0, &mut buf).expect("a sound tree reads");
        assert!(
            n > 0 && buf[..n].starts_with(b"hello world"),
            "a sound tree reads: {n}"
        );
        drop(sound);

        let bad = mounted(extent_tree_volume(true));
        let hello = bad.root().lookup("hello").expect("the name is in the root");
        match hello.read_at(0, &mut buf) {
            Err(VfsError::Unclean) => {}
            Err(other) => panic!("an extent block that disagrees is EUCLEAN, got {other:?}"),
            Ok(_) => panic!("a tree whose block checksum disagrees must not be walked"),
        }
    }

    /// The real-image referee for the extent block's tail word: the clean
    /// image reads `big`, and the copy whose external leaf block is one bit
    /// off is refused with `EUCLEAN`. Both paths are printed by
    /// `probe-ext4-inode-csum.sh` (`MPOS_EXT4_EXT_OK_IMG`, `..._BAD_IMG`).
    #[test]
    fn an_extent_block_whose_checksum_disagrees_is_refused_on_a_real_image() {
        let (Ok(ok_path), Ok(bad_path)) = (
            std::env::var("MPOS_EXT4_EXT_OK_IMG"),
            std::env::var("MPOS_EXT4_EXT_BAD_IMG"),
        ) else {
            return;
        };
        let good = probe_mount(&ok_path);
        let mut buf = [0u8; 32];
        let big = good.root().lookup("big").expect("the clean image names it");
        let n = big.read_at(0, &mut buf).expect("the clean tree reads");
        assert!(n > 0);
        drop(good);

        let bad = probe_mount(&bad_path);
        let big = bad.root().lookup("big").expect("the name is in the root");
        match big.read_at(0, &mut buf) {
            Err(VfsError::Unclean) => {}
            Err(other) => panic!("an extent block that disagrees is EUCLEAN, got {other:?}"),
            Ok(_) => panic!("a tree whose block checksum disagrees must not be walked"),
        }
    }

    /// The inode bitmap's checksum is the group descriptor's second pair of
    /// halves: a volume whose free-inode bitmap no longer matches it must not
    /// mount writable, or the allocator hands out an inode the bitmap already
    /// calls taken. The measured verdict is `Inode 位图的差异：组 0 inode
    /// 位图与校验和不符。已忽略.` (rc 4, §3.67).
    #[test]
    fn a_volume_whose_inode_bitmap_checksum_disagrees_is_refused() {
        // Sound fixture: enabling metadata_csum leaves the bitmap halves zero
        // ("not written yet"), which the mount accepts.
        let sound = format_ext4();
        ext4_feature(&sound, 1024 + 100, ROCOMPAT_METADATA_CSUM);
        assert!(Ext4Fs::mount(Arc::new(sound)).is_ok());

        // A descriptor that carries a wrong inode-bitmap word: the group
        // descriptor itself has no checksum (zero means "not written"), so
        // only the bitmap half is what this mount can refuse.
        let bad = format_ext4();
        ext4_feature(&bad, 1024 + 100, ROCOMPAT_METADATA_CSUM);
        crate::sync::irq::with(|cs| {
            let mut disk = bad.bytes.borrow(cs).borrow_mut();
            put16(&mut disk, 2048 + 26, 1);
        });
        let err = match Ext4Fs::mount(Arc::new(bad)) {
            Ok(_) => panic!("an inode bitmap that disagrees must not mount"),
            Err(err) => err,
        };
        assert_eq!(err, "ext4 inode bitmap checksum does not match");
    }

    /// The real-image referee for the inode bitmap's checksum: the clean
    /// volume mounts, the copy whose inode-bitmap bit rotted is refused at
    /// mount with `ext4 inode bitmap checksum does not match` (the probe
    /// script prints both paths, §3.67).
    #[test]
    fn a_volume_whose_inode_bitmap_checksum_disagrees_is_refused_on_a_real_image() {
        let (Ok(ok_path), Ok(bad_path)) = (
            std::env::var("MPOS_EXT4_FS_OK_IMG"),
            std::env::var("MPOS_EXT4_IMAP_BAD_IMG"),
        ) else {
            return;
        };
        let good = probe_mount(&ok_path);
        assert!(
            good.root().read_dir().is_ok(),
            "the clean volume mounts and lists"
        );
        drop(good);

        let err = match Ext4Fs::mount(Arc::new(FileDev {
            file: std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&bad_path)
                .expect("the probe image opens"),
            sectors: std::fs::metadata(&bad_path).expect("its length").len() / 512,
        })) {
            Ok(_) => panic!("an inode bitmap that disagrees must not mount"),
            Err(err) => err,
        };
        assert_eq!(err, "ext4 inode bitmap checksum does not match");
    }

    /// The two counts a descriptor carries are checked against the bitmaps
    /// they count. A count one off is exactly what a crash between a bitmap
    /// write and a descriptor write leaves behind on an unjournaled volume,
    /// and e2fsck calls it `组 #0 的可用 inode 计数错误 (2037, counted=2036)。`
    /// or the block spelling of the same line (rc 4, §3.67).
    #[test]
    fn a_volume_whose_free_counts_disagree_with_its_bitmaps_is_refused() {
        // A descriptor whose inode count says one more free inode than the
        // bitmap has bits for.
        let bad_ino = format_ext4();
        ext4_feature(&bad_ino, 1024 + 100, ROCOMPAT_METADATA_CSUM);
        stamp_bitmap_sums(&bad_ino);
        crate::sync::irq::with(|cs| {
            let mut disk = bad_ino.bytes.borrow(cs).borrow_mut();
            put16(&mut disk, 2048 + 14, 21);
        });
        let err = match Ext4Fs::mount(Arc::new(bad_ino)) {
            Ok(_) => panic!("a descriptor whose count disagrees must not mount"),
            Err(err) => err,
        };
        assert_eq!(
            err,
            "ext4 inode bitmap disagrees with the descriptor's free-inode count"
        );

        // And the block spelling.
        let bad_blk = format_ext4();
        ext4_feature(&bad_blk, 1024 + 100, ROCOMPAT_METADATA_CSUM);
        stamp_bitmap_sums(&bad_blk);
        crate::sync::irq::with(|cs| {
            let mut disk = bad_blk.bytes.borrow(cs).borrow_mut();
            put16(&mut disk, 2048 + 12, 111);
        });
        let err = match Ext4Fs::mount(Arc::new(bad_blk)) {
            Ok(_) => panic!("a descriptor whose count disagrees must not mount"),
            Err(err) => err,
        };
        assert_eq!(
            err,
            "ext4 block bitmap disagrees with the descriptor's free-block count"
        );
    }

    /// The real-image referee: the clean volume mounts, each count-corrupted
    /// copy is refused at mount (§3.67).
    #[test]
    fn a_volume_whose_free_counts_disagree_with_its_bitmaps_is_refused_on_a_real_image() {
        let (Ok(ok_path), Ok(ino_path), Ok(blk_path)) = (
            std::env::var("MPOS_EXT4_COUNT_OK_IMG"),
            std::env::var("MPOS_EXT4_COUNT_BAD_INO_IMG"),
            std::env::var("MPOS_EXT4_COUNT_BAD_BLK_IMG"),
        ) else {
            return;
        };
        probe_mount(&ok_path)
            .root()
            .read_dir()
            .expect("the clean volume mounts");
        for (path, want) in [
            (
                ino_path,
                "ext4 inode bitmap disagrees with the descriptor's free-inode count",
            ),
            (
                blk_path,
                "ext4 block bitmap disagrees with the descriptor's free-block count",
            ),
        ] {
            let err = match Ext4Fs::mount(Arc::new(FileDev {
                file: std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path)
                    .expect("the probe image opens"),
                sectors: std::fs::metadata(&path).expect("its length").len() / 512,
            })) {
                Ok(_) => panic!("a count that disagrees must not mount"),
                Err(err) => err,
            };
            assert_eq!(err, want);
        }
    }

    /// The orphan file is a job, not a refusal: the mount frees every inode
    /// its entries name (the count-zero, still-allocated shape an unlink-while-
    /// open leaves), clears the entries, and clears `orphan_present` - so a
    /// volume a crash left dirty is handed out writable (§3.70).
    #[test]
    fn an_orphan_file_is_released_at_mount_and_its_bit_cleared() {
        let dev = Arc::new(format_ext4());
        // Inode 10 is the orphan: a file whose last name went while it was
        // still open, so it is allocated with a zero link count.
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let at = ext4_inode_at(10);
            disk[at..at + EXT4_INODE_SIZE].fill(0);
            put16(&mut disk, at, S_IFREG | 0o644);
            put32(&mut disk, at + 20, 1); // dtime: a deleted inode has one
            put16(&mut disk, at + 26, 0); // links
        });
        install_orphan_file(&dev, &[10]);
        let fs = mounted(dev.clone());
        assert!(
            fs.core.writable().is_ok(),
            "a cleaned orphan volume is writable"
        );

        let record = fs
            .core
            .inode_record(10)
            .expect("the orphan inode is read back");
        let freed = InodeData::parse(&record);
        assert_eq!(freed.links, 0);
        assert_eq!(freed.size, 0);
        assert_eq!(freed.blocks, 0);
        assert_ne!(freed.dtime, 0, "free_inode stamps the deletion time");

        crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            assert_eq!(le32(&disk, 100 * 1024), 0, "the entry is cleared");
            assert_eq!(le32(&disk, 100 * 1024 + 1016), 0x0b10_ca04);
            let ro = le32(&disk, 1024 + 100);
            assert_eq!(
                ro & mpos_ext4::superblock::ROCOMPAT_ORPHAN_PRESENT,
                0,
                "orphan_present is cleared"
            );
        });

        // A second mount has nothing left to do - the job was completed, not
        // just skipped.
        let again = mounted(dev);
        assert!(again.core.writable().is_ok());
        let record = again.core.inode_record(10).expect("inode 10 is readable");
        assert_eq!(InodeData::parse(&record).links, 0);
    }

    /// §3.129: e2fsck reads an inode-table block as a unit. Its
    /// `check_inode_block_sanity` counts the records that carry `EXTENTS_FL`
    /// over a tree that does not parse and, past half the block, declares the
    /// whole block garbage - so the clear it offers takes the *live* records
    /// that share it with the freed ones. A freed record therefore keeps an
    /// empty-but-parsable header (`EXTENT_MAGIC`, no entries, the 60-byte
    /// root's capacity of four), which is also what Linux's `ext4_free_inode`
    /// leaves behind.
    #[test]
    fn a_freed_inode_keeps_a_parsable_extent_tree() {
        let dev = Arc::new(format_ext4());
        let fs = mounted(dev.clone());
        // Four 256-byte records share an inode-table block, so twelve names and
        // eleven deletions guarantee a block holding three freed records beside
        // a live one - the ratio the checker calls garbage.
        for i in 0..12u32 {
            let name = alloc::format!("f{i}");
            let made = fs
                .root()
                .create(&name, NodeKind::File, None)
                .expect("create");
            made.write_at(0, b"x").expect("write the byte");
        }
        for i in 0..11u32 {
            let name = alloc::format!("f{i}");
            fs.root().unlink(&name).expect("unlink");
        }
        let survivor = fs.root().lookup("f11").expect("f11 survives");
        let mut byte = [0u8; 1];
        assert_eq!(survivor.read_at(0, &mut byte).expect("read"), 1);
        assert_eq!(byte, [b'x'], "the live file beside the frees is intact");

        // The checker's own test, over every record: insane is `EXTENTS_FL`
        // standing over a header that does not parse, and more than half the
        // records of a block insane is a block e2fsck refuses to trust.
        let block_size = fs.core.block_size();
        let per_block = block_size / usize::from(fs.core.sb.inode_size);
        let mut insane = vec![0usize; fs.core.sb.blocks_count as usize];
        let mut freed = vec![0usize; fs.core.sb.blocks_count as usize];
        for ino in 1..=fs.core.sb.inodes_count {
            let record = fs.core.inode_record(ino).expect("a table record");
            let data = InodeData::parse(&record);
            let block = ext4_inode_at(ino) / block_size;
            if data.links == 0 && data.dtime != 0 {
                freed[block] += 1;
            }
            let header = u16::from_le_bytes([record[40], record[41]]);
            if data.flags & INODE_EXTENTS_FL != 0 && header != EXTENT_MAGIC {
                insane[block] += 1;
            }
        }
        assert!(
            freed.iter().any(|count| *count >= 3),
            "the deletion pattern that trips the checker was exercised: freed {freed:?}"
        );
        for (block, bad) in insane.iter().enumerate() {
            assert!(
                *bad * 2 <= per_block,
                "inode-table block {block} holds {bad} unparsable freed trees of {per_block}: \
                 e2fsck would clear the live inodes beside them"
            );
        }
    }

    /// The classic orphan list is a chain through `i_dtime`: `s_last_orphan`
    /// names the first unlinked-while-open inode, that inode's deletion field
    /// names the next, and zero ends the list. The mount frees the chain and
    /// clears the head word - e2fsck's own repair prints
    /// `正在清除孤立的 inode 13 (...)` for exactly this shape (§3.71).
    #[test]
    fn a_classic_orphan_list_is_released_at_mount() {
        let dev = Arc::new(format_ext4());
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            for (ino, next) in [(9u32, 10u32), (10, 0)] {
                let at = ext4_inode_at(ino);
                disk[at..at + EXT4_INODE_SIZE].fill(0);
                put16(&mut disk, at, S_IFREG | 0o644);
                put16(&mut disk, at + 26, 0); // links
                put32(&mut disk, at + 20, next); // dtime: the next orphan
            }
            set32(&mut disk, 1024 + 232, 9);
        });
        let fs = mounted(dev.clone());
        assert!(
            fs.core.writable().is_ok(),
            "a released orphan list keeps the volume writable"
        );
        crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            assert_eq!(le32(&disk, 1024 + 232), 0, "s_last_orphan is cleared");
            for ino in [9u32, 10] {
                let at = ext4_inode_at(ino);
                assert_eq!(le16(&disk, at + 26), 0, "the orphan is freed");
                assert_eq!(le32(&disk, at + 4), 0, "its size is zeroed");
                assert_ne!(le32(&disk, at + 20), 0, "free_inode stamps dtime");
            }
        });
        // A second mount finds nothing to do.
        let again = mounted(dev);
        assert!(again.core.writable().is_ok());
    }

    /// The real-image referee for the classic list: a crafted
    /// `mke2fs -O ^metadata_csum,^orphan_file` volume whose chain names
    /// inodes 13 and 14 is handed out writable, the head word is zero and
    /// both inodes are free - `e2fsck -fn` then exits 0 (§3.71).
    #[test]
    fn a_classic_orphan_list_is_released_at_mount_on_a_real_image() {
        let Ok(path) = std::env::var("MPOS_EXT4_LAST_ORPHAN_IMG") else {
            return;
        };
        let fs = probe_mount(&path);
        assert!(fs.core.writable().is_ok());
        let (sb_block, sb_off) = (fs.core.sb.sb_block, fs.core.sb.sb_off);
        let mut sb = alloc::vec![0u8; 1024];
        fs.core.read_bytes(sb_block, 0, &mut sb);
        assert_eq!(le32(&sb, sb_off + 232), 0, "s_last_orphan is cleared");
        for ino in [13u32, 14] {
            let record = fs.core.inode_record(ino).expect("the inode is readable");
            let freed = InodeData::parse(&record);
            assert_eq!(freed.links, 0);
            assert_eq!(freed.size, 0);
            assert_eq!(freed.blocks, 0);
            assert_ne!(freed.dtime, 0);
        }
    }

    /// The real-image referee: a `mke2fs -O orphan_file` volume with one
    /// hand-built entry (and the inode checksum, block checksum and superblock
    /// checksum the volume's features demand) is handed out writable, the
    /// entry is gone and the feature bit is clear - so `e2fsck -fn` on the
    /// mounted image is clean (§3.70).
    #[test]
    fn an_orphan_file_is_released_at_mount_on_a_real_image() {
        let Ok(path) = std::env::var("MPOS_EXT4_ORPHAN_IMG") else {
            return;
        };
        let fs = probe_mount(&path);
        assert!(
            fs.core.writable().is_ok(),
            "a cleaned orphan volume is writable"
        );
        let record = fs.core.inode_record(13).expect("inode 13 is readable");
        let freed = InodeData::parse(&record);
        assert_eq!(freed.links, 0);
        assert_eq!(freed.size, 0);
        assert_eq!(freed.blocks, 0);
        assert_ne!(freed.dtime, 0);
        let mut block = alloc::vec![0u8; 1024];
        fs.core.read_bytes(1172, 0, &mut block);
        assert_eq!(le32(&block, 0), 0, "the entry is cleared");
        assert_eq!(le32(&block, 1016), 0x0b10_ca04);
        let (sb_block, sb_off) = (fs.core.sb.sb_block, fs.core.sb.sb_off);
        let mut sb = alloc::vec![0u8; 1024];
        fs.core.read_bytes(sb_block, 0, &mut sb);
        let ro = le32(&sb, sb_off + 100);
        assert_eq!(
            ro & mpos_ext4::superblock::ROCOMPAT_ORPHAN_PRESENT,
            0,
            "orphan_present is cleared"
        );
    }

    /// A damaged orphan block terminates e2fsprogs' recovery
    /// (`孤立文件 (inode 12) 块 0 含有错误的校验和。已终止孤立文件恢复。`) and the
    /// driver answers the same way it answers any cleanup it cannot finish:
    /// the volume mounts read-only, and the inodes the file named are left
    /// untouched for e2fsprogs' `-fy` to release (measured, §3.81).
    #[test]
    fn a_damaged_orphan_file_mounts_read_only_and_leaves_its_inodes_alone() {
        let Ok(path) = std::env::var("MPOS_EXT4_ORPHAN_BAD_IMG") else {
            return;
        };
        let fs = probe_mount(&path);
        assert!(
            fs.read_only(),
            "a cleanup that cannot finish is not a volume to write to"
        );
        let record = fs.core.inode_record(13).expect("inode 13 is readable");
        let untouched = InodeData::parse(&record);
        assert_eq!(
            untouched.dtime, 0,
            "the file that named this inode was not trusted, so it is left alone"
        );
        let mut block = alloc::vec![0u8; 1024];
        fs.core.read_bytes(1172, 0, &mut block);
        assert_ne!(
            le32(&block, 0),
            0,
            "the damaged entry was not cleared piecemeal"
        );
    }

    /// The superblock's own free counts are advisory: e2progs prints a
    /// correction and exits zero for a volume whose totals are off by one
    /// (measured, §3.69), because the group descriptors are the authority.
    /// The report and the allocator here are the same authority - a wrong
    /// total changes neither.
    #[test]
    fn a_superblock_total_that_disagrees_with_its_groups_does_not_change_the_report() {
        let good = Arc::new(format_ext4());
        let fs = mounted(good.clone());
        let before = fs.statfs().expect("the fixture answers statfs");
        let (sb_blocks, sb_inodes) = free_counts(&good);

        // A volume whose superblock totals are one too high still mounts.
        let bad = Arc::new(format_ext4());
        crate::sync::irq::with(|cs| {
            let mut disk = bad.bytes.borrow(cs).borrow_mut();
            put32(&mut disk, 1024 + 12, sb_blocks + 1);
            put32(&mut disk, 1024 + 16, sb_inodes + 1);
        });
        let fs = mounted(bad);
        let after = fs
            .statfs()
            .expect("the corrupted total still answers statfs");
        assert_eq!(
            (after.bfree, after.ffree),
            (u64::from(sb_blocks), u64::from(sb_inodes)),
            "the report is the descriptors' sum, not the superblock's total"
        );
        assert_eq!(after.blocks, before.blocks, "the size is the superblock's");
        assert_eq!(after.files, before.files);

        // Allocation is the group counters too: one more inode is taken and
        // the report's free-inode count falls by one, not to the wrong total.
        fs.root()
            .create("sf-total", NodeKind::File, None)
            .expect("a file is created");
        let taken = fs.statfs().expect("statfs after the create");
        assert_eq!(taken.ffree, u64::from(sb_inodes) - 1);
    }

    /// The real-image half: each image whose superblock totals are off by one
    /// mounts (`e2fsck -fn` exits zero on the same words, printed as an
    /// advisory correction), and its report is the descriptors' sum, the
    /// clean image's, not the wrong word on the superblock.
    #[test]
    fn a_superblock_total_that_disagrees_with_its_groups_does_not_change_the_report_on_a_real_image()
     {
        let (Ok(ok_path), Ok(ino_path), Ok(blk_path)) = (
            std::env::var("MPOS_EXT4_TOTAL_OK_IMG"),
            std::env::var("MPOS_EXT4_TOTAL_BAD_INO_IMG"),
            std::env::var("MPOS_EXT4_TOTAL_BAD_BLK_IMG"),
        ) else {
            return;
        };
        let clean = probe_mount(&ok_path)
            .statfs()
            .expect("the clean image answers statfs");
        for (path, what) in [(ino_path, "inode"), (blk_path, "block")] {
            let fs = probe_mount(&path);
            let report = fs
                .statfs()
                .expect("the image with a wrong total answers statfs");
            assert_eq!(
                (report.bfree, report.ffree),
                (clean.bfree, clean.ffree),
                "the {what} total on the superblock does not move the report"
            );
            let before = report.ffree;
            fs.root()
                .create("sf-total", NodeKind::File, None)
                .expect("the byte the allocator takes is the group's");
            assert_eq!(
                fs.statfs().expect("statfs after the create").ffree,
                before - 1
            );
        }
    }

    /// Give a fixture's group descriptor the two bitmap checksum words a
    /// `metadata_csum` volume carries, so the mount's bitmap checksums and
    /// its free-count cross-check both have a promise to read (§3.68). The
    /// descriptor's own checksum stays zero ("not filled in" - exempt).
    fn stamp_bitmap_sums(dev: &MemDev) {
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let mut uuid = [0u8; 16];
            uuid.copy_from_slice(&disk[1024 + 104..1024 + 120]);
            let seed = csum::csum_seed(None, &uuid);
            let ino_len = (le32(&disk, 1024 + 40) as usize).div_ceil(8);
            // A `bigalloc` volume maps allocation *clusters*, so its block
            // bitmap is the group's cluster count over eight and its fold is
            // that many bytes - smaller than the page (§3.72).
            let log_block = le32(&disk, 1024 + 24);
            let log_cluster = u32::from(disk[1024 + 28]);
            let ratio = if le32(&disk, 1024 + 100) & 0x0200 != 0 && log_cluster > log_block {
                1usize << (log_cluster - log_block)
            } else {
                1
            };
            let blk_len = ((le32(&disk, 1024 + 32) as usize / ratio).div_ceil(8)).min(1024);
            let bsum = csum::bitmap_csum(seed, &disk[3 * 1024..3 * 1024 + blk_len]);
            let isum = csum::bitmap_csum(seed, &disk[4 * 1024..4 * 1024 + ino_len]);
            put16(&mut disk, 2 * 1024 + 24, bsum as u16);
            put16(&mut disk, 2 * 1024 + 26, isum as u16);
            put16(&mut disk, 2 * 1024 + 56, (bsum >> 16) as u16);
            put16(&mut disk, 2 * 1024 + 58, (isum >> 16) as u16);
        });
    }

    /// Give every group descriptor the **16-bit** checksum the legacy
    /// `uninit_bg` (`GDT_CSUM`) layout carries: a fold over the uuid, the
    /// group number, the descriptor's bytes before the checksum field, and -
    /// on a 64-byte descriptor - its tail from byte 32 (§3.79 measured both,
    /// and that the field itself is skipped rather than folded as zeros).
    fn stamp_gdt_csums(dev: &MemDev) {
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let mut uuid = [0u8; 16];
            uuid.copy_from_slice(&disk[1024 + 104..1024 + 120]);
            let blocks = le32(&disk, 1024 + 4) as u64;
            let bpg = le32(&disk, 1024 + 32) as u64;
            let desc_size = le16(&disk, 1024 + 254) as usize;
            let groups = if blocks > 1 {
                (blocks - 2) / bpg + 1
            } else {
                1
            };
            for g in 0..groups {
                let at = 2 * 1024 + g as usize * desc_size;
                let mut d = [0u8; 64];
                d[..desc_size].copy_from_slice(&disk[at..at + desc_size]);
                let sum = csum::gdt_csum16(&uuid, g as u32, &mut d[..desc_size]);
                put16(&mut disk, at + 30, sum);
            }
        });
    }

    /// One group descriptor's `bg_itable_unused`, a u16 at offset 28 of the
    /// fixture's first descriptor block.
    fn gd_itable_unused(dev: &MemDev) -> u16 {
        crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            u16::from(disk[2 * 1024 + 28]) | (u16::from(disk[2 * 1024 + 29]) << 8)
        })
    }

    /// The legacy `uninit_bg` volume: a descriptor whose 16-bit checksum is
    /// over the uuid/group/prefix fold, and a tail of inodes the descriptor
    /// promises were never written. A mount must accept it, and taking a slot
    /// from that tail must move `bg_itable_unused` - e2fsck calls a used inode
    /// inside the promised-virgin tail an error (§3.79).
    #[test]
    fn a_legacy_uninit_bg_volume_moves_its_itable_unused() {
        let dev = Arc::new(format_ext4());
        ext4_feature(&dev, 1024 + 100, mpos_ext4::superblock::ROCOMPAT_GDT_CSUM);
        // The fixture's group 0 holds 32 inodes and 1..=12 are taken.
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            put16(&mut disk, 2 * 1024 + 28, 20);
        });
        stamp_gdt_csums(&dev);
        let fs = mounted(dev.clone());
        assert!(!fs.read_only(), "a clean uninit_bg volume is writable");
        assert_eq!(gd_itable_unused(&dev), 20, "the fixture's promise");
        let file = fs
            .root()
            .create("fresh", NodeKind::File, None)
            .expect("create");
        drop(file);
        // The descriptor edit lives in the write-back cache until a flush; the
        // raw device is the thing e2fsck would look at.
        fs.flush_all();
        assert_eq!(
            gd_itable_unused(&dev),
            19,
            "taking inode 13 from the tail moved the count"
        );
        let again = mounted(dev.clone());
        assert_eq!(
            again.core.sb.desc_size, 64,
            "the fixture's descriptor layout"
        );
    }

    /// The real `uninit_bg` image the probe makes (`=== the 16-bit fold`
    /// section): mounts writable, reads its file, and a creation moves the
    /// descriptor's promised-virgin tail, which is the thing e2fsck names when
    /// the field does not move (§3.79).
    #[test]
    fn a_legacy_uninit_bg_image_mounts_and_moves_its_tail() {
        let Ok(path) = std::env::var("MPOS_EXT4_GDT_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the uninit_bg image");
        let sectors = file.metadata().expect("image size").len() / 512;
        let fs = mounted(Arc::new(FileDev { file, sectors }));
        assert!(!fs.read_only(), "a clean uninit_bg volume is writable");
        let f = fs.root().lookup("f").expect("f");
        assert_eq!(
            read_all(&*f, 10),
            b"uninit_bg\n".to_vec(),
            "the file's bytes"
        );
        let before = {
            let mut page = [0u8; 1024];
            fs.core.read_bytes(2, 0, &mut page);
            u16::from(page[28]) | (u16::from(page[29]) << 8)
        };
        assert_eq!(before, 2036, "the image's promised-virgin tail");
        let created = fs
            .root()
            .create("gdt-w", NodeKind::File, None)
            .expect("create");
        drop(created);
        fs.flush_all();
        let after = {
            let mut page = [0u8; 1024];
            fs.core.read_bytes(2, 0, &mut page);
            u16::from(page[28]) | (u16::from(page[29]) << 8)
        };
        assert!(after < before, "taking an inode moved the count");
    }

    /// The probe's one-bit copy of the same image: the mount must refuse it
    /// with the descriptor-fold message rather than trust the rest.
    #[test]
    fn a_legacy_uninit_bg_image_whose_fold_disagrees_is_refused() {
        let Ok(path) = std::env::var("MPOS_EXT4_GDT_BAD_IMG") else {
            return;
        };
        let file = std::fs::File::open(&path).expect("the damaged image");
        let sectors = file.metadata().expect("image size").len() / 512;
        assert_eq!(
            Ext4Fs::mount(Arc::new(FileDev { file, sectors })).err(),
            Some("ext4 group descriptor checksum does not match"),
            "a descriptor whose 16-bit fold disagrees is refused"
        );
    }

    /// The same volume with one bit flipped in its 16-bit descriptor word:
    /// the mount must refuse it with the measured message, not mount and
    /// trust the rest.
    #[test]
    fn a_volume_whose_descriptor_fold_disagrees_is_refused() {
        let dev = Arc::new(format_ext4());
        ext4_feature(&dev, 1024 + 100, mpos_ext4::superblock::ROCOMPAT_GDT_CSUM);
        stamp_gdt_csums(&dev);
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            put16(&mut disk, 2 * 1024 + 30, 0x1234);
        });
        assert_eq!(
            Ext4Fs::mount(dev).err(),
            Some("ext4 group descriptor checksum does not match"),
            "a descriptor whose 16-bit checksum disagrees is refused"
        );
    }

    /// A `bigalloc` fixture: the standard 128-block image, converted to
    /// 2-block clusters. The block bitmap's bits are clusters, the descriptor
    /// counts clusters, the superblock counts blocks, and every checksum the
    /// `metadata_csum` form carries is stamped so the mount's verifier is the
    /// thing that accepts it (§3.72).
    fn bigalloc_volume() -> Arc<MemDev> {
        let dev = Arc::new(format_ext4());
        ext4_feature(&dev, 1024 + 100, mpos_ext4::superblock::ROCOMPAT_BIGALLOC);
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            disk[1024 + 28] = 1; // cluster size = 1024 << 1 = two blocks
            put32(&mut disk, 1024 + 32, 16384); // eight thousand clusters/group
            put32(&mut disk, 1024 + 36, 16384);
            disk[3 * 1024..4 * 1024].fill(0);
            // Blocks 1..=13 and 15..=16 are in use; those are clusters 0..=7.
            for cluster in 0..8u32 {
                disk[3 * 1024 + (cluster / 8) as usize] |= 1 << (cluster % 8);
            }
            put16(&mut disk, 2 * 1024 + 12, 56); // 64 clusters - 8 in use
            put32(&mut disk, 1024 + 12, 112); // the superblock counts blocks
        });
        ext4_feature(&dev, 1024 + 100, ROCOMPAT_METADATA_CSUM);
        stamp_inode_checksums(&dev);
        stamp_bitmap_sums(&dev);
        dev
    }

    #[test]
    fn a_bigalloc_volume_writes_in_clusters_and_reports_blocks() {
        // §3.89: allocation and the bitmap count clusters (two blocks each on
        // this fixture), the extents keep block numbers, `i_blocks` charges the
        // whole unit, and `statfs` multiplies the descriptor's clusters back
        // into blocks the way the reference tools do.
        let dev = bigalloc_volume();
        let fs = mounted(dev.clone());
        assert!(!fs.read_only(), "a cluster allocator is this driver's now");
        let hello = fs.root().lookup("hello").expect("hello is there");
        assert_eq!(
            read_all(&*hello, 11),
            b"hello world".to_vec(),
            "the data blocks are read through the extent tree unchanged"
        );
        let before = fs.statfs().expect("statfs");
        assert_eq!(before.bsize, 1024, "block size");
        assert_eq!(before.blocks, 128, "blocks, not clusters, on the report");
        assert_eq!(
            before.bfree, 112,
            "56 free clusters are 112 free blocks on a two-block cluster"
        );
        assert_eq!(before.files, 32, "inodes");
        assert_eq!(before.ffree, 20, "32 inodes less the twelve in use");
        // 4000 bytes = four blocks: the allocator takes two clusters (the
        // fixture's blocks 17..20), each charged whole in `i_blocks` (2
        // sectors per block, so four per cluster), and the extent grows to one
        // four-block run.
        let grow = fs
            .root()
            .create("grow", NodeKind::File, None)
            .expect("create");
        let ino = grow.metadata().ino as u32;
        assert_eq!(grow.write_at(0, &vec![0x5a; 4000]), Ok(4000));
        drop(grow);
        let data = fs.core.read_inode(ino);
        assert_eq!(data.blocks, 8, "two two-block clusters, four sectors each");
        assert_eq!(fs.statfs().expect("statfs").bfree, 108, "two clusters gone");
        let root = fs.core.read_inode(ino);
        assert_eq!(
            fs.core.extent_lookup(&root, 0),
            Some(17),
            "first block of the cluster the allocator took (the fixture's first data block is 1)"
        );
        assert_eq!(
            fs.core.extent_lookup(&root, 3),
            Some(20),
            "the run covers four"
        );
        fs.flush_all();
        drop(fs);
        let fs = mounted(dev.clone());
        let file = fs.root().lookup("grow").expect("grow survived");
        assert_eq!(read_all(&*file, 4000), vec![0x5a; 4000]);
    }

    #[test]
    fn an_unwritten_run_on_an_image_is_initialised_by_the_write() {
        // §3.90 on a real image: `debugfs fallocate f 1024 20000` leaves `f`
        // with an extent of 18977 *unwritten* blocks starting at cluster 103
        // (block 1648); the host set the file's size just past the run's start.
        // A one-byte write there must initialise that block and leave the rest
        // of the run reading zeros, before and after a remount - the driver's
        // old conversion published whatever the disk held for every block.
        let Some(path) = std::env::var("MPOS_EXT4_UNWRITTEN_IMG").ok() else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the unwritten-run image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let again = dev.clone();
        let fs = mounted(dev);
        let f = fs.root().lookup("f").expect("f is there");
        let at = 1024 * 1024; // logical block 1024, the unwritten run's first
        let mut buf = vec![0u8; 4096];
        assert_eq!(f.read_at(at, &mut buf), Ok(4096));
        assert!(
            buf.iter().all(|&b| b == 0),
            "an unwritten run reads as zeros on a real image"
        );
        assert_eq!(f.write_at(at, b"Y"), Ok(1));
        assert_eq!(f.read_at(at, &mut buf), Ok(4096));
        assert_eq!(buf[0], b'Y', "the byte the write covered");
        assert!(
            buf[1..].iter().all(|&b| b == 0),
            "the rest of the block is still zeros"
        );
        assert_eq!(f.sync(), Ok(()));
        drop(f);
        drop(fs);
        let fs = mounted(again);
        let f = fs.root().lookup("f").expect("f survived the remount");
        let mut buf = vec![0u8; 4096];
        assert_eq!(f.read_at(at, &mut buf), Ok(4096));
        assert_eq!(buf[0], b'Y');
        assert!(buf[1..].iter().all(|&b| b == 0));
        let mut tail = [0u8; 4];
        assert_eq!(
            f.read_at(at + 4096 - 4, &mut tail),
            Ok(4),
            "the rest of the initialised block is still part of the file"
        );
        assert_eq!(tail, [0u8; 4]);
    }

    #[test]
    fn a_bigalloc_image_writes_and_reads_through_blocks() {
        let Some(path) = std::env::var("MPOS_EXT4_BIGALLOC_IMG").ok() else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the bigalloc image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert!(!fs.read_only(), "a bigalloc volume takes writes now");
        let file = fs.root().lookup("f").expect("the host-written file");
        assert_eq!(
            read_all(&*file, 15),
            b"hello bigalloc\n".to_vec(),
            "a file on a bigalloc volume reads through its extents"
        );
        let stats = fs.statfs().expect("statfs");
        assert_eq!(stats.bsize, 1024, "block size");
        assert_eq!(stats.blocks, 32768, "block count from the superblock");
        assert_eq!(
            stats.bfree, 32_128,
            "2008 free clusters at sixteen blocks each, on the report"
        );
        // A 30000-byte write = 30 blocks = two clusters: `i_blocks` charges
        // both whole units and the report falls by two clusters' blocks.
        let grow = fs
            .root()
            .create("grow", NodeKind::File, None)
            .expect("create");
        let ino = grow.metadata().ino as u32;
        assert_eq!(grow.write_at(0, &vec![0x5a; 30000]), Ok(30000));
        drop(grow);
        let data = fs.core.read_inode(ino);
        assert_eq!(data.blocks, 64, "two sixteen-block clusters x 32 sectors");
        assert_eq!(
            fs.statfs().expect("statfs").bfree,
            32_128 - 32,
            "two clusters at sixteen blocks each"
        );
        fs.flush_all();
    }

    /// The same write at any cluster ratio: the whole unit is charged and
    /// zeroed, so `i_blocks` and the free count move by whole clusters even
    /// when the write ends mid-way through one. Each ratio gets its own image
    /// (`MPOS_EXT4_BIGALLOC_RATIO_IMG`), from e2fsprogs, so the arithmetic
    /// below is read from that image's superblock rather than assumed.
    #[test]
    fn a_bigalloc_image_at_any_cluster_ratio_writes_and_reads() {
        let Some(path) = std::env::var("MPOS_EXT4_BIGALLOC_RATIO_IMG").ok() else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the bigalloc image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert!(!fs.read_only(), "a bigalloc volume takes writes");
        let ratio = fs.core.sb.blocks_per_cluster() as usize;
        assert!(
            ratio >= 2,
            "this image really has a cluster (ratio {ratio})"
        );
        let before = fs.statfs().expect("statfs");
        assert_eq!(before.bsize, 1024, "block size");
        let hello = fs.root().lookup("f").expect("the host-written file");
        assert_eq!(
            read_all(&*hello, 15),
            b"hello bigalloc\n".to_vec(),
            "the file reads through its extents at ratio {ratio}"
        );
        let grow = fs
            .root()
            .create("grow", NodeKind::File, None)
            .expect("create");
        let ino = grow.metadata().ino as u32;
        assert_eq!(grow.write_at(0, &vec![0x5a; 30000]), Ok(30000));
        drop(grow);
        let data = fs.core.read_inode(ino);
        // 30000 bytes = 30 blocks, rounded up to whole clusters; each whole
        // unit is charged at 2 sectors a block.
        let units = 30usize.div_ceil(ratio);
        let want_blocks = (units * ratio * 2) as u32;
        assert_eq!(
            data.blocks, want_blocks,
            "{units} clusters at ratio {ratio}"
        );
        let after = fs.statfs().expect("statfs");
        assert_eq!(
            after.bfree,
            before.bfree - (units * ratio) as u64,
            "{units} clusters at ratio {ratio}"
        );
        fs.flush_all();
    }

    /// §3.111: a **backup** group's bitmap is laid down without stealing its
    /// free count. A backup group's descriptor already excludes its
    /// superblock copy, the descriptor copy and the reserved GDT (measured:
    /// 257 blocks, free 7935 of 8192 on a 32 MiB 1 KiB image), while `own`
    /// counted only the group's bitmaps and table - which `flex_bg` packs in
    /// group 0, so `own` was zero and the delta stole 257 free blocks. The fix
    /// counts the backup copy in `own`; this pin spills one block into the
    /// virgin backup group and reads the count.
    #[test]
    fn a_virgin_backup_group_is_laid_down_without_stealing_its_free_count() {
        let Ok(path) = std::env::var("MPOS_EXT4_BACKUP_UNINIT_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the virgin-backup-group image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev.clone());
        let _ = fs.root().unlink("fill");
        let first = u64::from(fs.core.sb.first_data_block);
        let bpg = u64::from(fs.core.sb.blocks_per_group);
        let mut virgin = None;
        let mut before = 0u64;
        for g in 0..fs.core.groups {
            let group = fs.core.group(g);
            if group.flags & mpos_ext4::superblock::GROUP_BLOCK_UNINIT != 0 {
                virgin = Some(g);
                break;
            }
            before += u64::from(group.free_blocks);
        }
        let virgin = virgin.expect("an image with a virgin block bitmap");
        let group = fs.core.group(virgin);
        let start = first + u64::from(virgin) * bpg;
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(start, 0, &mut page);
        assert_eq!(
            u16::from_le_bytes([page[56], page[57]]),
            0xEF53,
            "the virgin group found is a backup (its first block is a superblock copy)"
        );
        assert_eq!(
            u64::from(group.free_blocks) + 257,
            bpg,
            "a virgin backup group excludes its 257-block copy already ({})",
            group.free_blocks
        );
        let fill = (before as usize + 1) * 1024;
        let bytes: alloc::vec::Vec<u8> = (0..fill).map(|i| (i * 7 + 3) as u8).collect();
        let f = fs
            .root()
            .create("fill", NodeKind::File, None)
            .expect("create");
        f.write_at(0, &bytes).expect("fill the earlier groups");
        let group = fs.core.group(virgin);
        assert_eq!(
            group.flags & mpos_ext4::superblock::GROUP_BLOCK_UNINIT,
            0,
            "the backup group that served the allocation is no longer virgin"
        );
        assert_eq!(
            group.free_blocks,
            bpg as u32 - 257 - 1,
            "the count moves by the block taken, not by the copy it laid down"
        );
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(group.block_bitmap, 0, &mut page);
        assert_eq!(&page[..32], &[0xffu8; 32], "the 257-block copy is marked");
        assert_eq!(page[32] & 0b11, 0b11, "the 257th bit and the block taken");
        assert_eq!(page[32] & 0b1111_1100, 0, "and nothing beyond it");
        assert_eq!(&page[33..64], &[0u8; 31], "the rest of the map is clear");
        fs.core.flush_all();
        drop(fs);
        let again = mounted(dev);
        assert!(again.root().lookup("fill").is_ok());
    }

    /// §3.111: a virgin **flex leader** hosts every member's metadata in its
    /// own range and its descriptor already excludes all of it (measured:
    /// 8 x 514 = 4112 bits, free 4080 of 8192 on a `-G 8` 1 KiB volume), so
    /// laying the leader down must count each member's blocks as already
    /// netted, not just its own 514.
    ///
    /// The state itself is **not valid**: a leader's inode table sits in its
    /// own range, so e2fsck refuses such an image (`组 8 块已被使用，但组被
    /// 标记为 BLOCK_UNINIT`); this pin exercises the arithmetic of a defensive
    /// path, not an on-disk contract (`docs/notes/` §3.112).
    #[test]
    fn a_virgin_flex_leader_is_laid_down_without_stealing_its_members_copies() {
        let Ok(path) = std::env::var("MPOS_EXT4_FLEX_UNINIT_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the virgin-flex-leader image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev.clone());
        let bpg_u = u64::from(fs.core.sb.blocks_per_group);
        let leader = (0..fs.core.groups)
            .find(|g| {
                let group = fs.core.group(*g);
                group.flags & mpos_ext4::superblock::GROUP_BLOCK_UNINIT != 0
                    && u64::from(group.free_blocks) + 8 * 514 == bpg_u
            })
            .expect("the crafted image leaves one flex leader virgin");
        let group = fs.core.group(leader);
        assert!(
            group.flags & mpos_ext4::superblock::GROUP_BLOCK_UNINIT != 0,
            "the crafted image leaves the second flex's leader virgin"
        );
        let bpg = u64::from(fs.core.sb.blocks_per_group);
        assert_eq!(
            u64::from(group.free_blocks) + 8 * 514,
            bpg,
            "the leader's descriptor already excludes all eight groups' 514 metadata blocks ({})",
            group.free_blocks
        );
        fs.core.init_block_group(leader);
        let group = fs.core.group(leader);
        assert_eq!(
            group.flags & mpos_ext4::superblock::GROUP_BLOCK_UNINIT,
            0,
            "the leader is laid down"
        );
        assert_eq!(
            group.free_blocks,
            bpg as u32 - 8 * 514,
            "the count does not move: every block the leader marked was already netted out"
        );
        let mut page = alloc::vec![0u8; fs.core.block_size()];
        fs.core.read_bytes(group.block_bitmap, 0, &mut page);
        assert_eq!(
            &page[..8 * 514 / 8],
            &[0xffu8; 8 * 514 / 8],
            "all 4112 metadata bits are marked"
        );
        assert_eq!(page[8 * 514 / 8], 0, "and nothing beyond them");
        fs.core.flush_all();
        drop(fs);
        let again = mounted(dev);
        assert_eq!(again.core.group(leader).flags & 0x2, 0);
    }

    /// §3.109: a full one-level index root grows a second level. The image's
    /// root names 123 leaves (count == limit), so the first long name that
    /// does not fit a leaf splits the leaf and then the root; the directory
    /// keeps every name and `e2fsck -fn` on the written copy is clean.
    ///
    /// The counterfactual is the shape this replaced: with the growth refused
    /// (`NoSpace`), the create answers `NoSpace` at `zz00786` - measured when
    /// the door did not exist.
    #[test]
    fn a_full_one_level_root_grows_a_second_level() {
        let Ok(path) = std::env::var("MPOS_EXT4_ROOTFULL_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the rootfull image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let mut made = Vec::new();
        for i in 0..380u32 {
            let name = alloc::format!("z{i:04}{}", "y".repeat(240));
            fs.root()
                .create(&name, NodeKind::File, None)
                .unwrap_or_else(|e| panic!("create {i}: {e:?}"));
            made.push(name);
        }
        fs.flush_all();
        let dir = fs.core.read_inode(2);
        let root_disk = fs.core.bmap_lookup(&dir, 0).expect("the root block");
        let mut root = vec![0u8; 1024];
        fs.core.read_bytes(root_disk, 0, &mut root);
        assert_eq!(root[30], 1, "the root grew one level (indirect_levels)");
        let count = u16::from_le_bytes([root[34], root[35]]);
        assert!(count >= 2, "the grown root names at least two nodes");
        let limit = u16::from_le_bytes([root[32], root[33]]);
        assert_eq!(limit, 123, "a metadata_csum root's limit is 123");
        // Every node the root names is an interior node, not a leaf: its own
        // limit is the node limit (126) and it holds at least one entry.
        for i in 0..count as usize {
            let block = if i == 0 {
                u32::from_le_bytes([root[36], root[37], root[38], root[39]]) as u64
            } else {
                let h = 40 + 8 * (i - 1);
                u32::from_le_bytes([root[h + 4], root[h + 5], root[h + 6], root[h + 7]]) as u64
            };
            let disk = fs.core.bmap_lookup(&dir, block).expect("a node block");
            let mut node = vec![0u8; 1024];
            fs.core.read_bytes(disk, 0, &mut node);
            assert_eq!(
                u16::from_le_bytes([node[8], node[9]]),
                126,
                "a node under a metadata_csum root has limit 126"
            );
            assert!(
                u16::from_le_bytes([node[10], node[11]]) > 0,
                "a node has entries"
            );
        }
        assert!(fs.root().lookup(&made[0]).is_ok(), "the first name");
        assert!(
            fs.root().lookup(&made[made.len() - 1]).is_ok(),
            "the last name"
        );
        // 370 names the fixture already carried + `.`/`..` + the 380 created.
        assert_eq!(fs.root().read_dir().expect("read_dir").len(), 752);
        fs.flush_all();
    }

    /// Give a fixture an orphan file: inode 9 is an extent-mapped one-block
    /// file at block 100, its block names `entries` and ends with the measured
    /// magic and (when the volume carries them) a checksum, and the superblock
    /// claims `orphan_file` + `orphan_present`. The entries' inodes are
    /// hand-built by the caller (§3.70).
    fn install_orphan_file(dev: &MemDev, entries: &[u32]) {
        let first = 100u64;
        let mut data = InodeData::EMPTY;
        data.mode = S_IFREG | 0o600;
        data.size = 1024;
        data.links = 1;
        data.blocks = 2;
        data.flags = INODE_EXTENTS_FL;
        let mut root = [0u8; 60];
        mpos_ext4::extent::ext_init_header(&mut root, 0);
        mpos_ext4::extent::ext_write_leaf(&mut root, 0, 0, 1, first);
        mpos_ext4::extent::ext_set_entries(&mut root, 1);
        mpos_ext4::extent::ext_put_root(&mut data, &root);
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let at = ext4_inode_at(9);
            disk[at..at + EXT4_INODE_SIZE].fill(0);
            let mut record = [0u8; INODE_PARSED];
            data.store(&mut record);
            disk[at..at + INODE_PARSED].copy_from_slice(&record);
            let at = first as usize * 1024;
            disk[at..at + 1024].fill(0);
            for (i, ino) in entries.iter().enumerate() {
                set32(&mut disk, at + i * 4, *ino);
            }
            set32(&mut disk, at + 1016, 0x0b10_ca04);
            let compat = le32(&disk, 1024 + 92);
            set32(&mut disk, 1024 + 92, compat | COMPAT_ORPHAN_FILE);
            let ro = le32(&disk, 1024 + 100);
            set32(
                &mut disk,
                1024 + 100,
                ro | mpos_ext4::superblock::ROCOMPAT_ORPHAN_PRESENT,
            );
            set32(&mut disk, 1024 + 640, 9);
        });
    }

    /// Write a journal into a fixture: inode 8 maps blocks 100.. to `log`, its
    /// first block being the jbd2 superblock. Returns the filesystem's uuid.
    fn install_journal(dev: &MemDev, log: &[[u8; 1024]]) -> [u8; 16] {
        let first = 100u64;
        let count = log.len() as u64;
        let mut data = InodeData::EMPTY;
        data.mode = S_IFREG | 0o600;
        data.size = count * 1024;
        data.links = 1;
        data.blocks = (count as u32) * 2;
        data.flags = INODE_EXTENTS_FL;
        data.file_acl = 0;
        let mut root = [0u8; 60];
        mpos_ext4::extent::ext_init_header(&mut root, 0);
        mpos_ext4::extent::ext_write_leaf(&mut root, 0, 0, count as u16, first);
        mpos_ext4::extent::ext_set_entries(&mut root, 1);
        mpos_ext4::extent::ext_put_root(&mut data, &root);
        let mut uuid = [0u8; 16];
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let at = ext4_inode_at(8);
            disk[at..at + EXT4_INODE_SIZE].fill(0);
            let mut record = [0u8; INODE_PARSED];
            data.store(&mut record);
            disk[at..at + INODE_PARSED].copy_from_slice(&record);
            for (i, block) in log.iter().enumerate() {
                let at = (first as usize + i) * 1024;
                disk[at..at + 1024].copy_from_slice(block);
            }
            let compat = le32(&disk, 1024 + 92);
            set32(&mut disk, 1024 + 92, compat | COMPAT_HAS_JOURNAL);
            uuid.copy_from_slice(&disk[1024 + 104..1024 + 120]);
        });
        uuid
    }

    fn journal_header(kind: u32, sequence: u32) -> [u8; 1024] {
        let mut block = [0u8; 1024];
        block[0..4].copy_from_slice(&mpos_ext4::journal::MAGIC.to_be_bytes());
        block[4..8].copy_from_slice(&kind.to_be_bytes());
        block[8..12].copy_from_slice(&sequence.to_be_bytes());
        block
    }

    #[test]
    fn a_journal_whose_log_cannot_be_replayed_stays_read_only() {
        // The feature bit says a journal exists, inode 8 is empty: nothing can
        // be replayed, so the honest mode is the old one - and `remount,rw`
        // cannot promise what this mount could not read (§3.61).
        let dev = format_ext4();
        ext4_feature(&dev, 1024 + 92, COMPAT_HAS_JOURNAL);
        let fs = mounted(Arc::new(dev));
        assert!(fs.read_only(), "a journal this mount could not read");
        fs.set_read_only(false);
        assert!(fs.read_only(), "and the refusal does not wash off");
        assert_eq!(
            read_all(&*fs.root().lookup("hello").expect("hello"), 11),
            b"hello world".to_vec(),
            "a volume worth reading is read"
        );
    }

    #[test]
    fn a_committed_journal_is_replayed_when_the_volume_mounts() {
        // One transaction §3.58 measured: descriptor, its data block, commit.
        let dev = Arc::new(format_ext4());
        let mut log = [[0u8; 1024]; 4];
        log[0][0..4].copy_from_slice(&mpos_ext4::journal::MAGIC.to_be_bytes());
        log[0][4..8].copy_from_slice(&mpos_ext4::journal::SUPERBLOCK_V2.to_be_bytes());
        log[0][16..20].copy_from_slice(&4u32.to_be_bytes()); // s_maxlen
        log[0][20..24].copy_from_slice(&1u32.to_be_bytes()); // s_first
        log[0][24..28].copy_from_slice(&1u32.to_be_bytes()); // s_sequence
        log[0][28..32].copy_from_slice(&1u32.to_be_bytes()); // s_start
        log[1] = journal_header(mpos_ext4::journal::DESCRIPTOR, 1);
        let mut tag = [0u8; 8];
        tag[0..4].copy_from_slice(&EXT4_HELLO_BLOCK.to_be_bytes());
        tag[6..8].copy_from_slice(&mpos_ext4::journal::TAG_LAST.to_be_bytes());
        log[1][12..20].copy_from_slice(&tag);
        log[2][..12].copy_from_slice(b"replayed!!!\n");
        log[3] = journal_header(mpos_ext4::journal::COMMIT, 1);
        let uuid = install_journal(&dev, &log);
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let descriptor = 101 * 1024 + 20;
            disk[descriptor..descriptor + 16].copy_from_slice(&uuid);
        });
        ext4_feature(&dev, 1024 + 96, INCOMPAT_RECOVER);
        let fs = mounted(dev.clone());
        assert!(!fs.read_only(), "a replayed journal means writes");
        assert_eq!(
            read_all(&*fs.root().lookup("hello").expect("hello"), 11),
            b"replayed!!!".to_vec(),
            "the committed write landed before the mount was handed out"
        );
        let (journal, _) = fs.core.read_journal().expect("the journal");
        assert_eq!(
            u32::from_be_bytes([journal[24], journal[25], journal[26], journal[27]]),
            3
        );
        assert_eq!(
            u32::from_be_bytes([journal[28], journal[29], journal[30], journal[31]]),
            0
        );
        crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            assert_eq!(
                le32(&disk, 1024 + 96) & INCOMPAT_RECOVER,
                0,
                "RECOVER cleared"
            );
        });
        fs.set_read_only(false);
        assert!(!fs.read_only(), "a replayed volume remounts read-write");
    }

    /// A log whose descriptor names **block 0** is a log, not a torn one.
    ///
    /// On a 4 KiB-block volume the superblock's home is block 0, so every
    /// transaction that touches the free counters journals it; the parser
    /// refused such a tag as a torn tag array, and a crashed guest therefore
    /// mounted read-only on the log it had written itself (`§3.131`).
    #[test]
    fn a_log_that_names_block_zero_is_replayed() {
        let dev = Arc::new(format_ext4());
        let mut log = [[0u8; 1024]; 4];
        log[0][0..4].copy_from_slice(&mpos_ext4::journal::MAGIC.to_be_bytes());
        log[0][4..8].copy_from_slice(&mpos_ext4::journal::SUPERBLOCK_V2.to_be_bytes());
        log[0][16..20].copy_from_slice(&4u32.to_be_bytes()); // s_maxlen
        log[0][20..24].copy_from_slice(&1u32.to_be_bytes()); // s_first
        log[0][24..28].copy_from_slice(&1u32.to_be_bytes()); // s_sequence
        log[0][28..32].copy_from_slice(&1u32.to_be_bytes()); // s_start
        log[1] = journal_header(mpos_ext4::journal::DESCRIPTOR, 1);
        let mut tag = [0u8; 8];
        tag[6..8].copy_from_slice(&mpos_ext4::journal::TAG_LAST.to_be_bytes());
        log[1][12..20].copy_from_slice(&tag); // block 0, the superblock's home
        log[2][..12].copy_from_slice(b"zero-block!!");
        log[3] = journal_header(mpos_ext4::journal::COMMIT, 1);
        let uuid = install_journal(&dev, &log);
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let descriptor = 101 * 1024 + 20;
            disk[descriptor..descriptor + 16].copy_from_slice(&uuid);
        });
        ext4_feature(&dev, 1024 + 96, INCOMPAT_RECOVER);
        let fs = mounted(dev.clone());
        assert!(
            !fs.read_only(),
            "a descriptor naming block 0 is a log this driver replays"
        );
        crate::sync::irq::with(|cs| {
            let disk = dev.bytes.borrow(cs).borrow();
            assert_eq!(&disk[..12], b"zero-block!!", "the committed block landed");
        });
    }

    #[test]
    fn a_transaction_that_wraps_past_the_logs_end_is_replayed() {
        // §3.88 measured with e2fsprogs: the log is a ring from `first` to
        // `maxlen - 1`, so a descriptor on the last block continues at block 1.
        let dev = Arc::new(format_ext4());
        let mut log = [[0u8; 1024]; 4];
        log[0][0..4].copy_from_slice(&mpos_ext4::journal::MAGIC.to_be_bytes());
        log[0][4..8].copy_from_slice(&mpos_ext4::journal::SUPERBLOCK_V2.to_be_bytes());
        log[0][16..20].copy_from_slice(&4u32.to_be_bytes()); // s_maxlen
        log[0][20..24].copy_from_slice(&1u32.to_be_bytes()); // s_first
        log[0][24..28].copy_from_slice(&1u32.to_be_bytes()); // s_sequence
        log[0][28..32].copy_from_slice(&3u32.to_be_bytes()); // s_start = last block
        log[3] = journal_header(mpos_ext4::journal::DESCRIPTOR, 1);
        let mut tag = [0u8; 8];
        tag[0..4].copy_from_slice(&EXT4_HELLO_BLOCK.to_be_bytes());
        tag[6..8].copy_from_slice(&mpos_ext4::journal::TAG_LAST.to_be_bytes());
        log[3][12..20].copy_from_slice(&tag);
        log[1][..12].copy_from_slice(b"wrapped-log\n");
        log[2] = journal_header(mpos_ext4::journal::COMMIT, 1);
        let uuid = install_journal(&dev, &log);
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let descriptor = 103 * 1024 + 20;
            disk[descriptor..descriptor + 16].copy_from_slice(&uuid);
        });
        ext4_feature(&dev, 1024 + 96, INCOMPAT_RECOVER);
        let fs = mounted(dev.clone());
        assert!(!fs.read_only(), "a replayed journal means writes");
        assert_eq!(
            read_all(&*fs.root().lookup("hello").expect("hello"), 12),
            b"wrapped-log\n".to_vec(),
            "the wrapped transaction landed before the mount was handed out"
        );
        let (journal, _) = fs.core.read_journal().expect("the journal");
        assert_eq!(
            u32::from_be_bytes([journal[24], journal[25], journal[26], journal[27]]),
            3
        );
        assert_eq!(
            u32::from_be_bytes([journal[28], journal[29], journal[30], journal[31]]),
            0
        );
    }

    #[test]
    fn a_committed_64bit_journal_is_replayed_when_the_volume_mounts() {
        // The same one transaction as the committed-journal pin, but the
        // journal declares `64BIT`: every tag carries a high block-number word
        // and is 12 bytes (measured against `e2fsck`; §3.116). The replay must
        // read the wide tag and land the committed write.
        let dev = Arc::new(format_ext4());
        let mut log = [[0u8; 1024]; 4];
        log[0][0..4].copy_from_slice(&mpos_ext4::journal::MAGIC.to_be_bytes());
        log[0][4..8].copy_from_slice(&mpos_ext4::journal::SUPERBLOCK_V2.to_be_bytes());
        log[0][16..20].copy_from_slice(&4u32.to_be_bytes()); // s_maxlen
        log[0][20..24].copy_from_slice(&1u32.to_be_bytes()); // s_first
        log[0][24..28].copy_from_slice(&1u32.to_be_bytes()); // s_sequence
        log[0][28..32].copy_from_slice(&1u32.to_be_bytes()); // s_start
        log[0][40..44].copy_from_slice(&mpos_ext4::journal::INCOMPAT_64BIT.to_be_bytes());
        log[1] = journal_header(mpos_ext4::journal::DESCRIPTOR, 1);
        let mut tag = [0u8; 12];
        tag[0..4].copy_from_slice(&EXT4_HELLO_BLOCK.to_be_bytes());
        tag[6..8].copy_from_slice(&mpos_ext4::journal::TAG_LAST.to_be_bytes());
        log[1][12..24].copy_from_slice(&tag);
        log[2][..12].copy_from_slice(b"wide-tags!!\n");
        log[3] = journal_header(mpos_ext4::journal::COMMIT, 1);
        let uuid = install_journal(&dev, &log);
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let descriptor = 101 * 1024 + 24;
            disk[descriptor..descriptor + 16].copy_from_slice(&uuid);
        });
        ext4_feature(&dev, 1024 + 96, INCOMPAT_RECOVER);
        let fs = mounted(dev.clone());
        assert!(!fs.read_only(), "a replayed wide-tag journal means writes");
        assert_eq!(
            read_all(&*fs.root().lookup("hello").expect("hello"), 11),
            b"wide-tags!!".to_vec(),
            "the wide-tag committed write landed before the mount was handed out"
        );
    }

    #[test]
    fn a_volume_never_marked_cleanly_unmounted_mounts_read_only() {
        let dev = Arc::new(format_ext4());
        // Clear EXT2_VALID_FS from s_state: the marker a crash leaves behind.
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            disk[1024 + 58] = 0;
        });
        let fs = mounted(dev.clone());
        assert!(fs.read_only(), "mid-repair is not a state to write through");
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            disk[1024 + 58] = STATE_VALID_FS as u8;
        });
        assert!(
            !mounted(dev).read_only(),
            "the refusal belongs to the marker, not to the volume"
        );
    }

    #[test]
    fn the_modern_compat_table_tolerates_orphan_file_and_refuses_the_unknown() {
        // A default 2026 mke2fs image sets compat 0x103c - journal, attr,
        // resize, dir_index, orphan_file. Refusing the last one would refuse
        // every modern volume over a bit this driver simply never writes.
        let dev = format_ext4();
        ext4_feature(&dev, 1024 + 92, COMPAT_ORPHAN_FILE);
        let fs = mounted(Arc::new(dev));
        assert!(!fs.read_only(), "orphan_file is a bit we leave alone");
        // The same word with an un-named bit is a format we have not read
        // the meaning of: refusal, not guesswork.
        let dev = format_ext4();
        ext4_feature(&dev, 1024 + 92, 1 << 7);
        assert!(
            Ext4Fs::mount(Arc::new(dev)).is_err(),
            "an unknown compat bit refuses the mount"
        );
    }

    /// A real file as a block device, for the one test that holds ground
    /// truth: an image the host's own mke2fs made.
    struct FileDev {
        file: std::fs::File,
        sectors: u64,
    }

    impl BlockDev for FileDev {
        fn capacity_sectors(&self) -> u64 {
            self.sectors
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = &self.file;
            file.seek(SeekFrom::Start(offset)).expect("seek");
            file.read_exact(buf).expect("read");
        }

        fn write_at(&self, offset: u64, buf: &[u8]) {
            use std::io::{Seek, SeekFrom, Write};
            let mut file = &self.file;
            file.seek(SeekFrom::Start(offset)).expect("seek");
            file.write_all(buf).expect("write");
        }
    }

    /// Read a large file through this driver and write it to
    /// `MPOS_BIGFILE_OUT`, so the host can hash-compare it against `debugfs`
    /// ground truth. A large-file/extent-tree read slip corrupts a high offset
    /// only - exactly what small-file round-trips cannot catch.
    ///
    /// The subject is `usr/lib/libcrypto.so.3`: 4.5 MB, so its high offsets ride
    /// the extent tree, and it is a file **both** machines' package lists
    /// guarantee, because `apk-tools` links it. The fixture used to be
    /// `usr/bin/fish` - a program an image can stop carrying, and one this
    /// image did, which makes an instrument whose subject has left the machine
    /// one that fails for a reason that is not the driver's.
    #[test]
    fn a_large_file_reads_through_the_driver_byte_for_byte() {
        let Ok(img) = std::env::var("MPOS_EXT4_IMG") else {
            return;
        };
        let Ok(out) = std::env::var("MPOS_BIGFILE_OUT") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&img)
            .expect("image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let bin = fs
            .root()
            .lookup("usr")
            .expect("usr")
            .lookup("lib")
            .expect("lib")
            .lookup("libcrypto.so.3")
            .expect("libcrypto.so.3");
        let size = bin.metadata().size as usize;
        assert!(size > 1 << 20, "libcrypto is a multi-megabyte binary");
        // Read it in small chunks, the way a reader with a modest buffer does.
        let mut got: Vec<u8> = Vec::with_capacity(size);
        let mut off = 0u64;
        while (got.len()) < size {
            let mut chunk = vec![0u8; 4096];
            let n = bin.read_at(off, &mut chunk).expect("read_at");
            assert!(n > 0, "progress at offset {off}");
            got.extend_from_slice(&chunk[..n]);
            off += n as u64;
        }
        std::fs::write(&out, &got).expect("write out");
    }

    /// Mount an image made by the host's mke2fs and read what it wrote - the
    /// fixture above is built from the spec and cannot disagree with it, so
    /// the real thing is the only check that the spec was read right. Skipped
    /// unless `MPOS_EXT4_IMG` names an image; `docs/notes/probes/verify-ext4.sh`
    /// makes one and runs this against it.
    #[test]
    fn an_image_the_host_mke2fs_made_mounts_and_reads() {
        let Ok(path) = std::env::var("MPOS_EXT4_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let names: Vec<String> = fs
            .root()
            .read_dir()
            .expect("readdir")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(names.contains(&String::from("hello.txt")), "{names:?}");
        let hello = fs.root().lookup("hello.txt").expect("hello.txt");
        assert_eq!(
            read_all(&*hello, 64),
            b"hello from mke2fs\n".to_vec(),
            "the file mke2fs wrote reads back"
        );
        let deep = fs
            .root()
            .lookup("sub")
            .expect("the directory")
            .lookup("deep.txt")
            .expect("deep.txt");
        assert_eq!(read_all(&*deep, 64), b"deep enough\n".to_vec());
    }

    /// Read an external xattr block that e2fsprogs wrote (`debugfs -R "ea_set
    /// f user.big <300 bytes>"` on an image made by `mke2fs`), proving this
    /// reader decodes the reference layout and not merely its own writer's
    /// round-trip. Skipped unless `MPOS_EXT4_XATTR_IMG` names such an image;
    /// its value is the 300 bytes 0x7e.
    #[test]
    fn an_external_attribute_from_a_real_image_reads_back() {
        use crate::vfs::xattr::XattrOps;
        let Ok(path) = std::env::var("MPOS_EXT4_XATTR_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let f = fs.root().lookup("f").expect("the file e2fsprogs made");
        let store = f.xattr_store().expect("a store");
        assert_eq!(store.get("user.big", None), Ok(300), "the size probe");
        let mut back = vec![0u8; 300];
        assert_eq!(store.get("user.big", Some(&mut back)), Ok(300));
        assert_eq!(back, vec![0x7eu8; 300], "the bytes e2fsprogs stored");
        // The same inode also carries an in-inode attribute, so this pins the
        // merged store: one name from the extra area, one from the block.
        assert_eq!(store.get("user.small", None), Ok(2));
        let mut small = [0u8; 2];
        assert_eq!(store.get("user.small", Some(&mut small)), Ok(2));
        assert_eq!(&small, b"ok");
        assert_eq!(store.list(None), Ok(b"user.small\0user.big\0".len()));
    }

    /// Read a value out of a hidden attribute inode that libext2fs wrote
    /// (`ext2fs_xattr_set` on a `mke2fs -O ea_inode` image): the reference
    /// library externalizes a 60000-byte value, so this pins the inode-backed
    /// decode - entry reference, hidden inode's size, and the value's CRC in
    /// its atime - against the reference writer, not against our own.
    /// Skipped unless `MPOS_EXT4_EA_IMG` names such an image ("f" carries
    /// `user.huge` = 60000 bytes of 0x5a).
    #[test]
    fn an_ea_inode_attribute_from_a_real_image_reads_back() {
        use crate::vfs::xattr::XattrOps;
        let Ok(path) = std::env::var("MPOS_EXT4_EA_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let f = fs.root().lookup("f").expect("the file libext2fs made");
        let store = f.xattr_store().expect("a store");
        assert_eq!(store.get("user.huge", None), Ok(60_000), "the size probe");
        let mut back = vec![0u8; 60_000];
        assert_eq!(store.get("user.huge", Some(&mut back)), Ok(60_000));
        assert!(
            back.iter().all(|&b| b == 0x5a),
            "the bytes libext2fs stored"
        );
    }

    /// Deleting a file releases the storage its attributes name: the external
    /// block and the hidden inodes are named by the record the delete zeroes,
    /// so the delete is the only door that can give them back.
    #[test]
    fn deleting_a_file_gives_its_attribute_storage_back() {
        use crate::vfs::xattr::XattrOps;
        let dev = Arc::new(format_ext4());
        ext4_feature(&dev, 1024 + 96, mpos_ext4::superblock::INCOMPAT_EA_INODE);
        let before = free_counts(&dev);
        let fs = mounted(dev.clone());

        let (_ino_a, block_a, ea) = {
            let root = fs.root();
            let a = root.create("a", NodeKind::File, None).expect("create a");
            let ino_a = a.number() as u32;
            let store_a = a.xattr_store().expect("a store");
            // 300 bytes leave the extra area: the set moves to a block.
            assert_eq!(store_a.set("user.block", &vec![0x3cu8; 300], 0), Ok(()));
            let data_a = InodeData::parse(&fs.core.inode_record(ino_a).expect("record"));
            assert_ne!(data_a.file_acl, 0, "the block form names a block");

            let b = root.create("b", NodeKind::File, None).expect("create b");
            let ino_b = b.number() as u32;
            let store_b = b.xattr_store().expect("a store");
            // 2000 bytes are two 1 KiB blocks: only a hidden inode holds them.
            assert_eq!(store_b.set("user.hidden", &vec![0x5au8; 2000], 0), Ok(()));
            let attrs = mpos_ext4::xattr::Attributes::from_record(
                &fs.core.inode_record(ino_b).expect("record"),
            );
            let ea = attrs.entries[0].inode.expect("an inode-backed entry");
            (ino_a, data_a.file_acl as u64, ea)
        };
        // Before the deletes: a's block, b's hidden inode and b's two data
        // blocks are allocated, and the two files plus the hidden inode took
        // three inode numbers.
        assert_eq!(
            flushed_counts(&fs, &dev),
            (before.0 - 3, before.1 - 3),
            "one block, one hidden inode, two hidden data blocks, three inodes"
        );

        let root = fs.root();
        root.unlink("a").expect("unlink a");
        assert_eq!(
            flushed_counts(&fs, &dev),
            (before.0 - 2, before.1 - 2),
            "a's block and inode went back"
        );
        assert!(!block_used(&dev, block_a), "a's block is free again");

        root.unlink("b").expect("unlink b");
        assert_eq!(
            flushed_counts(&fs, &dev),
            before,
            "b's hidden inode and its data blocks went back"
        );
        let gone = InodeData::parse(&fs.core.inode_record(ea).expect("the record"));
        assert_eq!(
            (gone.size, gone.links, gone.blocks),
            (0, 0, 0),
            "the hidden inode was released, not leaked"
        );
        assert_eq!(
            free_counts(&dev),
            before,
            "the disk's own counts end where they started"
        );
    }

    /// One hidden inode named by two files' entries (the manufactured shared
    /// image): removing the attribute from one file only drops its reference;
    /// the other keeps reading the value, and only the second removal frees the
    /// inode. Run the image through `e2fsck -fn` after the test.
    #[test]
    fn a_shared_hidden_inode_is_released_by_its_count() {
        use crate::vfs::xattr::XattrOps;
        let Ok(path) = std::env::var("MPOS_EXT4_SHARED_EA") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let root = fs.root();
        let f = root.lookup("f").expect("f");
        let g = root.lookup("g").expect("g");
        let ino_f = f.number() as u32;
        let f_store = f.xattr_store().expect("a store");
        let g_store = g.xattr_store().expect("a store");

        let ea = mpos_ext4::xattr::Attributes::from_record(
            &fs.core.inode_record(ino_f).expect("f's record"),
        )
        .entries[0]
            .inode
            .expect("f names the hidden inode");
        assert_eq!(
            mpos_ext4::xattr::inode_ref(&fs.core.inode_record(ea).expect("the hidden record")),
            2,
            "the manufactured image carries two references"
        );

        assert_eq!(g_store.remove("user.huge"), Ok(()));
        assert_eq!(
            mpos_ext4::xattr::inode_ref(&fs.core.inode_record(ea).expect("the hidden record")),
            1,
            "one reference went with g's entry"
        );
        assert_eq!(f_store.get("user.huge", None), Ok(60_000), "f still reads");
        let mut back = vec![0u8; 60_000];
        assert_eq!(f_store.get("user.huge", Some(&mut back)), Ok(60_000));
        assert!(back.iter().all(|&b| b == 0x5a));

        assert_eq!(f_store.remove("user.huge"), Ok(()));
        let last = InodeData::parse(&fs.core.inode_record(ea).expect("the record"));
        assert_eq!(
            (last.size, last.links, last.blocks),
            (0, 0, 0),
            "the last reference frees the inode"
        );
        fs.flush_all();
    }

    /// One xattr block named by two files' `i_file_acl` (the manufactured
    /// shared image): a set on the shared block must not write through the
    /// other file - it gets a fresh block and merely drops its reference to the
    /// old one. Run the image through `e2fsck -fn` after the test.
    #[test]
    fn a_shared_block_is_released_by_its_count() {
        use crate::vfs::xattr::XattrOps;
        let Ok(path) = std::env::var("MPOS_EXT4_SHARED_BLK") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let root = fs.root();
        let f = root.lookup("f").expect("f");
        let g = root.lookup("g").expect("g");
        let f_ino = f.number() as u32;
        let g_ino = g.number() as u32;
        let f_store = f.xattr_store().expect("a store");
        let g_store = g.xattr_store().expect("a store");

        let shared =
            u64::from(InodeData::parse(&fs.core.inode_record(f_ino).expect("f's record")).file_acl);
        assert_ne!(shared, 0, "the manufactured image shares one block");
        assert_eq!(
            InodeData::parse(&fs.core.inode_record(g_ino).expect("g's record")).file_acl as u64,
            shared
        );
        let block = fs.core.xattr_block(shared).expect("the shared block reads");
        assert_eq!(
            mpos_ext4::xattr::block_refcount(&block),
            2,
            "two inodes name the block"
        );

        let fresh = vec![0x11u8; 300];
        assert_eq!(g_store.set("user.small", &fresh, 0), Ok(()));
        let g_data = InodeData::parse(&fs.core.inode_record(g_ino).expect("g's record"));
        assert_ne!(
            u64::from(g_data.file_acl),
            shared,
            "a shared block is replaced, not rewritten"
        );
        let mut g_back = vec![0u8; 300];
        assert_eq!(g_store.get("user.small", Some(&mut g_back)), Ok(300));
        assert_eq!(g_back, fresh);
        let mut f_back = vec![0u8; 300];
        assert_eq!(f_store.get("user.small", Some(&mut f_back)), Ok(300));
        assert_eq!(f_back, vec![0x3cu8; 300], "the other file is untouched");
        let old = fs
            .core
            .xattr_block(shared)
            .expect("the old block still reads");
        assert_eq!(mpos_ext4::xattr::block_refcount(&old), 1);

        let before = fs.statfs().expect("statfs").bfree;
        assert_eq!(f_store.remove("user.small"), Ok(()));
        assert_eq!(
            fs.statfs().expect("statfs").bfree,
            before + 1,
            "the last reference frees the shared block"
        );
        fs.flush_all();
    }

    /// Write an external xattr block through the driver, for the host's
    /// `debugfs` to read back (`ea_get f user.big`) - the referee that says the
    /// bytes this kernel writes are the format's, not a private dialect.
    #[test]
    fn an_attribute_written_by_the_driver_is_readable_by_debugfs() {
        use crate::vfs::xattr::XattrOps;
        let Ok(path) = std::env::var("MPOS_EXT4_XATTR_OUT") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        // The host harness can register a test twice, so a referee image left
        // from the first registration must not make the second an `EEXIST`
        // reading instead of a journal-writer one.
        for name in ["xbig", "xsmall", "xea", "xdel", "xs1", "xs2"] {
            let _ = fs.root().unlink(name);
        }
        fs.flush_all();
        let f = fs
            .root()
            .create("xbig", NodeKind::File, None)
            .expect("create");
        let store = f.xattr_store().expect("a store");
        assert_eq!(store.set("user.big", &vec![0x7eu8; 300], 0), Ok(()));
        // One value larger than a whole block: on an `ea_inode` image the
        // store gives it a hidden inode, which is the half `debugfs` and
        // `e2fsck` have to accept from the reference side.
        let ea_len = 2 * fs.core.block_size() + 7;
        let ea_value: Vec<u8> = (0..ea_len).map(|i| (i % 251) as u8).collect();
        let ea_file = fs
            .root()
            .create("xea", NodeKind::File, None)
            .expect("create xea");
        let ea_store = ea_file.xattr_store().expect("a store");
        assert_eq!(ea_store.set("user.ea", &ea_value, 0), Ok(()));
        let ea_data =
            InodeData::parse(&fs.core.inode_record(ea_file.number() as u32).expect("rec"));
        assert_eq!(ea_data.file_acl, 0, "the hidden-inode form names no block");
        // Two files with one identical value share one hidden inode: the
        // reference side sees a single inode whose count words say two, and
        // `e2fsck -fn` accepts it (§3.52d measured that shape; §3.75 writes it).
        // Larger than a block, so the hidden-inode form is what two entries share
        // at any block size (a 4 KiB volume fits 2500 bytes in one block).
        let shared_value = alloc::vec![0x33u8; 2 * fs.core.block_size() + 11];
        let mut shared_inums = Vec::new();
        for name in ["xs1", "xs2"] {
            let file = fs
                .root()
                .create(name, NodeKind::File, None)
                .expect("create");
            let store = file.xattr_store().expect("a store");
            assert_eq!(store.set("user.same", &shared_value, 0), Ok(()));
            shared_inums.push(hidden_inode_of(&fs, file.number() as u32));
        }
        assert_eq!(
            shared_inums[0], shared_inums[1],
            "an identical value shares the hidden inode it already lives in"
        );
        let shared = fs
            .core
            .inode_record(shared_inums[0])
            .expect("the shared inode");
        assert_eq!(
            mpos_ext4::xattr::inode_ref(&shared),
            2,
            "each entry carries one reference to the shared inode"
        );
        // The same image also carries one attribute that fits the inode's extra
        // area, so the reference tools check both stores in one pass.
        let small = fs
            .root()
            .create("xsmall", NodeKind::File, None)
            .expect("create");
        let small_store = small.xattr_store().expect("a store");
        assert_eq!(small_store.set("user.small", b"ok", 0), Ok(()));
        // A file whose attributes are released by the delete itself: the
        // reference tools check that the block and inode bitmaps, the
        // superblock's free counts and the group descriptor agree after it.
        let doomed = fs
            .root()
            .create("xdel", NodeKind::File, None)
            .expect("create xdel");
        let doomed_store = doomed.xattr_store().expect("a store");
        assert_eq!(doomed_store.set("user.del", &vec![0x42u8; 300], 0), Ok(()));
        drop(doomed_store);
        fs.root().unlink("xdel").expect("unlink xdel");
        assert_eq!(
            fs.root().lookup("xdel").err(),
            Some(VfsError::NoEntry),
            "the name left"
        );
        // §3.82: a rename is one operation, and it must survive the reference
        // tools' replay: the journal holds one transaction for the whole
        // thing, and e2fsck (run on the image by the probe) is the referee
        // that the journal's tag shape is one it accepts.
        let xd1 = fs.root().create("xd1", NodeKind::Dir, None).expect("xd1");
        let xd2 = fs.root().create("xd2", NodeKind::Dir, None).expect("xd2");
        let moved = xd1.create("xs", NodeKind::Dir, None).expect("xs");
        drop(moved);
        xd1.rename_dir_into("xs", &xd2, "xs").expect("rename xs");
        assert_eq!(
            xd1.lookup("xs").err(),
            Some(VfsError::NoEntry),
            "the old name went"
        );
        assert!(xd2.lookup("xs").is_ok(), "the new name arrived");
        fs.flush_all();
    }

    /// The inode checksum folds the reserved word between its two halves, so
    /// a set on an inode whose `l_i_reserved` is not zero must leave the
    /// checksum the reference tools accept. The image named by
    /// `MPOS_EXT4_RESERVED_IMG` carries such an inode (bytes 126..128 =
    /// `0xa5 0xa5`, the checksum e2fsprogs computes and `e2fsck -fn` already
    /// accepted); after this set the same image must still be clean. A fold
    /// that assumes the whole word around the checksum is borrowed answers a
    /// different number here and e2fsck says `其校验和与 inode 不符` (§3.57).
    /// The reader against an image `mke2fs -O inline_data` made (§3.59): three
    /// inline files (3, 70 and 120 bytes - i_block alone, then the tail from
    /// `system.data`) and an inline directory whose body has no dots. The env
    /// var is the image; the writer side does not exist, so the volume must
    /// answer read-only.
    /// A 2 KiB-block volume (log word 1): the same derivation as the 4 KiB
    /// test, one size down; the probe's `=== K` builds it with file `f`
    /// containing `two-kilo blocks\n` (§3.77).

    /// The image named by one of the block-size matrix variables, mounted.
    /// The probe's `=== K` section makes the three images this turn needs, so
    /// an unset variable means the reference tools were not installed and the
    /// test has nothing to read (§3.77).
    fn matrix_image(var: &str) -> Option<Ext4Fs> {
        let path = std::env::var(var).ok()?;
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the matrix image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        Some(mounted(dev))
    }

    /// Inline bodies at 4 KiB blocks: the body is still the inode record's
    /// 60 bytes plus the `system.data` tail, so the *block size* must not
    /// appear in that path at all. The probe's `=== K` makes the image
    /// (`-b 4096 -O inline_data`, file `small` 20 bytes, `tiny` one byte,
    /// directory `d`); the volume mounts read-only and both bodies read (§3.77).
    #[test]
    fn a_four_kilobyte_inline_data_volume_reads_inline_files() {
        let Ok(path) = std::env::var("MPOS_EXT4_B4K_INLINE_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert_eq!(
            fs.core.block_size(),
            4096,
            "the block size follows the superblock"
        );
        assert!(
            fs.core.writable().is_err(),
            "an inline-data volume stays read-only"
        );
        let small = fs.root().lookup("small").expect("the inline file");
        let mut buf = [0u8; 32];
        let n = small.read_at(0, &mut buf).expect("read small");
        assert_eq!(&buf[..n], b"inline on four-kilo\n", "the inline body");
        let tiny = fs.root().lookup("tiny").expect("the one-byte file");
        let mut one = [0u8; 1];
        assert_eq!(tiny.read_at(0, &mut one).expect("read tiny"), 1);
        assert_eq!(&one, b"x");
        let d = fs.root().lookup("d").expect("the directory");
        let names: Vec<String> = d
            .read_dir()
            .expect("list d")
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert!(names.contains(&".".to_string()) && names.contains(&"..".to_string()));
    }

    /// Bigalloc at 4 KiB blocks: the cluster is 16 blocks (65536 bytes), the
    /// descriptor's count is clusters and the superblock's is blocks, so the
    /// report must scale by `blocks_per_cluster()` - at this block size the
    /// ratio and the bitmap length (`clusters_per_group / 8`) both come from
    /// the superblock's words, not from the 1 KiB guest shape (§3.77).

    /// A volume made with 4 KiB blocks (`mke2fs -b 4096`): the block size is
    /// `1024 << log_block_size`, so every position - inode table, journal
    /// blocks, an external xattr block - moves with it. The image is the one
    /// the probe script's `=== J` section writes (64M, `^has_journal,ea_inode`,
    /// file `f` containing `hi\n`); handing the same image to
    /// `MPOS_EXT4_XATTR_OUT` exercises the writer, journal and hidden-inode
    /// paths at this block size (§3.76).
    #[test]
    fn a_four_kilobyte_volume_reads_its_file() {
        let Ok(path) = std::env::var("MPOS_EXT4_B4K_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert_eq!(
            fs.core.block_size(),
            4096,
            "the block size follows the superblock"
        );
        let f = fs.root().lookup("f").expect("the probe's file");
        let mut buf = [0u8; 8];
        let n = f.read_at(0, &mut buf).expect("read");
        assert_eq!(&buf[..n], b"hi\n", "the file's bytes");
    }

    /// The other block sizes ext4 may carry, and the two features whose
    /// numbers move with the block size: 2 KiB blocks (`MPOS_EXT4_B2K_IMG`, a
    /// `mke2fs -b 2048 -O ^has_journal,ea_inode` image with `f` =
    /// `two-kilo blocks\n`), 4 KiB blocks with `inline_data`
    /// (`MPOS_EXT4_B4K_INLINE_IMG`: read-only, `small` and `tiny` live inline
    /// in their inode records, dir `d`), and 4 KiB blocks with `bigalloc`
    /// (`MPOS_EXT4_B4K_BIGALLOC_IMG`: 16 blocks per cluster and writable, so
    /// `statfs` converts the descriptor's cluster count back to bytes; the
    /// write path is `a_four_kilobyte_bigalloc_volume_writes_in_clusters`, and
    /// the journaled variant is `MPOS_EXT4_B4K_BIGALLOC_J_IMG`). The

    /// A 2 KiB-block volume (log word 1): the same derivation as the 4 KiB
    /// test, one size down; the probe's `=== K` builds it with file `f`
    /// containing `two-kilo blocks\n` (§3.77).
    #[test]
    fn a_two_kilobyte_volume_reads_its_file() {
        let Some(fs) = matrix_image("MPOS_EXT4_B2K_IMG") else {
            return;
        };
        assert_eq!(
            fs.core.block_size(),
            2048,
            "the block size follows the superblock"
        );
        let f = fs.root().lookup("f").expect("the probe's file");
        let mut buf = [0u8; 32];
        let n = f.read_at(0, &mut buf).expect("read");
        assert_eq!(&buf[..n], b"two-kilo blocks\n", "the file's bytes");
    }

    /// 4 KiB blocks with `bigalloc`: the descriptor counts clusters while
    /// everything a caller sees is in blocks, so `statfs` must convert the
    /// count back - and since §3.89 the volume takes writes in clusters too.
    /// The probe's `=== K` section makes the image (`-b 4096 -C 65536
    /// -O bigalloc`): 32768 blocks of 4096 bytes, 32768 clusters per group,
    /// 32528 free blocks (2033 clusters), file `f` = `two-kilo blocks\n`.
    #[test]
    fn a_four_kilobyte_bigalloc_volume_writes_in_clusters() {
        use crate::vfs::xattr::XattrOps;
        let Some(path) = std::env::var("MPOS_EXT4_B4K_BIGALLOC_IMG").ok() else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the bigalloc image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let again_dev = dev.clone();
        let fs = mounted(dev);
        assert_eq!(
            fs.core.block_size(),
            4096,
            "the block size follows the superblock"
        );
        assert_eq!(
            fs.core.sb.blocks_per_cluster(),
            16,
            "64 KiB clusters of 4 KiB blocks"
        );
        assert!(
            fs.core.writable().is_ok(),
            "a bigalloc volume takes writes now (§3.89)"
        );
        let report = fs.statfs().expect("statfs");
        assert_eq!(report.bsize, 4096, "statfs answers bytes per block");
        assert_eq!(
            report.bfree, 32528,
            "the descriptor's cluster count converted back to blocks \
             (the probe's image has no journal; 2033 clusters x 16)"
        );
        let f = fs.root().lookup("f").expect("the probe's file");
        let mut buf = [0u8; 32];
        let n = f.read_at(0, &mut buf).expect("read");
        assert_eq!(&buf[..n], b"two-kilo blocks\n", "the file's bytes");
        // 70000 bytes = 18 blocks: the first cluster is full at 16 blocks and
        // the second takes two, so `i_blocks` charges two whole units
        // (32 blocks x 8 sectors) and the report falls by 32 blocks.
        let grow = fs
            .root()
            .create("grow", NodeKind::File, None)
            .expect("create");
        let ino = grow.metadata().ino as u32;
        let want = vec![0x5a; 70_000];
        assert_eq!(grow.write_at(0, &want), Ok(70_000));
        drop(grow);
        let data = fs.core.read_inode(ino);
        assert_eq!(
            data.blocks, 256,
            "two sixty-four-kibibyte clusters, in 512-byte sectors"
        );
        let first = fs.core.extent_lookup(&data, 0).expect("the extent");
        assert_eq!(
            first % 16,
            0,
            "an extent's start block is cluster-aligned on a bigalloc volume"
        );
        assert_eq!(
            fs.statfs().expect("statfs").bfree,
            32528 - 32,
            "two clusters of sixteen blocks each"
        );
        let again = fs.root().lookup("grow").expect("the file");
        assert_eq!(
            read_all(&*again, 70_000),
            want,
            "the bytes that were written"
        );
        // Removing the file gives both clusters back, one bitmap bit each.
        fs.root().unlink("grow").expect("unlink");
        assert_eq!(
            fs.statfs().expect("statfs").bfree,
            32528,
            "both clusters returned to the report"
        );
        // An external xattr block is a whole cluster at this block size; its
        // value must survive a remount and leave the counts where they were.
        let value = vec![0x37; 3000];
        f.xattr_store()
            .expect("f has a store")
            .set("user.big4k", &value, 0)
            .expect("the external block");
        let mut back = vec![0u8; 3000];
        assert_eq!(
            f.xattr_store()
                .expect("a store")
                .get("user.big4k", Some(&mut back))
                .expect("read back"),
            3000,
            "the value in the external block"
        );
        assert_eq!(back, value);
        fs.flush_all();
        drop(f);
        drop(fs);
        let fs = mounted(again_dev);
        let f = fs.root().lookup("f").expect("f survived the remount");
        let mut back = vec![0u8; 3000];
        assert_eq!(
            f.xattr_store()
                .expect("a store")
                .get("user.big4k", Some(&mut back))
                .expect("read back after remount"),
            3000,
            "the external block survived"
        );
        assert_eq!(
            fs.statfs().expect("statfs").bfree,
            32528 - 16,
            "one cluster charged for the out-of-inode value"
        );
    }

    /// A 4 KiB `bigalloc` volume **with a journal**: the two units meet here -
    /// the log's transaction blocks are ordinary 4 KiB blocks, while a file's
    /// data is charged as 64 KiB clusters. A write must therefore both commit
    /// a transaction and move the descriptor by one cluster per unit; the
    /// probe's `=== K` builds the image (`-b 4096 -C 65536 -O bigalloc`, the
    /// default journal on), signed in by file `f`.
    #[test]
    fn a_four_kilobyte_bigalloc_journaled_volume_writes_in_clusters() {
        use crate::vfs::xattr::XattrOps;
        let Some(path) = std::env::var("MPOS_EXT4_B4K_BIGALLOC_J_IMG").ok() else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the journaled bigalloc image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let again_dev = dev.clone();
        let fs = mounted(dev);
        assert_eq!(
            fs.core.block_size(),
            4096,
            "the block size follows the superblock"
        );
        assert_eq!(
            fs.core.sb.blocks_per_cluster(),
            16,
            "64 KiB clusters of 4 KiB blocks"
        );
        assert!(
            fs.core.writable().is_ok(),
            "a journaled bigalloc volume takes writes"
        );
        let before = fs.statfs().expect("statfs").bfree;
        let (_, log) = fs.core.journal_shape().expect("this mount cached the log");
        assert_eq!(log.start, 0, "the probe left an empty log");
        let sequence = log.sequence;
        let f = fs.root().lookup("f").expect("the probe's file");
        // 70000 bytes = 18 blocks = two clusters, through the journal.
        let grow = fs
            .root()
            .create("grow", NodeKind::File, None)
            .expect("create");
        let ino = grow.metadata().ino as u32;
        let want = vec![0x6b; 70_000];
        assert_eq!(grow.write_at(0, &want), Ok(70_000));
        drop(grow);
        let data = fs.core.read_inode(ino);
        assert_eq!(data.blocks, 256, "two 64 KiB clusters, in 512-byte sectors");
        let first = fs.core.extent_lookup(&data, 0).expect("the extent");
        assert_eq!(
            first % 16,
            0,
            "an extent's start block is cluster-aligned on a bigalloc volume"
        );
        assert_eq!(
            fs.statfs().expect("statfs").bfree,
            before - 32,
            "the report fell by the two clusters the file took"
        );
        let (_, log) = fs.core.journal_shape().expect("the log still parses");
        assert_eq!(log.start, 0, "the batch was checkpointed");
        assert!(
            log.sequence > sequence,
            "the write went through a committed transaction (before {sequence}, after {})",
            log.sequence
        );
        let again = fs.root().lookup("grow").expect("the file");
        assert_eq!(
            read_all(&*again, 70_000),
            want,
            "the bytes that were written"
        );
        // An external value is one more cluster; it survives the remount.
        let value = vec![0x6b; 3000];
        f.xattr_store()
            .expect("f has a store")
            .set("user.j4kbig", &value, 0)
            .expect("the external block");
        fs.flush_all();
        drop(f);
        drop(fs);
        let fs = mounted(again_dev);
        let f = fs.root().lookup("f").expect("f survived the remount");
        let mut back = vec![0u8; 3000];
        assert_eq!(
            f.xattr_store()
                .expect("a store")
                .get("user.j4kbig", Some(&mut back))
                .expect("read back"),
            3000,
            "the external block survived"
        );
        assert_eq!(back, value);
        assert_eq!(
            fs.statfs().expect("statfs").bfree,
            before - 32 - 16,
            "the out-of-inode value took one cluster"
        );
    }

    /// A volume whose journal holds one committed transaction: `mke2fs` made
    /// the filesystem and the log, and the transaction was written with the
    /// shapes §3.58 measured. The mount replays it before handing the volume
    /// out, so `g` must read the bytes the log carried and the volume must be
    /// writable - and the journal superblock's checkpoint must have moved.
    #[test]
    fn a_dirty_journal_image_is_replayed_at_mount() {
        let Ok(path) = std::env::var("MPOS_EXT4_JOURNAL_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the journal image");
        let sectors = file.metadata().expect("image size").len() / 512;
        let fs = mounted(Arc::new(FileDev { file, sectors }));
        assert!(!fs.read_only(), "a replayed journal means writes");
        let g = fs.root().lookup("g").expect("g");
        assert_eq!(
            read_all(&*g, 12),
            b"REPLAYED-BY-".to_vec(),
            "the committed write landed before the mount was handed out"
        );
        let (journal, _) = fs.core.read_journal().expect("the journal");
        let be = |at: usize| {
            u32::from_be_bytes([
                journal[at],
                journal[at + 1],
                journal[at + 2],
                journal[at + 3],
            ])
        };
        assert_eq!(be(28), 0, "s_start is checkpointed");
        assert_eq!(be(24), 3, "s_sequence 1 + the measured 2");
        fs.set_read_only(false);
        assert!(!fs.read_only(), "a replayed volume remounts read-write");
    }

    /// The same committed-transaction replay on a **4 KiB-block** volume:
    /// the journal's own superblock, its descriptor and its commit all sit at
    /// four-kilobyte offsets, and the replayed file's data block is a 4 KiB
    /// block - the geometry item 402's matrix did not cross with a dirty log.
    /// The probe's `=== L` section makes the image.
    #[test]
    fn a_dirty_journal_on_a_four_kilobyte_volume_is_replayed_at_mount() {
        let Ok(path) = std::env::var("MPOS_EXT4_JOURNAL4K_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the 4 KiB journal image");
        let sectors = file.metadata().expect("image size").len() / 512;
        let fs = mounted(Arc::new(FileDev { file, sectors }));
        assert!(!fs.read_only(), "a replayed journal means writes");
        assert_eq!(
            fs.core.block_size(),
            4096,
            "the block size follows the superblock"
        );
        let f = fs.root().lookup("f").expect("f");
        assert_eq!(
            read_all(&*f, 16),
            b"REPLAYED-AT-4K!\n".to_vec(),
            "the committed write landed before the mount was handed out"
        );
        let (journal, _) = fs.core.read_journal().expect("the journal");
        let be = |at: usize| {
            u32::from_be_bytes([
                journal[at],
                journal[at + 1],
                journal[at + 2],
                journal[at + 3],
            ])
        };
        assert_eq!(be(28), 0, "s_start is checkpointed");
        assert_eq!(be(24), 3, "s_sequence 1 + the measured 2");
        fs.set_read_only(false);
        assert!(!fs.read_only(), "a replayed volume remounts read-write");
    }

    #[test]
    fn a_crash_between_the_renames_two_directory_writes_leaves_two_names() {
        let Ok(path) = std::env::var("MPOS_EXT4_TORN_BOTH_IMG") else {
            return;
        };
        let file = std::fs::File::open(&path).expect("a readable image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let fs = mounted(Arc::new(FileDev { file, sectors }));
        let root = fs.root();
        let d1 = root.lookup("d1").expect("d1");
        let d2 = root.lookup("d2").expect("d2");
        let read_dir_names = |dir: &Arc<dyn Inode>| -> Vec<String> {
            dir.read_dir()
                .expect("a directory listing")
                .into_iter()
                .map(|(n, _)| n)
                .collect()
        };
        assert_eq!(
            read_dir_names(&d1),
            [".", "..", "f"],
            "d1 still names the file"
        );
        assert_eq!(read_dir_names(&d2), [".", "..", "f"], "d2 names it too");
        let f1 = d1.lookup("f").expect("the old name");
        let f2 = d2.lookup("f").expect("the new name");
        assert_eq!(
            f1.metadata().ino,
            f2.metadata().ino,
            "the two names are one inode, which is the shape e2fsck counts"
        );
        assert_eq!(read_all(&*f1, 6), b"hello\n".to_vec(), "and it reads");
    }

    #[test]
    fn a_crash_between_the_renames_two_directory_writes_leaves_no_name() {
        let Ok(path) = std::env::var("MPOS_EXT4_TORN_LOST_IMG") else {
            return;
        };
        let file = std::fs::File::open(&path).expect("a readable image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let fs = mounted(Arc::new(FileDev { file, sectors }));
        let root = fs.root();
        assert_eq!(
            root.lookup("f").err(),
            Some(VfsError::NoEntry),
            "the name is gone while the inode keeps a link, which e2fsck returns \
             from lost+found"
        );
    }

    #[test]
    fn a_deep_extent_tree_is_read() {
        let Ok(path) = std::env::var("MPOS_EXT4_D2_IMG") else {
            return;
        };
        let file = std::fs::File::open(&path).expect("a readable image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev.clone());
        let root = fs.root();
        let f = root.lookup("f").expect("the fragmented file");
        f.sync().expect("a writable-and-fsyncable volume");
        let mut buf = alloc::vec![0u8; 2097152];
        let mut done = 0usize;
        while done < buf.len() {
            let n = f.read_at(done as u64, &mut buf[done..]).expect("a read");
            assert!(n > 0);
            done += n;
        }
        for block in 0..2048usize {
            let want = if block % 2 == 0 { 0xab } else { 0x00 };
            for &byte in &buf[block * 1024..(block + 1) * 1024] {
                assert_eq!(byte, want, "block {block} is {} not {want}", byte);
            }
        }
    }

    #[test]
    fn an_inline_data_image_reads_through_the_record() {
        let Ok(path) = std::env::var("MPOS_EXT4_INLINE_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .open(&path)
            .expect("the inline image");
        let sectors = file.metadata().expect("image size").len() / 512;
        let fs = mounted(Arc::new(FileDev { file, sectors }));
        assert!(
            fs.core.writable().is_ok(),
            "an inline_data volume is writable (item 442)"
        );
        let root = fs.root();
        let mut buf = [0u8; 128];
        let f = root.lookup("f").expect("f");
        assert_eq!(f.read_at(0, &mut buf).expect("f read"), 3);
        assert_eq!(&buf[..3], b"inl");
        let v70 = root.lookup("v70").expect("v70");
        assert_eq!(v70.read_at(0, &mut buf).expect("v70 read"), 70);
        assert_eq!(&buf[..70], &[0x4bu8; 70]);
        let v120 = root.lookup("v120").expect("v120");
        assert_eq!(v120.read_at(0, &mut buf).expect("v120 read"), 120);
        assert_eq!(
            &buf[..120],
            &[0x41u8; 120],
            "60 from i_block, 60 from system.data"
        );
        let d = root.lookup("d").expect("d");
        let listing: Vec<(String, NodeKind)> = d.read_dir().expect("readdir");
        assert_eq!(
            listing
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            [".", "..", "a", "b"]
        );
        assert_eq!(d.lookup("a").expect("a").metadata().size, 14);
        assert_eq!(d.lookup("b").expect("b").metadata().size, 9);
        // A block-backed directory on the same volume is unaffected.
        let big = root.lookup("big").expect("big");
        assert_eq!(big.read_dir().expect("big readdir").len(), 14);
        assert!(big.lookup("f00").is_ok());
    }

    /// Item 442's pin: an inline body can be written in place while it fits the
    /// 60 bytes the inode record holds, and a write past that moves the body to
    /// blocks and drops the `system.data` tail. A create inside an inline
    /// directory fills that directory's slack and leaves it inline (item 447 -
    /// it converts to a block only when the entry does not fit), and a create
    /// in the (block-backed) root keeps working through the ordinary path.
    #[test]
    fn an_inline_body_is_written_in_place_and_converted_when_it_grows() {
        let Ok(path) = std::env::var("MPOS_EXT4_INLINE_RW_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the inline image opens for writing");
        let sectors = file.metadata().expect("image size").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert!(
            fs.core.writable().is_ok(),
            "an inline_data volume is writable"
        );

        // 30 bytes sit in i_block alone: a short overwrite stays inline.
        let v30 = fs.root().lookup("v30").expect("v30");
        let before = read_all(&*v30, 30);
        let patch = [b'x'; 10];
        assert_eq!(v30.write_at(0, &patch).expect("the inline write"), 10);
        let mut want = before.clone();
        want[..10].copy_from_slice(&patch);
        assert_eq!(read_all(&*v30, 30), want, "the bytes are the new body");

        // A body grown past the 60 bytes `i_block` holds, but still within the
        // record's measured capacity, stays inline: the head in `i_block`, the
        // rest as the `system.data` tail. This is item 442's closed gap - before
        // it, any write past 60 forced a conversion.
        let ino30 = v30.metadata().ino as u32;
        let inline_body = vec![0x77u8; 100];
        assert_eq!(
            v30.write_at(0, &inline_body)
                .expect("a write within capacity"),
            100
        );
        assert_eq!(
            read_all(&*v30, 100),
            inline_body,
            "the inline body reads back"
        );
        let rec = fs.core.inode_record(ino30).expect("the inode record");
        let d30 = InodeData::parse(&rec);
        assert!(
            d30.flags & FS_INLINE_DATA_FL != 0,
            "a 100-byte body is still inline"
        );
        assert_eq!(d30.blocks, 0, "an inline body owns no data blocks");
        assert_eq!(d30.size, 100);
        assert_eq!(
            mpos_ext4::xattr::system_data(&rec).map(|t| t.len()),
            Some(40),
            "the last 40 bytes live in the system.data tail"
        );
        // Growing past the record's capacity still converts to blocks, and the
        // tail is dropped.
        let past = vec![0x33u8; 200];
        assert_eq!(v30.write_at(0, &past).expect("a write past capacity"), 200);
        assert_eq!(read_all(&*v30, 200), past, "the converted body reads back");
        let rec = fs.core.inode_record(ino30).expect("the inode record");
        let d30 = InodeData::parse(&rec);
        assert!(
            d30.flags & FS_INLINE_DATA_FL == 0,
            "200 bytes is not inline"
        );
        assert_eq!(d30.size, 200);
        assert_eq!(
            mpos_ext4::xattr::system_data(&rec),
            None,
            "the tail is dropped on conversion"
        );

        // 70 bytes use the `system.data` tail: growing past the record's 60
        // moves the whole body to a block.
        let v70 = fs.root().lookup("v70").expect("v70");
        let grown = vec![0x5au8; 200];
        assert_eq!(
            v70.write_at(0, &grown).expect("a write past the record"),
            200
        );
        assert_eq!(read_all(&*v70, 200), grown, "the converted body reads back");

        // A create in an inline directory fills its slack and stays inline: a
        // name that fits the record never forces the conversion item 442 did.
        let d = fs.root().lookup("d").expect("d");
        let dino = d.metadata().ino as u32;
        let leaf = d
            .create("newf", NodeKind::File, None)
            .expect("a create inside an inline directory");
        assert_eq!(leaf.write_at(0, &[0x11u8; 90]).expect("a write"), 90);
        assert_eq!(read_all(&*leaf, 90), vec![0x11u8; 90]);
        let rec = fs.core.inode_record(dino).expect("the directory record");
        let dd = InodeData::parse(&rec);
        assert!(
            dd.flags & FS_INLINE_DATA_FL != 0,
            "a create that fits kept the directory inline"
        );
        assert_eq!(dd.blocks, 0, "an inline directory owns no block");
        let names: Vec<String> = d
            .read_dir()
            .expect("readdir")
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert!(
            names.contains(&"newf".to_string()),
            "the entry is in the directory"
        );

        // The block-backed root still takes an ordinary create.
        let root_file = fs
            .root()
            .create("rootf", NodeKind::File, None)
            .expect("a root create");
        root_file.write_at(0, &[0x22u8; 500]).expect("a write");
        fs.flush_all();

        // Everything survives a remount from the same device.
        let fs2 = mounted(Arc::new(FileDev {
            file: std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .expect("reopen"),
            sectors,
        }));
        assert_eq!(
            read_all(&*fs2.root().lookup("v70").expect("v70"), 200),
            grown
        );
        assert_eq!(
            read_all(&*fs2.root().lookup("rootf").expect("rootf"), 500),
            vec![0x22u8; 500]
        );
        let d2 = fs2.root().lookup("d").expect("d");
        assert!(
            d2.lookup("newf").is_ok(),
            "the inline directory kept its entry"
        );
    }

    /// Item 447's pin: a small inline directory edits its own body. e2fsprogs
    /// keeps a directory of a few names inline (`d` here holds `a` and `b` in
    /// its 60-byte record, `Size 60`, `Blockcount 0`, flags 0x10000000), so a
    /// name that fits its slack must be written into the record - not convert
    /// the directory to a block, which item 442's `inline_dir_to_extents` did
    /// on every touch. The image is `probe-ext4-inline.sh` section F; the test
    /// works on its own copy so no other test shares the mutable file.
    #[test]
    fn an_inline_directory_keeps_its_entries_in_place() {
        let Ok(source) = std::env::var("MPOS_EXT4_INLINE_DIR_IMG") else {
            return;
        };
        let path = [source.as_str(), ".dirtest"].concat();
        std::fs::copy(&source, &path).expect("a private copy of the image");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the directory image opens for writing");
        let sectors = file.metadata().expect("image size").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let d = fs.root().lookup("d").expect("d");
        let ino = d.metadata().ino as u32;
        let flags_now = || {
            let rec = fs.core.inode_record(ino).expect("the directory record");
            InodeData::parse(&rec).flags
        };
        assert!(
            flags_now() & FS_INLINE_DATA_FL != 0,
            "the probe's d starts inline"
        );

        // A name the body's slack can hold stays inside the record.
        d.create("newf", NodeKind::File, None)
            .expect("a create that fits");
        let rec = fs.core.inode_record(ino).expect("the directory record");
        let after = InodeData::parse(&rec);
        assert!(
            after.flags & FS_INLINE_DATA_FL != 0,
            "the create kept d inline"
        );
        assert_eq!(after.blocks, 0, "an inline directory owns no block");
        assert!(
            after.size <= mpos_ext4::inode::INLINE_BODY_LEN as u64,
            "the body still fits i_block (size {})",
            after.size
        );
        let names: Vec<String> = d
            .read_dir()
            .expect("readdir")
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        for want in ["a", "b", "newf"] {
            assert!(
                names.contains(&want.to_string()),
                "{want} is listed after the create ({names:?})"
            );
        }

        // Removing a name zeroes its slot and keeps the directory inline.
        d.unlink("a").expect("unlink a");
        let rec = fs.core.inode_record(ino).expect("the directory record");
        let after = InodeData::parse(&rec);
        assert!(
            after.flags & FS_INLINE_DATA_FL != 0,
            "the unlink kept d inline"
        );
        assert_eq!(after.blocks, 0, "still no block");
        let names: Vec<String> = d
            .read_dir()
            .expect("readdir")
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert!(
            !names.contains(&"a".to_string()),
            "the name is gone ({names:?})"
        );
        assert!(
            names.contains(&"b".to_string()) && names.contains(&"newf".to_string()),
            "the other names remain ({names:?})"
        );
        // Land both edits so the probe's e2fsck can check the record the test
        // wrote is a clean directory, not merely one this process remembered.
        fs.flush_all();
    }

    /// §3.120: a `sparse_super2` volume keeps a superblock and descriptor copy
    /// only in group 0 and the two groups the superblock names, not at the
    /// powers of 3, 5 and 7 that `sparse_super` (set beside it by `mke2fs`)
    /// would imply. The probe builds an eight-group image naming groups 1 and 7
    /// (`probe-ext4-sparse-super2.sh`); a raw magic scan shows copies only at
    /// 0, 1 and 7. The pin asserts the backup predicate agrees, then writes
    /// past group 1 into group 2 - which is NOT a backup - and lets the probe's
    /// `e2fsck` confirm group 2's bitmap was written as an ordinary group.
    #[test]
    fn a_sparse_super2_volume_lays_its_backups_where_the_superblock_names_them() {
        let Ok(path) = std::env::var("MPOS_EXT4_SP2_IMG") else {
            return;
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the sparse_super2 image opens for writing");
        let sectors = file.metadata().expect("image size").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert!(
            fs.core.sb.has_sparse_super2,
            "the volume carries sparse_super2"
        );
        assert_eq!(
            fs.core.sb.backup_bgs,
            [1, 7],
            "the superblock names the two backup groups"
        );
        let backups: Vec<u32> = (0..fs.core.groups)
            .filter(|g| fs.core.is_backup_group(*g))
            .collect();
        assert_eq!(
            backups,
            vec![0, 1, 7],
            "group 0 and the two named groups only - no powers of 3, 5 or 7"
        );
        // Spill out of group 1 into group 2, which the sparse_super rule would
        // have called a backup but sparse_super2 does not.
        let bpg = u64::from(fs.core.sb.blocks_per_group);
        let bytes: Vec<u8> = vec![0x5a; (bpg as usize) * 1024 + 4096];
        let f = fs
            .root()
            .create("spill", NodeKind::File, None)
            .expect("create the spill file");
        f.write_at(0, &bytes).expect("write past the first group");
        assert_eq!(
            read_all(&*f, bytes.len()),
            bytes,
            "the bytes past group 1 read back"
        );
        // Land the writes so the probe's e2fsck reads the blocks this process
        // marked - a group 2 wrongly treated as a backup would leave an
        // unmarked copy for fsck to find.
        fs.core.flush_all();
    }

    /// §3.118: a `meta_bg` volume keeps its group descriptor table in *meta
    /// block groups*, not one run after the superblock - each meta group's
    /// block sits at the first block of that meta group's first group. The
    /// image the probe builds (`probe-ext4-metabg.sh`) has 37 groups of 8192
    /// blocks on 1 KiB blocks with 64-byte descriptors: 16 per block, so the
    /// second meta group begins at group 16 (block 131073) and the third at
    /// group 32 (block 262145). The contiguous formula would read block 3 for
    /// group 27 - a bitmap - and never find the inode there. `f04399`'s inode
    /// lives past the first meta group by construction (`-N 6000` keeps the
    /// inode table small enough that a few thousand files cross group 16).
    #[test]
    fn a_meta_bg_table_is_read_through_its_meta_groups() {
        let Ok(path) = std::env::var("MPOS_EXT4_METABG_IMG") else {
            return;
        };
        let file = std::fs::File::open(&path).expect("the meta_bg image opens");
        let sectors = file.metadata().expect("image size").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert!(fs.core.sb.has_meta_bg, "the volume carries meta_bg");
        assert!(
            fs.core.writable().is_err(),
            "a meta_bg volume mounts read-only rather than being refused"
        );
        let f = fs
            .root()
            .lookup("f04399")
            .expect("the file is found through its meta group");
        let ino = f.metadata().ino as u32;
        let group = (ino - 1) / fs.core.sb.inodes_per_group;
        assert!(
            group >= 16,
            "the file's inode lives past the first meta group (inode {ino}, group {group})"
        );
        // The descriptor the walk used is the meta group's block, well past
        // the three-block run a contiguous table would occupy.
        let (block, _) = fs.core.sb.group_desc_loc(group);
        let bs = fs.core.sb.block_size() as u64;
        let ds = fs.core.sb.desc_size as u64;
        let contiguous = fs.core.sb.sb_block + 1 + (u64::from(group) * ds / bs);
        assert!(
            block > 3,
            "group {group}'s descriptor sits at block {block}, not in the old run"
        );
        assert_ne!(
            block, contiguous,
            "the meta_bg block {block} is not the contiguous-table block {contiguous}"
        );
        assert_eq!(read_all(&*f, 7), b"f04399\n", "the file's bytes are read");
    }

    /// Item 442's remaining named gap: the inline tail writer on a
    /// `metadata_csum` volume. `edit_inode_xattrs` restamps the inode checksum
    /// over the whole record, so a 100-byte body that stays inline must still
    /// leave a checksummed image `e2fsck -fn` calls clean.
    ///
    /// It **builds its own image** rather than reading a probe's env var, and
    /// that is what closes this as a `BUG-023` row: an environment-gated test
    /// returns early, so the default gate built no image and this writer had
    /// never been exercised on a checksummed volume - the row's own words. The
    /// host tools are the ones the tree already requires (`mke2fs`, `debugfs`,
    /// `e2fsck`), and a test that cannot make its own fixture is one whose
    /// missing fixture looks like a pass.
    ///
    /// Three claims, and the third is the referee: the inode's own checksum
    /// still verifies on a fresh mount (a one-bit wrong restamp reddens it -
    /// measured, `Unclean` at the lookup), and `e2fsck -fn` accepts the image
    /// the write left. The last one is the *reference* checker rather than this
    /// tree's own reader, which is why it is here: the first two could agree
    /// with each other while both disagreeing with e2fsprogs, and only the
    /// third can tell.
    #[test]
    fn an_inline_body_stays_inline_on_a_checksummed_volume() {
        // The fixture, made the way the probe's section E makes it: a
        // `metadata_csum` + `inline_data` volume holding a 30-byte inline file.
        let dir =
            std::env::temp_dir().join(std::format!("mpos-inline-csum-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the fixture directory");
        let path = dir.join("rwc.img");
        let img = path.to_str().expect("utf-8 path").to_string();
        let run = |args: &[&str]| {
            let out = std::process::Command::new(args[0])
                .args(&args[1..])
                .output()
                .unwrap_or_else(|e| panic!("{args:?} runs: {e}"));
            assert!(out.status.success(), "{args:?} failed: {out:?}");
        };
        assert!(
            std::process::Command::new("truncate")
                .args(["-s", "16M"])
                .arg(&path)
                .status()
                .expect("truncate runs")
                .success()
        );
        run(&[
            "mke2fs",
            "-q",
            "-F",
            "-t",
            "ext4",
            "-b",
            "1024",
            "-I",
            "256",
            "-O",
            "inline_data,metadata_csum,^has_journal",
            &img,
        ]);
        let body_file = dir.join("v30.bin");
        std::fs::write(&body_file, vec![b'B'; 30]).expect("the body file");
        // `format!` is not in this module's `no_std` prelude; this is a `std`
        // test build, so the command string comes from `std::format`.
        let write_cmd = std::format!("write {} v30", body_file.display());
        run(&["debugfs", "-w", "-R", &write_cmd, &img]);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the checksummed inline image opens for writing");
        let sectors = file.metadata().expect("image size").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert!(
            fs.core.writable().is_ok(),
            "a checksummed inline_data volume is writable (its csum_seed is accepted)"
        );
        let v30 = fs.root().lookup("v30").expect("v30");
        let ino = v30.metadata().ino as u32;
        let body = vec![0x6bu8; 100];
        assert_eq!(v30.write_at(0, &body).expect("an inline write"), 100);
        let rec = fs.core.inode_record(ino).expect("the inode record");
        let d = InodeData::parse(&rec);
        assert!(
            d.flags & FS_INLINE_DATA_FL != 0,
            "the body stayed inline on the checksummed volume"
        );
        assert_eq!(d.blocks, 0, "an inline body carries no data blocks");
        assert_eq!(d.size, 100);
        assert_eq!(
            mpos_ext4::xattr::system_data(&rec).map(|t| t.len()),
            Some(40),
            "the last 40 bytes are the system.data tail"
        );
        fs.flush_all();
        // The inode's own checksum must still verify on a fresh mount: a wrong
        // restamp would make `read_inode_checked` refuse it with `EUCLEAN`.
        let fs2 = mounted(Arc::new(FileDev {
            file: std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .expect("reopen"),
            sectors,
        }));
        assert_eq!(
            read_all(&*fs2.root().lookup("v30").expect("v30"), 100),
            body,
            "the checksummed inline body reads back after a remount"
        );
        // The reference checker, on the image this write left. `e2fsck -fn`
        // exits 0 on a clean volume and 4 on errors it found; the status is
        // what `-fn` prints (`e2fsck` 1.47.1's own exit code table).
        let out = std::process::Command::new("e2fsck")
            .args(["-fn", &img])
            .output()
            .expect("e2fsck runs");
        assert!(
            out.status.code().is_some_and(|c| c <= 3),
            "e2fsck -fn accepts the image the inline write left: {:?}",
            out.status
        );
    }

    /// The measured referee for item 389: the image `e2fsprogs` calls clean
    /// reads normally, and the copy whose inode checksum is one bit off is
    /// refused with `EUCLEAN`. `docs/notes/probes/probe-ext4-inode-csum.sh`
    /// writes both and prints the two env-var paths this test reads.
    #[test]
    fn an_inode_whose_checksum_disagrees_is_refused() {
        let (Ok(ok_path), Ok(bad_path)) = (
            std::env::var("MPOS_EXT4_CSUM_OK_IMG"),
            std::env::var("MPOS_EXT4_CSUM_BAD_IMG"),
        ) else {
            return;
        };
        let mount = |path: &str| {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .expect("the probe image opens");
            let sectors = file.metadata().expect("the image's length").len() / 512;
            mounted(Arc::new(FileDev { file, sectors }))
        };
        let good = mount(&ok_path);
        let f = good
            .root()
            .lookup("f")
            .expect("the clean image's file resolves");
        assert_eq!(read_all(&*f, 6), b"hi\n", "the clean record is read");
        drop(f);
        drop(good);

        let bad = mount(&bad_path);
        match bad.root().lookup("f") {
            Err(VfsError::Unclean) => {}
            Err(other) => panic!("a checksum that disagrees is EUCLEAN, got {other:?}"),
            Ok(_) => panic!("a record whose checksum disagrees must not be served"),
        }
    }

    #[test]
    fn an_inode_with_a_nonzero_reserved_word_keeps_a_checksum_e2fsprogs_accepts() {
        use crate::vfs::xattr::XattrOps;
        let Ok(path) = std::env::var("MPOS_EXT4_RESERVED_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        let f = fs.root().lookup("f").expect("the measured inode's name");
        let ino = f.number() as u32;
        let store = f.xattr_store().expect("a store");
        assert_eq!(store.set("user.reserved", &vec![0x11u8; 300], 0), Ok(()));
        drop(store);
        fs.flush_all();

        // The pin is in-process, not only the external `e2fsck -fn`: the
        // rewritten record must carry the fold that keeps bytes 126..128, and
        // must *not* carry the fold that borrows them. The second number is
        // what a fold assuming the whole word is borrowed writes, which is
        // what the counterfactual in HEAD did.
        let rec = fs.core.inode_record(ino).expect("the inode's record");
        assert_eq!(&rec[126..128], &[0xa5, 0xa5], "the reserved word survived");
        assert!(fs.core.sb.has_metadata_csum, "this image carries summaries");
        let stored = (le16(&rec, 124), le16(&rec, 130));
        let fold = |borrow_reserved: bool| {
            let mut r = rec.clone();
            r[124] = 0;
            r[125] = 0;
            r[130] = 0;
            r[131] = 0;
            if borrow_reserved {
                r[126] = 0;
                r[127] = 0;
            }
            let s = csum::crc32c(fs.core.sb.csum_seed, &ino.to_le_bytes());
            let s = csum::crc32c(s, &le32(&rec, 100).to_le_bytes());
            csum::crc32c(s, &r)
        };
        let as_stored = fold(false);
        let borrowed = fold(true);
        assert_ne!(as_stored, borrowed, "the two folds differ on this record");
        assert_eq!(
            stored,
            ((as_stored & 0xffff) as u16, (as_stored >> 16) as u16),
            "the stored checksum folds the reserved word as stored"
        );
        assert_ne!(
            stored,
            ((borrowed & 0xffff) as u16, (borrowed >> 16) as u16),
            "and not the one that borrows it"
        );
    }

    /// Write to a real mke2fs image through the driver and read it back. The
    /// script that runs this then hands the same image to the host's debugfs,
    /// which is the referee: whatever this kernel wrote, the reference tools
    /// must be able to read.
    #[test]
    fn writes_to_a_real_image_read_back_in_the_driver() {
        let Ok(path) = std::env::var("MPOS_EXT4_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);
        assert!(
            !fs.read_only(),
            "the image without metadata_csum is writable"
        );

        // Six blocks, one extent each - the fifth and sixth force a split.
        let grown = fs
            .root()
            .create("grown", NodeKind::File, None)
            .expect("create");
        for l in 0..6u64 {
            let page = vec![b'a' + l as u8; 1024];
            assert_eq!(grown.write_at(l * 1024, &page).expect("write"), 1024);
        }
        for l in 0..6u64 {
            let mut page = vec![0u8; 1024];
            assert_eq!(grown.read_at(l * 1024, &mut page).expect("read"), 1024);
            assert!(page.iter().all(|b| *b == b'a' + l as u8), "block {l}");
        }

        // An overwrite inside an extent mke2fs made: in place, no new blocks.
        let hello = fs.root().lookup("hello.txt").expect("hello.txt");
        assert_eq!(
            hello
                .write_at(0, b"CHANGED BY THE KERNEL\n")
                .expect("overwrite"),
            22
        );
        assert_eq!(read_all(&*hello, 64), b"CHANGED BY THE KERNEL\n".to_vec());
    }

    /// The attribute flags are the on-disk `i_flags`, and going through
    /// `set_flags` really does write them down.
    ///
    /// This is the pin the guest cannot give: the gate boots a ramfs, so the
    /// only place an ext4 inode's flags can be *persisted* and read back is an
    /// image the host's `mke2fs` made. Three things are checked, and each is one
    /// the other tests would not catch - that a fresh file reports the extent
    /// bit `lsattr` prints as `e`, that a flag set through the VFS round-trips
    /// off the disk, and that the bit the driver owns is *not* the caller's to
    /// clear, because clearing it would not turn the extent tree back into a
    /// block map.
    #[test]
    fn the_inode_flags_are_the_ones_on_the_disk() {
        let Ok(path) = std::env::var("MPOS_EXT4_IMG") else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let fs = mounted(dev);

        let flagged = fs
            .root()
            .create("flagged", NodeKind::File, None)
            .expect("create");
        let fresh = flagged.flags().expect("a file on ext4 has flags");
        assert_eq!(
            fresh & crate::vfs::FS_EXTENT_FL,
            crate::vfs::FS_EXTENT_FL,
            "every file this driver makes is extent-mapped, and that is the `e`              `lsattr` prints"
        );
        assert_eq!(
            flagged.read_at(0, &mut [0u8; 8]).expect("read"),
            0,
            "and a fresh file has no bytes"
        );

        // The bits `chattr +A +d` set, read back off the *disk* and not out of
        // a cache: the image is mounted a second time, from a fresh device
        // handle and with an empty block cache, and the file is looked up
        // there. Anything the first mount only remembered would be lost, which
        // is exactly what a flag stored in memory rather than in `i_flags`
        // would do - and `i_flags` is where Linux keeps it too.
        let want = fresh | crate::vfs::FS_NOATIME_FL | crate::vfs::FS_NODUMP_FL;
        flagged.set_flags(want).expect("an allowed change");
        let reopened = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the image opens again");
        let sectors = reopened.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev {
            file: reopened,
            sectors,
        });
        let again = mounted(dev);
        let on_disk = again.root().lookup("flagged").expect("the file is there");
        assert_eq!(on_disk.flags().expect("flags"), want);

        // And the driver's own bit cannot be moved, on either side of the
        // operation.
        assert_eq!(
            flagged.set_flags(want & !crate::vfs::FS_EXTENT_FL).err(),
            Some(VfsError::Unsupported)
        );
        assert_eq!(flagged.flags().expect("flags"), want, "and nothing changed");
    }

    /// An inode's *indirect* block word is disk data too, and a number past
    /// the volume must answer "hole" rather than reach the block cache.
    ///
    /// Found by running `fuzz_targets/ext4_image.rs` at `-runs=400` on
    /// 2026-11-12: a mutated image put `1869902697` in `i_block[12]` of a
    /// 128-block filesystem and the run died in `read_bytes`' own net
    /// (`docs/notes/` §3.29). In a release build that net is a `debug_assert!`
    /// and the read below it answers zeros - so nothing a boot does changes.
    /// What changes is that the invariant the net *asserts* now holds: the
    /// number reaching the cache has already been vetted where it was
    /// consumed.
    ///
    /// The pin is the panic's absence, which is why it needs the host test
    /// profile's `debug_assertions`: without the fix this test dies inside
    /// `ptr_at` instead of answering, exactly as the fuzzer did.
    #[test]
    fn an_indirect_block_past_the_volume_reads_as_a_hole() {
        let dev = format();
        // A file whose only block pointer is block 12 - the single-indirect
        // word - naming a block the volume does not have. Its data block is
        // real, so the fixture's own bookkeeping stays consistent; what is
        // invented is the pointer the read will follow.
        seed_file(&dev, 11, "beyond", 14, b"data");
        const INODE12: usize = TABLE + 10 * 128; // inode 11
        crate::sync::irq::with(|cs| {
            let mut disk = dev.bytes.borrow(cs).borrow_mut();
            let disk = &mut *disk;
            put32(disk, INODE12 + 40, 0); // no direct block at all
            put32(disk, INODE12 + 40 + 12 * 4, 5000); // i_block[12], past 128
            // A size that reaches into the indirect range, so the read asks
            // for logical block 12 and therefore follows that word.
            put32(disk, INODE12 + 4, 16 * 1024);
        });

        let fs = mounted(Arc::new(dev));
        let file = fs.inode_of(11);
        let mut buf = [0xAAu8; 1024];
        // The answer is a hole: zeros, and the bytes the buffer already held
        // are gone, which is what distinguishes "read as nothing" from "did
        // not touch the buffer".
        let n = file
            .read_at(12 * 1024, &mut buf)
            .expect("a read, not a panic");
        assert_eq!(n, 1024, "the hole still answers for the whole block");
        assert!(buf.iter().all(|b| *b == 0), "a hole reads as zeros");
    }

    /// A descriptor that outlives its name keeps writing its own file, which
    /// is Linux's orphan list and the reason a compiler can write into a
    /// directory it is also renaming files inside.
    ///
    /// The shape is cargo's: an incremental build writes
    /// `dep-graph.part.bin`, renames it over `dep-graph.bin`, and - in the
    /// same directory, from the same process - writes the next part file. A
    /// `rename` here is a copy and a delete (§3.47), so the destination's
    /// number goes back to the allocator mid-rename and the next `create`
    /// takes it. With nothing holding the number, the incarnation moves and
    /// the descriptor that is still writing answers `ESTALE`; the guest
    /// reported exactly that (`failed to write file .../dep-graph.part.bin:
    /// Stale file handle (os error 116)`).
    ///
    /// The counterfactual is this test against a `File` that takes no claim:
    /// the `write` below answers `Stale` instead of landing, which is the
    /// guest's red. Measured on real ext4 first - an open descriptor keeps
    /// its number out of the allocator through 5000 `create`s, and reads and
    /// writes through it still answer (the `unlinkfd` probe).
    #[test]
    fn an_open_descriptor_keeps_its_number_out_of_the_allocator() {
        let fs = Arc::new(mounted(Arc::new(format())));
        let root = fs.root();
        let held = root
            .create("part.bin", NodeKind::File, None)
            .expect("create");
        held.write_at(0, b"FIRST").expect("write");
        let number = held.number();

        // What an open does: the description claims the number for as long as
        // it is open.
        let description = crate::vfs::file::File::new(held.clone());

        // The name goes - here by an unlink, which is half of what the
        // rename-over-a-name does.
        root.unlink("part.bin").expect("unlink");

        // The allocator must not hand the number out while the description
        // stands. This is the claim the orphan list makes.
        let mut others = Vec::new();
        for i in 0..8 {
            let name = alloc::format!("churn-{i}");
            let made = root.create(&name, NodeKind::File, None).expect("create");
            assert_ne!(
                made.number(),
                number,
                "the allocator handed out a number an open descriptor still writes"
            );
            others.push(made);
        }

        // And the descriptor still writes its own file rather than answering
        // `ESTALE` about somebody else's.
        description.set_pos(5);
        description
            .write(b"-MORE")
            .expect("a write through a descriptor whose name went");

        // The claim going is what returns the number, and only then.
        drop(description);
        let mut reused = false;
        for i in 0..8 {
            let name = alloc::format!("after-{i}");
            let made = root.create(&name, NodeKind::File, None).expect("create");
            if made.number() == number {
                reused = true;
                break;
            }
        }
        assert!(
            reused,
            "the number did not come back once the last descriptor went"
        );
    }

    /// A released inode record stops claiming the blocks it held, which is
    /// what keeps a filesystem check from finding two inodes on one block.
    ///
    /// `free_inode` used to free the blocks and clear the bitmap bit and write
    /// nothing, so the record still carried its size, its link count and its
    /// block pointers. Nothing could reach it - the number was free - but
    /// `e2fsck` walks the *inode table*, not the reachable tree, so it found
    /// the dead record and the block's new owner both naming the block. The
    /// guest image measured 26 such inodes in two groups, and the check exited
    /// 12 with `Filesystem state: not clean with errors`
    /// (`build/e2fsck-full.log`).
    ///
    /// The shape written is Linux's, measured on real ext4 with `debugfs stat`
    /// before and after `unlink` (the `freeino` probe): size, link count,
    /// block count and the whole block array go to zero, `i_dtime` is stamped
    /// with the release, and the mode, owner, flags and the three live
    /// timestamps stay - a check names the record by them.
    #[test]
    fn a_released_inode_stops_claiming_its_blocks() {
        let dev = Arc::new(format());
        let fs = Arc::new(mounted(dev.clone()));
        let root = fs.root();

        let file = root.create("doomed", NodeKind::File, None).expect("create");
        file.write_at(0, &[0x5A; 4096]).expect("write");
        // The cache is write-back, so the raw words below only name what the
        // write produced once it has reached the device.
        fs.flush_all();
        let ino = file.number() as u32;
        let mode_before = inode_word(&dev, ino, 0);
        let atime_before = inode_word(&dev, ino, 8);

        // It has real blocks before the name goes, so the claim below is about
        // something that was there.
        assert_ne!(inode_word(&dev, ino, 4), 0, "a written file has a size");
        assert_ne!(inode_word(&dev, ino, 28), 0, "and it holds blocks");
        assert_ne!(inode_word(&dev, ino, 40), 0, "named by its block array");

        root.unlink("doomed").expect("unlink");
        fs.flush_all();

        // The record no longer claims anything.
        assert_eq!(inode_word(&dev, ino, 4), 0, "i_size is cleared");
        assert_eq!(inode_word(&dev, ino, 28), 0, "i_blocks is cleared");
        assert_eq!(
            inode_word(&dev, ino, 26) & 0xFFFF,
            0,
            "i_links_count is cleared"
        );
        for entry in 0..15 {
            assert_eq!(
                inode_word(&dev, ino, 40 + entry * 4),
                0,
                "block pointer still claims a block"
            );
        }

        // And the release is dated, which is the word that separates "nobody
        // owns this" from "a record that still claims its blocks".
        assert_ne!(inode_word(&dev, ino, 20), 0, "i_dtime says when it went");

        // What a check reads it by is kept: the mode and the timestamps.
        assert_eq!(
            inode_word(&dev, ino, 0) & 0xFFFF,
            mode_before & 0xFFFF,
            "the mode stays, so the record is still nameable"
        );
        assert_eq!(inode_word(&dev, ino, 8), atime_before, "atime stays");

        // The number is free, so the next create may take it - and when it
        // does, the record is a fresh one rather than the dead shape above.
        let again = root.create("again", NodeKind::File, None).expect("create");
        again.write_at(0, b"live").expect("write");
        fs.flush_all();
        assert_eq!(inode_word(&dev, again.number() as u32, 4), 4, "a live size");
    }

    /// A file's size has two on-disk halves (`i_size` and `i_size_high`), and
    /// the driver has read both since the first ext4 commit but only §3.99
    /// put the **write** of the high half through a pinned path: a sparse file
    /// whose size crosses 4 GiB is the shape that makes the high word move.
    ///
    /// The probe's image (`MPOS_EXT4_BIG_IMG`) is 64 MiB of 1 KiB blocks
    /// holding a one-block file `f` whose size was set to **5 GiB** with
    /// `debugfs set_inode_field` - a size the medium cannot hold linearly, so
    /// reading it, growing it and truncating it up are all sparse walks.
    #[test]
    fn a_file_larger_than_four_gibibytes_is_read_and_written_sparsely() {
        let Some(path) = std::env::var("MPOS_EXT4_BIG_IMG").ok() else {
            return;
        };
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the big-file image");
        let sectors = file.metadata().expect("metadata").len() / 512;
        let dev: Arc<dyn BlockDev> = Arc::new(FileDev { file, sectors });
        let again_dev = dev.clone();
        let fs = mounted(dev);
        assert_eq!(fs.core.block_size(), 1024, "1 KiB blocks");
        let gi = 1u64 << 30;
        let f = fs.root().lookup("f").expect("the probe's file");
        assert_eq!(
            f.metadata().size,
            5 * gi,
            "the high word is part of the size: five gibibytes, not zero"
        );
        // A hole is zeros and reading it must not allocate: the middle of the
        // file is past the medium's end and still readable.
        let mut hole = [0xeeu8; 1024];
        assert_eq!(f.read_at(3 * gi, &mut hole), Ok(1024));
        assert_eq!(hole, [0u8; 1024], "a hole reads as zeros");

        // Growing through the high word: a write past 5 GiB moves i_size and
        // i_size_high, and the block it allocates is the only new one.
        let at = 5 * gi + 1024;
        assert_eq!(f.write_at(at, &vec![0x5a; 4096]), Ok(4096));
        assert_eq!(
            f.metadata().size,
            at + 4096,
            "the size crosses the 4 GiB word boundary and is read back whole"
        );
        let mut back = vec![0u8; 4096];
        assert_eq!(f.read_at(at, &mut back), Ok(4096));
        std::eprintln!(
            "MEASURE first data at {:?} size {}",
            back.iter().position(|&b| b != 0),
            f.metadata().size
        );
        assert_eq!(back, vec![0x5a; 4096], "the bytes just written");
        // ... and the hole between the old end and the write is still zeros.
        let mut between = [0xeeu8; 1024];
        assert_eq!(f.read_at(5 * gi, &mut between), Ok(1024));
        assert_eq!(between, [0u8; 1024], "the gap the write skipped");

        // Truncating **up** writes the high word without touching a block.
        assert_eq!(f.truncate(6 * gi), Ok(()));
        assert_eq!(f.metadata().size, 6 * gi, "six gibibytes");
        fs.flush_all();
        drop(f);

        // After a remount the record - both halves - is the driver's.
        let fs = mounted(again_dev);
        let again = fs.root().lookup("f").expect("f again");
        assert_eq!(
            again.metadata().size,
            6 * gi,
            "the high word survived a flush and a remount"
        );
        let mut tail = [0xeeu8; 512];
        assert_eq!(again.read_at(6 * gi - 512, &mut tail), Ok(512));
        assert_eq!(tail, [0u8; 512], "the grown tail is a hole");
        let mut kept = vec![0u8; 4096];
        assert_eq!(again.read_at(at, &mut kept), Ok(4096));
        assert_eq!(kept, vec![0x5a; 4096], "the written bytes stayed");
    }

    /// A committed transaction is durable in the log before its home blocks
    /// are checkpointed: dropping the mount with the head still naming it,
    /// the next mount replays it and sees the file.
    #[test]
    fn a_pending_transaction_replays_without_a_checkpoint() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone());
        fs.root()
            .create("pending", NodeKind::File, None)
            .expect("create");
        let (_, start) = journal_super(&dev);
        assert_ne!(
            start, 0,
            "the transaction is named in the log, not yet home"
        );
        drop(fs);
        let fs = mounted(dev.clone());
        assert!(
            fs.root().lookup("pending").is_ok(),
            "the remount replayed the pending transaction"
        );
        assert_eq!(journal_super(&dev).1, 0, "replay checkpointed the log");
    }

    /// More pending transactions than the ring can hold check the log point
    /// itself: the ring checkpoint writes the pending homes once, clears the
    /// head, and the next transaction starts at the ring's first block.
    #[test]
    fn a_full_journal_ring_checkpoints_and_keeps_every_transaction() {
        let dev = roomy_journaled_volume();
        let fs = mounted(dev.clone());
        let root = fs.root();
        for i in 0..8u32 {
            root.create(&alloc::format!("r{i}"), NodeKind::File, None)
                .expect("create");
        }
        for i in 0..8u32 {
            assert!(
                root.lookup(&alloc::format!("r{i}")).is_ok(),
                "r{i} survived the ring wrap"
            );
        }
        fs.core.checkpoint_pending();
        assert_eq!(journal_super(&dev).1, 0);
        drop(fs);
        let fs = mounted(dev.clone());
        for i in 0..8u32 {
            assert!(
                fs.root().lookup(&alloc::format!("r{i}")).is_ok(),
                "r{i} survived a remount"
            );
        }
    }

    /// A device that counts its read calls, so a test can assert a path did
    /// not go back to the medium for bytes the kernel already had.
    struct ReadCounting {
        inner: Arc<MemDev>,
        reads: AtomicUsize,
    }

    impl ReadCounting {
        fn new(inner: Arc<MemDev>) -> Arc<Self> {
            Arc::new(Self {
                inner,
                reads: AtomicUsize::new(0),
            })
        }
    }

    impl BlockDev for ReadCounting {
        fn capacity_sectors(&self) -> u64 {
            self.inner.capacity_sectors()
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.read_at(offset, buf)
        }

        fn write_at(&self, offset: u64, buf: &[u8]) {
            self.inner.write_at(offset, buf)
        }

        fn flush(&self) -> bool {
            self.inner.flush()
        }
    }

    /// The mount holds the journal superblock's block between transactions and
    /// a committed metadata block stays resident with the committed bytes, so
    /// a metadata edit after a create reads nothing from the device.
    #[test]
    fn a_metadata_edit_reads_no_block_the_kernel_already_had() {
        let dev = ReadCounting::new(journaled_volume());
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        let file = fs
            .root()
            .create("hot", NodeKind::File, None)
            .expect("create");
        let before = dev.reads.load(Ordering::Relaxed);
        file.set_mode(0o600);
        let after_edit = dev.reads.load(Ordering::Relaxed);
        assert_eq!(
            after_edit,
            before,
            "a metadata edit re-read {} block(s) the mount already held",
            after_edit - before
        );
    }

    /// A block the allocator just handed out starts as zeros: writing it must
    /// not read the previous owner's bytes back first. The pin writes 256
    /// fresh blocks; the device reads a handful of metadata blocks at most,
    /// where reading each data block first would show at least 256.
    #[test]
    fn writing_a_fresh_block_never_reads_it_first() {
        let dev = ReadCounting::new(Arc::new(format_sized(4096)));
        let fs = mounted(dev.clone() as Arc<dyn BlockDev>);
        let file = fs
            .root()
            .create("fresh", NodeKind::File, None)
            .expect("create");
        let before = dev.reads.load(Ordering::Relaxed);
        let body = vec![0x5au8; 256 * 1024];
        assert_eq!(file.write_at(0, &body), Ok(body.len()));
        let reads = dev.reads.load(Ordering::Relaxed) - before;
        assert!(
            reads < 16,
            "writing 256 fresh blocks read {reads} block(s) back from the device"
        );
    }
}

/// Test-only: the block whose next read must lose its way between
/// `ensure_block` and the copy-out's borrow - another core's miss taking that
/// clean, ready way as its `victim` in the gap (`docs/notes/` §3.124). A
/// thread-local rather than a module global, because the host suite runs its
/// tests in parallel and a read in another test must not consume the arm.
#[cfg(test)]
extern crate std;

#[cfg(test)]
std::thread_local! {
    static EVICT_BEFORE_COPY: core::cell::Cell<Option<u64>> = const { core::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn evict_before_next_copy_of(block: u64) {
    EVICT_BEFORE_COPY.with(|next| next.set(Some(block)));
}

#[cfg(test)]
fn take_evict_before_copy(block: u64) -> bool {
    EVICT_BEFORE_COPY.with(|next| {
        if next.get() == Some(block) {
            next.set(None);
            true
        } else {
            false
        }
    })
}
