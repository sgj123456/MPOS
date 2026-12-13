//! System V semaphores: the set table, the operations, and the undo list.
//!
//! A semaphore set is an array of counters any process holding its number may
//! adjust, and the adjustment a caller can ask for is the one that *waits*: a
//! negative operation that cannot be satisfied sleeps until another task raises
//! the counter, a zero operation sleeps until it *is* zero, and a set removed
//! under a sleeper wakes it with `EIDRM`. That is why this module lives in
//! `sched` rather than beside the segment table: what a set holds beyond its
//! counters is **waiting**, which is this module's business, and what it costs
//! on a process's death - the `SEM_UNDO` adjustments - is the per-process
//! cleanup `sched` already owns (ARCHITECTURE §3's V-3).
//!
//! The contract is Linux's, measured before any of it was written (Linux
//! 7.2.11, `docs/notes/probes/probe_sysv_sem.c`, `probe_sem2.c`, `probe_sem3.c`,
//! `probe_sem_unshare.c`; the record is `docs/notes/` §6.14). The facts that
//! shaped this file:
//!
//! * `semtimedop`'s timeout is **relative** (a 120 ms request returned after
//!   120.5 ms) and an expired one answers `EAGAIN`, not `ETIMEDOUT`;
//! * an operation array is **atomic**: if one entry cannot proceed, nothing is
//!   applied (`semop([+1 s0, -1 s1(0)], IPC_NOWAIT)` left `s0` alone);
//! * the values are capped at `SEMVMX` (32767) both ways: `semop(+1)` on 32767
//!   and `SETVAL(32768)` and `SETVAL(-1)` are all `ERANGE`;
//! * `sem_num >= nsems` is `EFBIG` (not `EINVAL`), more than `SEMOPM` (500)
//!   operations is `E2BIG`, and an empty array is `EINVAL`;
//! * `sem_flg` bits the kernel does not know are **ignored** (0x2000 accepted);
//! * the creator (or `CAP_SYS_ADMIN`) may `IPC_SET`/`IPC_RMID` (`EPERM`
//!   otherwise), while `semop` and every `GET*`/`SET*` go through the triads and
//!   answer `EACCES` - a set with mode `0000` refuses even its owner;
//! * a blocked `semop` is woken by another process's raise (50.6 ms later), by a
//!   **handler-bearing** signal (`EINTR`), or by `IPC_RMID` (`EIDRM`);
//! * `SEM_UNDO` records are per process, **not inherited by `fork`** (a child's
//!   exit left the parent's adjustment alone) and applied at exit; a child's own
//!   record is applied by its own exit; `unshare(CLONE_SYSVSEM)` keeps them
//!   (measured: the value went back to 0).
//!
//! **The table is per IPC namespace**, one slot space each, for the reason
//! `sysv_msg`'s header gives: the number a set is known by restarts at 0 in a
//! fresh namespace (measured, `docs/notes/probes/probe_ipcns.c`), so a slot index only
//! means anything inside its own space. Two consequences ride with it, both
//! handled here rather than hidden: waiters and `SEM_UNDO` records are keyed by
//! the set object (`Set::handle`) and not by its number, because two namespaces
//! can hold sets numbered alike; and an undo record names the object, so a task
//! that leaves its namespace does not have its adjustment land on a stranger
//! (§6.16).
//!
//! **The IPC namespace is the table's frame**: the number a set is known by
//! restarts at 0 in a fresh namespace (`probe_ipcns.c`, §6.16), so each
//! namespace has its own slot space (`Space`), a dead namespace's space is
//! dropped by [`forget`], and anything that must cross a space - a waiter, an
//! undo record - keys the set **object** rather than its number.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::sync::spin::RefLock;

use super::TaskId;
use crate::mm::ipc_id;

/// `IPC_PRIVATE`: the key that always makes a fresh set.
pub const IPC_PRIVATE: i32 = 0;

/// The triads of an `IPC_SET`-able mode.
pub const MODE_MASK: u32 = 0o777;

/// How many sets may exist at once - Linux's `SEMMNI` is 32000; this kernel's
/// bound is smaller for the same reason `SHMMNI` is (`docs/notes/` §6.14): a
/// table whose allocation a caller can steer needs one.
pub const SEMMNI: usize = 4_096;

/// The most semaphores one set may hold.
pub const SEMMSL: usize = 1_024;

/// The most semaphores all the sets together may hold, which is what keeps the
/// `i32` array behind a set from growing without bound.
pub const SEMMNS: usize = 65_536;

/// The most operations one `semop` may name (`SEMOPM`).
pub const SEMOPM: usize = 500;

/// The highest value a semaphore may reach, and the largest single adjustment
/// `SEM_UNDO` may carry (`SEMVMX`/`SEMAEM`).
pub const SEMVMX: i32 = 32_767;
pub const SEMAEM: i32 = 32_767;

/// `SEM_UNDO` and `IPC_NOWAIT`, the two bits a `sembuf`'s `sem_flg` carries.
/// The values are `ipc.h`'s octal words: `SEM_UNDO` is `0o10000` (0x1000) and
/// `IPC_NOWAIT` is `0o4000` (0x800), *not* 0x4000 - the spelling this file used
/// until a host run blocked in a `semop` that thought it had asked for
/// `NOWAIT`.
pub const SEM_UNDO: i16 = 0o10000;
pub const IPC_NOWAIT: i16 = 0o4000;

/// One `struct sembuf`: a slot, an operation, and its flags. The ABI's six-byte
/// record, read by the syscall layer and handed here as values.
#[derive(Clone, Copy)]
pub struct SemBuf {
    pub num: usize,
    pub op: i32,
    pub flags: i16,
}

/// Why a set operation was refused. The syscall layer maps these onto errnos.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SemError {
    /// The key names nothing and `IPC_CREAT` was not asked for.
    NoEntry,
    /// The key names something and `IPC_CREAT|IPC_EXCL` was asked for.
    Exists,
    /// The request would make the set bigger than the one the key names.
    TooSmall,
    /// `nsems` is zero or past `SEMMSL`.
    BadCount,
    /// The table, or its semaphore allowance, is full.
    Full,
    /// `sem_num` is past the set's end.
    BadSem,
    /// The value would leave `0..=SEMVMX`.
    Range,
    /// The operation cannot proceed now: the caller blocks, or reads `EAGAIN`.
    WouldBlock,
    /// The machine's `SEM_UNDO` budget cannot serve the records this call
    /// would add. Linux's answer when its `semadj` allocation fails.
    NoMemory,
}

/// A set's identity and permissions: everything `IPC_STAT` reports and
/// `IPC_SET` may change.
#[derive(Clone, Copy)]
pub struct Perm {
    pub key: i32,
    pub id: u64,
    pub uid: u32,
    pub gid: u32,
    pub cuid: u32,
    pub cgid: u32,
    pub mode: u32,
    pub seq: u16,
    pub nsems: usize,
}

/// What a set is beyond its permissions: the counters and the three clocks.
struct Inner {
    perm: Perm,
    /// The machine-wide identity waiters and undo records are keyed by, from
    /// `mm::ipc_id::next_handle` - never the namespace-numbered `perm.id`.
    handle: u64,
    values: Vec<i32>,
    /// `sem_otime`: the last `semop` that changed something.
    otime: i64,
    /// `sem_ctime`: creation, `IPC_SET`, `SETVAL`/`SETALL`.
    ctime: i64,
    /// The last task to `semop` on the set (`GETPID`, `sem_lpid`).
    lpid: u32,
}

/// One semaphore set.
pub struct Set {
    inner: RefLock<Inner>,
    /// `IPC_RMID` has been asked for. The set leaves the table at once - a
    /// number that named it is `EINVAL` from then on - but a waiter already
    /// asleep holds this `Arc` and reads this flag to answer `EIDRM`.
    removed: AtomicBool,
    /// Every undo list holding a record that names this set, so removal can
    /// take those records with it - Linux's `sma->list_id` inverted: the record
    /// names the object, so the object keeps a weak name of each list that has
    /// one. Weak because a list dies with its tasks, which this table does not
    /// watch; [`Set::purge_undo`] skips a dead one and the next
    /// [`UndoList::record`] sweeps it.
    undo_lists: RefLock<Vec<Weak<UndoList>>>,
}

impl Set {
    pub fn perm(&self) -> Perm {
        crate::sync::irq::with(|cs| self.inner.borrow(cs).borrow().perm)
    }

    pub fn id(&self) -> u64 {
        self.perm().id
    }

    /// The handle waiters and undo records are keyed by: unique across every
    /// namespace, where [`Self::id`] is only unique inside one.
    pub fn handle(&self) -> u64 {
        crate::sync::irq::with(|cs| self.inner.borrow(cs).borrow().handle)
    }

    pub fn nsems(&self) -> usize {
        self.perm().nsems
    }

    pub fn removed(&self) -> bool {
        self.removed.load(Ordering::Relaxed)
    }

    /// `sem_otime` and `sem_ctime`, for `IPC_STAT`.
    pub fn times(&self) -> (i64, i64) {
        crate::sync::irq::with(|cs| {
            let inner = self.inner.borrow(cs).borrow();
            (inner.otime, inner.ctime)
        })
    }

    /// The task that last operated on the set.
    pub fn lpid(&self) -> u32 {
        crate::sync::irq::with(|cs| self.inner.borrow(cs).borrow().lpid)
    }

    /// One counter, or `None` past the set's end.
    pub fn value(&self, sem: usize) -> Option<i32> {
        crate::sync::irq::with(|cs| {
            let inner = self.inner.borrow(cs).borrow();
            inner.values.get(sem).copied()
        })
    }

    /// Every counter, for `GETALL`. Bounded by `SEMMSL`, so the copy is bounded
    /// too.
    pub fn values(&self) -> Vec<i32> {
        crate::sync::irq::with(|cs| self.inner.borrow(cs).borrow().values.clone())
    }

    /// `SETVAL`: one counter, which may not leave `0..=SEMVMX`.
    pub fn set_value(&self, sem: usize, value: i32, now: i64) -> Result<(), SemError> {
        if !(0..=SEMVMX).contains(&value) {
            return Err(SemError::Range);
        }
        crate::sync::irq::with(|cs| {
            let mut inner = self.inner.borrow(cs).borrow_mut();
            let Some(slot) = inner.values.get_mut(sem) else {
                return Err(SemError::BadSem);
            };
            *slot = value;
            inner.ctime = now;
            Ok(())
        })
    }

    /// `SETALL`: every counter at once. The array must be exactly `nsems` long;
    /// a value outside the range refuses the whole call (nothing is written).
    pub fn set_all(&self, values: &[i32], now: i64) -> Result<(), SemError> {
        if values.iter().any(|v| !(0..=SEMVMX).contains(v)) {
            return Err(SemError::Range);
        }
        crate::sync::irq::with(|cs| {
            let mut inner = self.inner.borrow(cs).borrow_mut();
            if values.len() != inner.values.len() {
                return Err(SemError::BadSem);
            }
            inner.values.copy_from_slice(values);
            inner.ctime = now;
            Ok(())
        })
    }

    /// Rewrite the owner, group and triads: `IPC_SET`'s half, which leaves the
    /// creator and every bit above the triads alone.
    pub fn set_perm(&self, uid: u32, gid: u32, mode: u32, now: i64) {
        crate::sync::irq::with(|cs| {
            let mut inner = self.inner.borrow(cs).borrow_mut();
            inner.perm.uid = uid;
            inner.perm.gid = gid;
            inner.perm.mode = mode & MODE_MASK;
            inner.ctime = now;
        });
    }

    /// How many tasks are asleep wanting a negative operation on `sem`, and how
    /// many are waiting for it to read zero: `GETNCNT` and `GETZCNT`.
    pub fn waiting(&self, sem: usize) -> (usize, usize) {
        let handle = self.handle();
        crate::sync::irq::with(|cs| {
            let waiters = WAITERS.borrow(cs).borrow();
            let mut negative = 0;
            let mut zero = 0;
            for waiter in waiters.iter() {
                if waiter.set != handle || waiter.sem != sem {
                    continue;
                }
                match waiter.kind {
                    WaitKind::Negative => negative += 1,
                    WaitKind::Zero => zero += 1,
                }
            }
            (negative, zero)
        })
    }

    /// Take every list's records naming this set, and their budget with them.
    ///
    /// This is `IPC_RMID`'s half that Linux's `freeary` performs: it walks
    /// `sma->list_id` and frees each undo structure's `semadj` array, which
    /// `SEM_INFO`'s `semusz` shows as the count returning to where it started
    /// (`docs/notes/probes/probe_sem_undo_rmid.c`: baseline `1`, a live set
    /// `2`, after `IPC_RMID` back to `1`, three create/record/remove rounds
    /// still `1`). Without it a record outlives the object it adjusts, and a
    /// create/record/remove loop keeps one record - and the removed set -
    /// per round for the rest of the process's life.
    fn purge_undo(self: &Arc<Self>) {
        let lists = crate::sync::irq::with(|cs| {
            let mut attached = self.undo_lists.borrow(cs).borrow_mut();
            let live: Vec<Arc<UndoList>> = attached.iter().filter_map(Weak::upgrade).collect();
            attached.clear();
            live
        });
        for list in lists {
            list.forget_set(self);
        }
    }
}

// ---------------------------------------------------------------------------
// The table
// ---------------------------------------------------------------------------

/// One namespace's slot space, on the same slot-and-generation numbers the
/// segment table uses (`mm::ipc_id`).
///
/// `sems` is the semaphore allowance, and it is per space because Linux's
/// `SEMMNS` is: a namespace is held to the limit on its own semaphores, not to a
/// machine-wide pool shared with every other namespace.
struct Space {
    ns: Option<u64>,
    sets: Vec<Option<Arc<Set>>>,
    seqs: Vec<u16>,
    /// Semaphores claimed by this space's live sets, against [`SEMMNS`].
    sems: usize,
}

impl Space {
    const fn new(ns: Option<u64>) -> Space {
        Space {
            ns,
            sets: Vec::new(),
            seqs: Vec::new(),
            sems: 0,
        }
    }

    fn slot(&self, index: u64) -> Option<&Arc<Set>> {
        self.sets.get(index as usize)?.as_ref()
    }

    fn find_key(&self, key: i32) -> Option<Arc<Set>> {
        self.sets
            .iter()
            .flatten()
            .find(|set| set.perm().key == key)
            .cloned()
    }

    fn free_slot(&mut self) -> Option<u64> {
        if let Some(index) = self.sets.iter().position(|slot| slot.is_none()) {
            return Some(index as u64);
        }
        if self.sets.len() >= SEMMNI {
            return None;
        }
        self.sets.push(None);
        self.seqs.push(0);
        Some((self.sets.len() - 1) as u64)
    }
}

/// Every namespace's slot space, the machine's own made on first use.
///
/// A dead namespace's space is dropped with it by [`forget`], so the store is
/// bounded by the live IPC namespaces (`IPC_NAMESPACE_MAX`) and by `SEMMNI` per
/// space (`docs/notes/` §6.16, §8.0.53).
struct Table {
    spaces: Vec<Space>,
}

impl Table {
    const fn empty() -> Table {
        Table { spaces: Vec::new() }
    }

    fn space(&self, ns: Option<u64>) -> Option<&Space> {
        self.spaces.iter().find(|space| space.ns == ns)
    }

    fn space_mut(&mut self, ns: Option<u64>) -> &mut Space {
        if let Some(index) = self.spaces.iter().position(|space| space.ns == ns) {
            return &mut self.spaces[index];
        }
        self.spaces.push(Space::new(ns));
        self.spaces.last_mut().expect("just pushed")
    }
}

static TABLE: RefLock<Table> = RefLock::new(Table::empty());

/// Find a live set by the number that names it in namespace `ns`, checking the
/// generation.
pub fn lookup(ns: Option<u64>, id: i64) -> Option<Arc<Set>> {
    let (slot, seq) = ipc_id::decode(id)?;
    crate::sync::irq::with(|cs| {
        let table = TABLE.borrow(cs).borrow();
        let space = table.space(ns)?;
        if space.seqs.get(slot as usize).copied()? != seq {
            return None;
        }
        space.slot(slot).cloned()
    })
}

/// The set in namespace `ns`'s table slot `index`, for `SEM_STAT`/`SEM_STAT_ANY`.
pub fn by_slot(ns: Option<u64>, index: u64) -> Option<Arc<Set>> {
    crate::sync::irq::with(|cs| TABLE.borrow(cs).borrow().space(ns)?.slot(index).cloned())
}

/// Every live set of namespace `ns`, in slot order: what `/proc/sysvipc/sem`
/// walks.
pub fn all(ns: Option<u64>) -> Vec<Arc<Set>> {
    crate::sync::irq::with(|cs| {
        TABLE
            .borrow(cs)
            .borrow()
            .space(ns)
            .map(|space| space.sets.iter().flatten().cloned().collect())
            .unwrap_or_default()
    })
}

/// The highest slot a live set of `ns` occupies - the `IPC_INFO`/`SEM_INFO`
/// return value `ipcs` walks.
pub fn highest_slot(ns: Option<u64>) -> u64 {
    crate::sync::irq::with(|cs| {
        let table = TABLE.borrow(cs).borrow();
        match table
            .space(ns)
            .and_then(|space| space.sets.iter().rposition(|slot| slot.is_some()))
        {
            Some(index) => index as u64,
            None => 0,
        }
    })
}

/// How many sets are live in `ns` and how many semaphores they hold, for
/// `SEM_INFO`.
pub fn totals(ns: Option<u64>) -> (usize, usize) {
    crate::sync::irq::with(|cs| {
        let table = TABLE.borrow(cs).borrow();
        let Some(space) = table.space(ns) else {
            return (0, 0);
        };
        (space.sets.iter().flatten().count(), space.sems)
    })
}

/// The facts a new set is made from.
pub struct New {
    pub key: i32,
    pub nsems: usize,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub now: i64,
}

/// Make a set in `ns`, or answer the live one `key` already names **there**.
///
/// The size question is one-sided, measured: a request for **more** semaphores
/// than the set holds is `EINVAL`, while one for fewer is answered with the set
/// (`semget(key, 1, 0)` on a two-slot set returned its id). `IPC_CREAT|IPC_EXCL`
/// is `EEXIST` before either. A key is namespace-scoped, so the same key inside a
/// fresh namespace makes a new set numbered from 0 (measured, §6.16).
pub fn get_or_create(
    ns: Option<u64>,
    new: New,
    create: bool,
    exclusive: bool,
) -> Result<(Arc<Set>, bool), SemError> {
    if new.key != IPC_PRIVATE {
        let existing = crate::sync::irq::with(|cs| {
            TABLE
                .borrow(cs)
                .borrow()
                .space(ns)
                .and_then(|space| space.find_key(new.key))
        });
        if let Some(existing) = existing {
            if create && exclusive {
                return Err(SemError::Exists);
            }
            if new.nsems > existing.nsems() {
                return Err(SemError::BadCount);
            }
            return Ok((existing, false));
        }
        if !create {
            return Err(SemError::NoEntry);
        }
    }
    create_set(ns, new).map(|set| (set, true))
}

fn create_set(ns: Option<u64>, new: New) -> Result<Arc<Set>, SemError> {
    if new.nsems == 0 || new.nsems > SEMMSL {
        return Err(SemError::BadCount);
    }
    crate::sync::irq::with(|cs| {
        let mut table = TABLE.borrow(cs).borrow_mut();
        let space = table.space_mut(ns);
        if space.sems + new.nsems > SEMMNS {
            return Err(SemError::Full);
        }
        let slot = space.free_slot().ok_or(SemError::Full)?;
        let seq = space.seqs[slot as usize];
        let id = ipc_id::build(slot, seq);
        let set = Arc::new(Set {
            inner: RefLock::new(Inner {
                perm: Perm {
                    key: new.key,
                    id,
                    uid: new.uid,
                    gid: new.gid,
                    cuid: new.uid,
                    cgid: new.gid,
                    mode: new.mode & MODE_MASK,
                    seq,
                    nsems: new.nsems,
                },
                handle: ipc_id::next_handle(),
                values: alloc::vec![0; new.nsems],
                otime: 0,
                ctime: new.now,
                lpid: 0,
            }),
            removed: AtomicBool::new(false),
            undo_lists: RefLock::new(Vec::new()),
        });
        space.sets[slot as usize] = Some(Arc::clone(&set));
        Ok(set)
    })
}

/// Take a set out of `ns`'s table and wake everyone asleep on it with `EIDRM`.
///
/// `IPC_RMID` on a semaphore set is a *removal*, not the mark the segment table
/// keeps: there is nothing to keep the object alive by (a set has no
/// attachments), and Linux's own answer to the next call naming the number is
/// `EINVAL`. A waiter already asleep is the one case that still needs the
/// object, and it holds the `Arc` to read [`Set::removed`].
pub fn remove(ns: Option<u64>, id: i64, wake: impl FnMut(TaskId)) -> Option<Arc<Set>> {
    let set = crate::sync::irq::with(|cs| {
        let mut table = TABLE.borrow(cs).borrow_mut();
        let (slot, seq) = ipc_id::decode(id)?;
        let space = table.space_mut(ns);
        if space.seqs.get(slot as usize).copied()? != seq {
            return None;
        }
        let taken = space.sets.get_mut(slot as usize)?.take()?;
        space.sems = space.sems.saturating_sub(taken.nsems());
        if let Some(next) = space.seqs.get_mut(slot as usize) {
            *next = ipc_id::next_generation(*next);
        }
        Some(taken)
    })?;
    set.removed.store(true, Ordering::Relaxed);
    // A `semop` that already holds the `Arc` can add its last adjustment after
    // this point; the epoch is what makes the next record on any list sweep it.
    REMOVALS.fetch_add(1, Ordering::Relaxed);
    set.purge_undo();
    wake_waiters(set.handle(), wake);
    Some(set)
}

/// Drop the slot space a **dead** IPC namespace kept, for the reason
/// [`super::sysv_msg::forget`] gives.
///
/// A set an undo record still names stays alive through the record's own `Arc`,
/// and it is marked removed first so the dying task's exit pass skips it instead
/// of adding to a value nobody can read any more.
pub fn forget(ns: Option<u64>) {
    let gone = crate::sync::irq::with(|cs| {
        let mut table = TABLE.borrow(cs).borrow_mut();
        let at = table.spaces.iter().position(|space| space.ns == ns)?;
        Some(table.spaces.remove(at))
    });
    if let Some(space) = gone {
        REMOVALS.fetch_add(1, Ordering::Relaxed);
        for set in space.sets.iter().flatten() {
            set.removed.store(true, Ordering::Relaxed);
            set.purge_undo();
        }
    }
}

// ---------------------------------------------------------------------------
// The waiters
// ---------------------------------------------------------------------------

/// Which of the two sleeps a waiter is in: a negative operation that could not
/// be satisfied, or a zero operation on a non-zero counter. The two are counted
/// separately by `GETNCNT`/`GETZCNT`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitKind {
    Negative,
    Zero,
}

struct Waiter {
    /// The set's **handle** (`Set::handle`), not its number: two namespaces can
    /// hold sets numbered alike, and a wake meant for one must not reach the
    /// other.
    set: u64,
    sem: usize,
    kind: WaitKind,
    task: TaskId,
    /// Set by a wake. The task polls this from inside `block_until_nanos`,
    /// so a waker never has to find it anywhere else.
    woken: bool,
}

static WAITERS: RefLock<Vec<Waiter>> = RefLock::new(Vec::new());

/// Register the running task as asleep on `sem`, *before* the condition is
/// re-checked: the other order has a window in which a raise goes to nobody and
/// the sleeper never hears it.
fn register(set: u64, sem: usize, kind: WaitKind, task: TaskId) {
    crate::sync::irq::with(|cs| {
        let mut waiters = WAITERS.borrow(cs).borrow_mut();
        // One place per task: a retry replaces the entry rather than piling up.
        waiters.retain(|waiter| waiter.task != task);
        waiters.push(Waiter {
            set,
            sem,
            kind,
            task,
            woken: false,
        });
    });
}

fn unregister(task: TaskId) {
    crate::sync::irq::with(|cs| {
        WAITERS
            .borrow(cs)
            .borrow_mut()
            .retain(|waiter| waiter.task != task);
    });
}

fn is_woken(task: TaskId) -> bool {
    crate::sync::irq::with(|cs| {
        WAITERS
            .borrow(cs)
            .borrow()
            .iter()
            .any(|waiter| waiter.task == task && waiter.woken)
    })
}

/// Mark every task asleep on the set with this handle woken, and wake each one.
///
/// The wake callback rather than `crate::sched::wake` because two callers exist:
/// a `semop` that raised a counter (which may take the task table itself) and
/// the exit path, which already holds it mutably and must hand its own wake
/// through (`exit_group` does the same).
pub fn wake_waiters(set: u64, mut wake: impl FnMut(TaskId)) {
    let woken: Vec<TaskId> = crate::sync::irq::with(|cs| {
        let mut waiters = WAITERS.borrow(cs).borrow_mut();
        let mut woken = Vec::new();
        for waiter in waiters.iter_mut() {
            if waiter.set == set && !waiter.woken {
                waiter.woken = true;
                woken.push(waiter.task);
            }
        }
        woken
    });
    for task in woken {
        wake(task);
    }
}

// ---------------------------------------------------------------------------
// The operations
// ---------------------------------------------------------------------------

/// What one `semop` attempt came to.
pub enum Attempt {
    /// Applied, and the set's counters moved.
    Done,
    /// Cannot proceed now. The running task has been registered as a waiter
    /// when `park` was given, inside the same critical section that found it
    /// blocked - so no raise can slip between the check and the sleep.
    Blocked,
    /// Refused: nothing was applied and no waiter was registered.
    Refused(SemError),
}

/// The value of `sem` as the operations so far in this call have left it.
///
/// Two entries in one array may name the same semaphore, and the second must see
/// the first's effect (Linux checks the array sequentially) - while the stored
/// values may not be written until the whole array is known to be satisfiable.
fn working_value(values: &[i32], changes: &[(usize, i32)], sem: usize) -> i32 {
    for (num, value) in changes.iter().rev() {
        if *num == sem {
            return *value;
        }
    }
    values[sem]
}

/// Try to apply `ops` atomically.
///
/// `park` is the task to register as a waiter if the array cannot proceed, or
/// `None` for a caller that will not block (`IPC_NOWAIT`, or a `SEM_UNDO` list
/// being applied at exit). Registration happens while the set's own lock is
/// held, which is the ordering the "no lost wake" argument depends on: a raiser
/// must take that same lock to change a counter.
pub fn semop_attempt(
    set: &Arc<Set>,
    ops: &[SemBuf],
    undo: Option<&Arc<UndoList>>,
    now: i64,
    pid: u32,
    park: Option<TaskId>,
) -> Attempt {
    let nsems = set.nsems();
    // Read out before the borrow below: `Set::handle` goes through the same
    // `RefCell` this closure holds mutably - the first draft asked for the *id*
    // inside and the machine panicked with "already mutably borrowed" on the
    // first operation that had to block.
    let handle = set.handle();
    crate::sync::irq::with(|cs| {
        let mut inner = set.inner.borrow(cs).borrow_mut();
        let mut changes: Vec<(usize, i32)> = Vec::with_capacity(ops.len());
        let mut adjust: Vec<(usize, i32)> = Vec::new();
        let mut blocked: Option<(usize, WaitKind, i16)> = None;
        for op in ops {
            if op.num >= nsems {
                return Attempt::Refused(SemError::BadSem);
            }
            let current = working_value(&inner.values, &changes, op.num);
            let next = match op.op {
                0 => {
                    if current != 0 {
                        blocked = Some((op.num, WaitKind::Zero, op.flags));
                        break;
                    }
                    current
                }
                delta if delta > 0 => {
                    match current.checked_add(delta) {
                        Some(next) if next <= SEMVMX => next,
                        // Past the maximum is a refusal, not a clamp: Linux
                        // answers `ERANGE` (measured on a current host).
                        _ => return Attempt::Refused(SemError::Range),
                    }
                }
                delta => match current.checked_add(delta) {
                    Some(next) if next >= 0 => next,
                    // Not enough value to take: this is the wait, not an error.
                    _ => {
                        blocked = Some((op.num, WaitKind::Negative, op.flags));
                        break;
                    }
                },
            };
            changes.push((op.num, next));
            if op.flags & SEM_UNDO != 0 && op.op != 0 {
                // The adjustment is the operation **negated**: it is what the
                // exit pass adds back, so a `+2` recorded here is a `-2` there
                // (Linux's `semadj -= sem_op`). Measured the only way that
                // settles it: `+1` with `SEM_UNDO`, then exit, leaves the value
                // at 0 rather than 2.
                adjust.push((op.num, -op.op));
            }
        }
        if let Some((sem, kind, flags)) = blocked {
            // `IPC_NOWAIT` is the *operation's* flag, not the call's: the array
            // that cannot proceed answers `EAGAIN` when the entry that blocked
            // carries it, and sleeps otherwise. Measured both ways, and the
            // first draft asked the caller instead - so a `semop(-1,
            // IPC_NOWAIT)` at zero slept for ever and hung the sweep.
            if flags & IPC_NOWAIT != 0 || park.is_none() {
                return Attempt::Refused(SemError::WouldBlock);
            }
            register(handle, sem, kind, park.expect("checked above"));
            return Attempt::Blocked;
        }
        // The records are charged **before** anything is written: a `semop`
        // that cannot afford its undo record must change no counter, or the
        // adjustment it wanted to record would be lost with the raise applied
        // (the budget is a refusal, not a partial apply).
        let mut charge = match undo {
            Some(_) => match UndoCharge::reserve(adjust.len()) {
                Some(charge) => Some(charge),
                None => return Attempt::Refused(SemError::NoMemory),
            },
            None => None,
        };
        for (sem, value) in &changes {
            inner.values[*sem] = *value;
        }
        inner.otime = now;
        inner.lpid = pid;
        if let Some(undo) = undo {
            let mut spent = 0usize;
            for (sem, delta) in adjust {
                // The record names the **object**, not its number: a task that
                // leaves its IPC namespace must not have the adjustment land on
                // whatever set holds the same number in the namespace it
                // entered (§6.16).
                if undo.record(set, sem, delta) {
                    spent += 1;
                }
            }
            if let Some(charge) = charge.as_mut() {
                charge.spend(spent);
            }
        }
        Attempt::Done
    })
}

/// Sleep until a wake marks this task, the deadline passes, or a signal arrives.
///
/// `deadline` is **nanoseconds** since boot, the clock `semtimedop`'s relative
/// timeout is added to and the only clock the park answers to. (A first draft
/// once multiplied a nanosecond value through the machine's tick here, and a
/// 120 ms `semtimedop` hung the sweep instead of answering `EAGAIN` - which is
/// the same two-clocks mistake the 2026-10-24 freeze scaled up, §6.23.)
///
/// The caller has already registered itself (inside the attempt that found the
/// array blocked), so this only waits and then leaves the queue.
#[cfg(target_os = "none")]
pub fn park(task: TaskId, deadline: Option<u64>) -> super::WaitEnd {
    let end = super::block_until_nanos(|| is_woken(task), deadline.unwrap_or(u64::MAX));
    unregister(task);
    end
}

// ---------------------------------------------------------------------------
// The undo list
// ---------------------------------------------------------------------------

/// What one undo record costs the machine's budget: the record itself and the
/// slack a doubling `Vec` leaves behind (its capacity can be twice its length),
/// which is a multiplier a record count alone would hide.
const UNDO_RECORD_COST: usize = 2 * core::mem::size_of::<Undo>();

/// The machine-wide ceiling on `SEM_UNDO` records, in [`UNDO_RECORD_COST`]
/// bytes.
///
/// **A named divergence, forced by §8.0's allocator rule.** A record is held per
/// *process and slot*: the per-namespace semaphore allowance (`SEMMNS`) and the
/// task table (`MAX_TASKS`) multiply into a store past this machine's heap,
/// where Linux has the OOM killer and this kernel has a panicking allocator.
/// 16 MiB is a ceiling a lane can always serve; a `semop` whose records do not
/// fit answers `ENOMEM`, which is Linux's own answer when `get_sem_undo_list`
/// cannot allocate its `semadj`. Linux itself carries no machine-wide undo
/// ceiling.
pub const MACHINE_UNDO_BYTES: usize = 16 << 20;

/// How the ceiling is kept: the same `reserve`/`release` pair drives the static
/// and a host test's own instance, the shape the message budget uses (§8.0.46).
struct Budget {
    ceiling: usize,
    used: AtomicUsize,
}

impl Budget {
    const fn new(ceiling: usize) -> Budget {
        Budget {
            ceiling,
            used: AtomicUsize::new(0),
        }
    }

    /// Take `cost` from the budget, or answer `false` when it does not fit.
    /// Compare-and-swap rather than `fetch_add` so a refusal never moves the
    /// counter, and two cores cannot both take the last room.
    fn reserve(&self, cost: usize) -> bool {
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let Some(next) = used.checked_add(cost) else {
                return false;
            };
            if next > self.ceiling {
                return false;
            }
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(seen) => used = seen,
            }
        }
    }

    /// Give `cost` back: a record that left the machine through `take` (applied
    /// or moved), a removal's purge, or a list's death.
    fn release(&self, cost: usize) {
        let _ = self
            .used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                Some(used.saturating_sub(cost))
            });
    }

    /// The host pins' window onto the counter; the guest reads `SEM_INFO`.
    #[cfg(test)]
    fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }
}

static UNDO: Budget = Budget::new(MACHINE_UNDO_BYTES);

/// What the machine's undo store holds right now, in budget bytes: the host
/// pins' window (the guest's is `SEM_INFO`'s `semusz`, which `undo_stats`
/// feeds).
#[cfg(test)]
pub fn undo_bytes() -> usize {
    UNDO.used()
}

/// How many set removals have happened since boot: the number an [`UndoList`]
/// compares against to know its sweep is stale.
///
/// A removal cannot take the table's records with it alone: a `semop` that
/// already holds the `Arc` can push its last adjustment after the purge. The
/// epoch is that race's backstop - the next record the list takes sweeps what
/// the removal left behind.
static REMOVALS: AtomicU64 = AtomicU64::new(0);

/// The room a `semop` is about to need, taken before any counter is written so
/// a refusal applies nothing.
///
/// `SEM_UNDO`'s record is added *after* the values change (the record is what
/// the exit pass will undo), so the charge cannot be taken at the push: a
/// refusal there would leave the values raised and no record to lower them.
/// One reservation covers the call's whole adjustment array, and the part
/// folding left unused goes back when the charge drops.
struct UndoCharge {
    bytes: usize,
}

impl UndoCharge {
    /// Reserve room for `records` new records, or answer `None` when the
    /// machine's budget cannot serve them.
    fn reserve(records: usize) -> Option<UndoCharge> {
        let bytes = records * UNDO_RECORD_COST;
        if UNDO.reserve(bytes) {
            Some(UndoCharge { bytes })
        } else {
            None
        }
    }

    /// `records` of the reservation became new records and stay charged; the
    /// rest is returned when the charge drops.
    fn spend(&mut self, records: usize) {
        self.bytes = self.bytes.saturating_sub(records * UNDO_RECORD_COST);
    }
}

impl Drop for UndoCharge {
    fn drop(&mut self) {
        UNDO.release(self.bytes);
    }
}

/// One process's `SEM_UNDO` adjustments: what to add back to a counter when the
/// process exits.
///
/// Per *process*, which is why it is held by `Arc` and shared by the tasks a
/// `CLONE_SYSVSEM` clone creates (that is the flag's whole meaning, and
/// `pthread_create` passes it). A plain `fork` gives the child **no** list - not
/// a copy - which is measured: a child that exits does not apply its parent's
/// adjustments. The last holder's exit applies the list, which is Linux's
/// `exit_sem` and its `refcount_dec_and_test`.
pub struct UndoList {
    records: RefLock<Vec<Undo>>,
    /// The removal epoch [`Self::records`] was last swept against, read and
    /// written under that borrow (an atomic only for the `Sync` a `Cell`
    /// would not give).
    swept: AtomicU64,
}

/// One adjustment: the set **object**, the slot in it, and what to add back at
/// exit - the operation *negated*, which is Linux's `semadj`.
///
/// The object rather than its number, which used to be enough: numbers are
/// per-namespace now, so a record keyed by one could name a stranger's set after
/// an `unshare(CLONE_NEWIPC)` (§6.16). Holding the `Arc` is also what lets the
/// exit pass see that the set was removed - `Set::removed` is the flag the
/// record reads before it touches anything.
struct Undo {
    set: Arc<Set>,
    sem: usize,
    adjustment: i32,
}

impl Default for UndoList {
    fn default() -> UndoList {
        UndoList {
            records: RefLock::new(Vec::new()),
            swept: AtomicU64::new(0),
        }
    }
}

impl UndoList {
    pub fn new() -> UndoList {
        UndoList::default()
    }

    /// Add `delta` to this set-and-slot's adjustment, folding into a record that
    /// is already there: Linux's `sem_undo` keeps one `semadj` per set and slot,
    /// which is also what makes a `+1` then a `-1` cancel out to nothing.
    ///
    /// Answers `true` when a new record was **pushed** - the caller holds the
    /// [`UndoCharge`] for it - and `false` when it folded or when this push
    /// swept records of sets removed since the last one.
    fn record(self: &Arc<Self>, set: &Arc<Set>, sem: usize, delta: i32) -> bool {
        crate::sync::irq::with(|cs| {
            let mut records = self.records.borrow(cs).borrow_mut();
            let epoch = REMOVALS.load(Ordering::Relaxed);
            if self.swept.load(Ordering::Relaxed) != epoch {
                // What a removal could not take (a record that landed after its
                // purge) leaves here, and its charge with it.
                let before = records.len();
                records.retain(|record| !record.set.removed());
                let pruned = before - records.len();
                self.swept.store(epoch, Ordering::Relaxed);
                if pruned != 0 {
                    UNDO.release(pruned * UNDO_RECORD_COST);
                }
            }
            if let Some(record) = records
                .iter_mut()
                .find(|record| Arc::ptr_eq(&record.set, set) && record.sem == sem)
            {
                record.adjustment = record
                    .adjustment
                    .saturating_add(delta)
                    .clamp(-SEMAEM, SEMAEM);
                return false;
            }
            Self::attach(set, self);
            records.push(Undo {
                set: Arc::clone(set),
                sem,
                adjustment: delta.clamp(-SEMAEM, SEMAEM),
            });
            true
        })
    }

    /// Register this list on `set`, so a later `IPC_RMID` can take this list's
    /// records with it.
    fn attach(set: &Arc<Set>, list: &Arc<Self>) {
        crate::sync::irq::with(|cs| {
            let mut lists = set.undo_lists.borrow(cs).borrow_mut();
            let me = Arc::downgrade(list);
            if !lists.iter().any(|other| Weak::ptr_eq(other, &me)) {
                lists.retain(|other| other.strong_count() != 0);
                lists.push(me);
            }
        });
    }

    /// Drop every record naming `set`, returning their budget: what
    /// [`Set::purge_undo`] calls when `IPC_RMID` or a namespace's death ends
    /// the object (`Linux`'s `freeary` frees the `semadj` array there).
    fn forget_set(&self, set: &Arc<Set>) {
        crate::sync::irq::with(|cs| {
            let mut records = self.records.borrow(cs).borrow_mut();
            let before = records.len();
            records.retain(|record| !Arc::ptr_eq(&record.set, set));
            let pruned = before - records.len();
            if pruned != 0 {
                UNDO.release(pruned * UNDO_RECORD_COST);
            }
        });
    }

    /// How many records it holds, for the kernel's own tests and the exit pass's
    /// "nothing to do" case.
    pub fn len(&self) -> usize {
        crate::sync::irq::with(|cs| self.records.borrow(cs).borrow().len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Take every record out, leaving the list empty. The caller takes over the
    /// charge for what it received: [`apply_undo`] gives it back when the
    /// adjustments are applied, and [`unshare_undo`] moves it to the fresh list.
    fn take(&self) -> Vec<Undo> {
        crate::sync::irq::with(|cs| core::mem::take(&mut *self.records.borrow(cs).borrow_mut()))
    }

    /// Take `moved` records another list already holds the charge for - the
    /// `unshare(CLONE_SYSVSEM)` move, which is not a new record. `self` is the
    /// fresh, empty list the records are moving to; the charge travels with
    /// them and leaves when this list applies or drops them.
    #[cfg(target_os = "none")]
    fn adopt(&self, moved: Vec<Undo>) {
        crate::sync::irq::with(|cs| {
            *self.records.borrow(cs).borrow_mut() = moved;
        });
    }
}

impl Drop for UndoList {
    fn drop(&mut self) {
        // Whatever is still here leaves the machine with the list: the one end
        // every task's records pass, whatever took them out before.
        let held = crate::sync::irq::with(|cs| self.records.borrow(cs).borrow().len());
        UNDO.release(held * UNDO_RECORD_COST);
    }
}

/// Apply a dying task's undo list, then wake everyone a change could satisfy.
///
/// The value is *clamped* to `0..=SEMVMX` rather than refused - an adjustment
/// from the past meets counters that have moved since, and Linux's `sem_undo`
/// clamps for the same reason. A set that was removed in the meantime is
/// skipped: its records are about an object that no longer exists.
pub fn apply_undo(list: &UndoList, mut wake: impl FnMut(TaskId)) {
    let records = list.take();
    // The adjustments leave the store here: they have been applied to the
    // counters and nothing can read them again, so their charge goes back.
    UNDO.release(records.len() * UNDO_RECORD_COST);
    let mut touched: Vec<u64> = Vec::new();
    for record in records {
        // A set that was removed in the meantime is skipped: the record is about
        // an object that no longer exists, and its number may already name a
        // different one in this namespace.
        if record.set.removed() {
            continue;
        }
        let set = &record.set;
        crate::sync::irq::with(|cs| {
            let mut inner = set.inner.borrow(cs).borrow_mut();
            let Some(value) = inner.values.get_mut(record.sem) else {
                return;
            };
            *value = value.saturating_add(record.adjustment).clamp(0, SEMVMX);
        });
        touched.push(set.handle());
    }
    touched.sort_unstable();
    touched.dedup();
    for set in touched {
        wake_waiters(set, &mut wake);
    }
}

/// `unshare(CLONE_SYSVSEM)`'s half: give the caller a list of its own, carrying
/// the records it already had.
///
/// Measured on a current host (`docs/notes/probes/probe_sem_unshare.c`): a process that
/// records `+1` with `SEM_UNDO`, calls `unshare(CLONE_SYSVSEM)` and exits has
/// its adjustment applied - so the records are *kept*, not dropped. Moving them
/// out of the shared list is what keeps that true for a process that unshares
/// on its own; the thread-sharing case is named in `docs/notes/` §6.14.
#[cfg(target_os = "none")]
pub fn unshare_undo() {
    super::with_table(|t| {
        let me = t.cur();
        let Some(shared) = t.task(me).sem_undo.clone() else {
            return;
        };
        let moved = shared.take();
        let fresh = UndoList::new();
        // A move, not a copy: the records already exist and the shared list's
        // charge goes with them. Re-recording each one would charge the same
        // adjustment twice.
        fresh.adopt(moved);
        let mut fresh = Some(Arc::new(fresh));
        if fresh.as_ref().is_some_and(|list| list.is_empty()) {
            fresh = None;
        }
        t.task_mut(me).sem_undo = fresh;
    });
}

/// How many undo records, and how many lists holding them, the machine's tasks
/// have: `SEM_INFO`'s `semusz`/`semaem`, which Linux re-purposes as usage
/// statistics there.
#[cfg(target_os = "none")]
pub fn undo_stats() -> (usize, usize) {
    super::with_table(|t| {
        let mut records = 0;
        let mut lists = 0;
        for task in t.tasks.iter().flatten() {
            if let Some(list) = &task.sem_undo {
                records += list.len();
                lists += 1;
            }
        }
        (records, lists)
    })
}

#[cfg(not(target_os = "none"))]
pub fn undo_stats() -> (usize, usize) {
    (0, 0)
}

/// The running task's undo list, making one if it has none.
#[cfg(target_os = "none")]
pub fn undo_list() -> Arc<UndoList> {
    super::with_table(|t| {
        let me = t.cur();
        if let Some(list) = &t.task(me).sem_undo {
            return Arc::clone(list);
        }
        let list = Arc::new(UndoList::new());
        t.task_mut(me).sem_undo = Some(Arc::clone(&list));
        list
    })
}

/// Apply the dying task's undo list if it is the last holder of it.
///
/// Called from the exit path, inside the task table's own borrow - hence the
/// wake callback, which is the caller's `Table::wake` (`crate::sched::wake`
/// would take the table a second time).
#[cfg(target_os = "none")]
pub fn exit_undo(dying: TaskId, group_dead: bool, wake: impl FnMut(TaskId)) {
    super::with_table(|t| {
        let taken = t.task_mut(dying).sem_undo.take();
        let Some(list) = taken else {
            return;
        };
        // The *process's* exit is the one Linux applies on, and the list is
        // applied by whoever holds it last: a thread that is not its group's
        // last leaves the records to its siblings, and a process sharing the
        // list with a `CLONE_SYSVSEM` child leaves them to that child.
        if group_dead && Arc::strong_count(&list) == 1 {
            apply_undo(&list, wake);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two `sem_flg` bits, against `ipc.h`'s octal spelling. `IPC_NOWAIT`
    /// is the one a hex 0x4000 looks right for and is not: a kernel that used
    /// it does not see the flag a caller wrote, so a `semop` that should answer
    /// `EAGAIN` parks instead.
    #[test]
    fn the_semaphore_flags_are_ipc_hs_octal_words() {
        assert_eq!(SEM_UNDO, 0x1000);
        assert_eq!(IPC_NOWAIT, 0x800);
    }

    /// The limits are what `IPC_INFO` reports and what the table enforces; the
    /// arithmetic tests below do not touch the static table (a host test shares
    /// it with nothing, but a kernel run does).
    #[test]
    fn the_limits_are_reported_and_sane() {
        assert_eq!(SEMMNI, 4_096);
        assert_eq!(SEMMSL, 1_024);
        assert_eq!(SEMMNS, 65_536);
        assert_eq!(SEMOPM, 500);
        assert_eq!(SEMVMX, 32_767);
        assert_eq!(SEMAEM, 32_767);
        // The allowance has to hold at least one full set, or no set could be
        // made at the largest size the other limit allows.
        assert!(SEMMNS >= SEMMSL);
    }

    /// The undo fold: repeated adjustments of one slot are one record, which is
    /// what makes `+1` then `-1` cancel rather than apply twice.
    #[test]
    fn an_undo_record_folds_and_saturates() {
        let set = fresh();
        let list = alloc::sync::Arc::new(UndoList::new());
        list.record(&set, 0, -3);
        list.record(&set, 0, 2);
        list.record(&set, 1, 5);
        assert_eq!(list.len(), 2);
        let records = list.take();
        assert!(list.is_empty());
        assert_eq!(records.len(), 2);
        let first = records.iter().find(|r| r.sem == 0).expect("slot 0");
        assert_eq!(first.adjustment, -1);
        let second = records.iter().find(|r| r.sem == 1).expect("slot 1");
        assert_eq!(second.adjustment, 5);
    }

    /// A removal takes the records naming the set, and their charge, with it -
    /// the door Linux's `freeary` has (measured: `SEM_INFO`'s `semusz` returns
    /// to baseline, `docs/notes/probes/probe_sem_undo_rmid.c`) and the reason a
    /// create/record/remove loop is bounded: without it every round left one
    /// record per slot and kept the removed set alive through it.
    #[test]
    fn a_removed_set_takes_its_undo_records_and_their_charge() {
        let _lock = crate::sched::test_lock::take();
        let set = fresh_with(2);
        let id = set.id() as i64;
        let list = alloc::sync::Arc::new(UndoList::new());
        let before = undo_bytes();
        let mut charge = UndoCharge::reserve(2).expect("the budget has room for two records");
        assert!(list.record(&set, 0, 1));
        assert!(list.record(&set, 1, 1));
        charge.spend(2);
        drop(charge);
        assert_eq!(list.len(), 2);
        assert_eq!(undo_bytes(), before + 2 * UNDO_RECORD_COST);
        assert!(remove(MACHINE, id, |_| {}).is_some());
        assert!(list.is_empty());
        assert_eq!(undo_bytes(), before);
    }

    /// The sweep that makes removal's race safe: a record that lands on a list
    /// *after* the set's purge is dropped by the next record the list takes.
    ///
    /// `remove` cannot close that window from the table's side - a `semop`
    /// already holding the `Arc` may not have recorded yet - so the epoch check
    /// in `record` is the other half, and this is its pin.
    #[test]
    fn a_record_left_on_a_removed_set_is_swept_by_the_next_one() {
        let _lock = crate::sched::test_lock::take();
        let gone = fresh_with(2);
        let alive = fresh_with(2);
        let list = alloc::sync::Arc::new(UndoList::new());
        let before = undo_bytes();
        let mut charge = UndoCharge::reserve(2).expect("the budget has room");
        assert!(list.record(&gone, 0, 1));
        assert!(list.record(&alive, 0, 1));
        charge.spend(2);
        drop(charge);
        // The shape of the race: the set is gone, the record was not there when
        // its purge ran.
        gone.removed.store(true, Ordering::Relaxed);
        REMOVALS.fetch_add(1, Ordering::Relaxed);
        let mut charge = UndoCharge::reserve(1).expect("the budget has room");
        assert!(list.record(&alive, 1, 1));
        charge.spend(1);
        drop(charge);
        assert_eq!(list.len(), 2);
        let records = list.take();
        assert!(
            records
                .iter()
                .all(|record| Arc::ptr_eq(&record.set, &alive)),
            "the removed set's record outlived the sweep"
        );
        // `take` handed the charge to this test; give it back as `apply_undo`
        // would.
        UNDO.release(records.len() * UNDO_RECORD_COST);
        assert_eq!(undo_bytes(), before);
    }

    /// The budget's arithmetic, on a value so the reading does not depend on
    /// what the machine has already spent: two records fit, the third does not,
    /// and a release makes room again.
    #[test]
    fn the_undo_budget_refuses_past_its_ceiling_and_a_release_makes_room() {
        let budget = Budget::new(2 * UNDO_RECORD_COST);
        assert!(budget.reserve(UNDO_RECORD_COST));
        assert!(budget.reserve(UNDO_RECORD_COST));
        assert!(!budget.reserve(UNDO_RECORD_COST));
        assert_eq!(budget.used(), 2 * UNDO_RECORD_COST);
        budget.release(UNDO_RECORD_COST);
        assert!(budget.reserve(UNDO_RECORD_COST));
        assert_eq!(budget.used(), 2 * UNDO_RECORD_COST);
    }

    /// A `semop` that cannot afford its undo record changes nothing: the value
    /// is not raised and the refusal is `NoMemory`. The budget is a refusal,
    /// not a partial apply - a raise without its record would be an adjustment
    /// nobody can undo.
    #[test]
    fn a_full_undo_budget_refuses_the_semop_before_it_applies() {
        let _lock = crate::sched::test_lock::take();
        let set = fresh();
        let list = alloc::sync::Arc::new(UndoList::new());
        // Fill the machine's store with a reservation this test owns.
        let room = MACHINE_UNDO_BYTES.saturating_sub(undo_bytes());
        if room >= UNDO_RECORD_COST {
            assert!(UNDO.reserve(room), "the room the budget reported must fit");
            assert!(matches!(
                semop_attempt(&set, &[buf(0, 1, SEM_UNDO)], Some(&list), 1, 1, None),
                Attempt::Refused(SemError::NoMemory)
            ));
            assert_eq!(set.value(0), Some(0));
            assert_eq!(list.len(), 0);
            UNDO.release(room);
        }
        // With the store back, the same call is served and the record lands.
        assert!(matches!(
            semop_attempt(&set, &[buf(0, 1, SEM_UNDO)], Some(&list), 2, 1, None),
            Attempt::Done
        ));
        assert_eq!(set.value(0), Some(1));
        assert_eq!(list.len(), 1);
        apply_undo(&list, |_| {});
        assert_eq!(set.value(0), Some(0));
    }

    /// A set made for a test: `IPC_PRIVATE` so no other test can collide with
    /// it, one semaphore, mode 0600.
    /// The machine's own namespace, the key every host test's table reads use.
    const MACHINE: Option<u64> = None;

    fn fresh() -> alloc::sync::Arc<Set> {
        fresh_with(1)
    }

    fn fresh_with(nsems: usize) -> alloc::sync::Arc<Set> {
        get_or_create(
            MACHINE,
            New {
                key: IPC_PRIVATE,
                nsems,
                mode: 0o600,
                uid: 0,
                gid: 0,
                now: 1,
            },
            true,
            false,
        )
        .expect("a private set")
        .0
    }

    fn buf(num: usize, op: i32, flags: i16) -> SemBuf {
        SemBuf { num, op, flags }
    }

    /// A raise applies; a `-1` at zero with `IPC_NOWAIT` refuses with the
    /// *caller's* signal to try again, and leaves no waiter behind - the bug
    /// the first draft had was registering one anyway, so a non-blocking call
    /// slept for ever.
    #[test]
    fn a_nowait_refusal_registers_no_waiter() {
        let set = fresh();
        assert!(matches!(
            semop_attempt(&set, &[buf(0, 1, 0)], None, 1, 1, None),
            Attempt::Done
        ));
        assert_eq!(set.value(0), Some(1));
        // `-2` against a value of 1: the take cannot be satisfied, which is the
        // refusal a `-1` at zero would be in a freshly made set.
        match semop_attempt(&set, &[buf(0, -2, IPC_NOWAIT)], None, 1, 1, Some(TaskId(1))) {
            Attempt::Refused(SemError::WouldBlock) => {}
            _ => panic!("a NOWAIT take it cannot satisfy must refuse"),
        }
        assert_eq!(set.waiting(0), (0, 0));
        assert_eq!(set.value(0), Some(1));
    }

    /// A blocking `-1` registers its waiter *and* changes nothing; a later
    /// raise wakes it, and the retry then applies.
    #[test]
    fn a_blocked_operation_registers_and_nothing_is_applied() {
        let set = fresh();
        let me = TaskId(7);
        match semop_attempt(&set, &[buf(0, -1, 0)], None, 1, 1, Some(me)) {
            Attempt::Blocked => {}
            _ => panic!("a `-1` at zero must block"),
        }
        assert_eq!(set.waiting(0), (1, 0));
        assert_eq!(set.value(0), Some(0));
        // The raise that a waker would make, then the retry the woken task
        // runs: the value is consumed by the second attempt.
        assert!(matches!(
            semop_attempt(&set, &[buf(0, 1, 0)], None, 2, 2, None),
            Attempt::Done
        ));
        assert!(!is_woken(me));
        wake_waiters(set.handle(), |_| {});
        assert!(is_woken(me));
        assert!(matches!(
            semop_attempt(&set, &[buf(0, -1, 0)], None, 3, 2, Some(me)),
            Attempt::Done
        ));
        assert_eq!(set.value(0), Some(0));
        unregister(me);
    }

    /// The array is all-or-nothing: a second entry that cannot proceed leaves
    /// the first entry's slot alone.
    #[test]
    fn an_array_that_cannot_proceed_changes_nothing() {
        let set = get_or_create(
            MACHINE,
            New {
                key: IPC_PRIVATE,
                nsems: 2,
                mode: 0o600,
                uid: 0,
                gid: 0,
                now: 1,
            },
            true,
            false,
        )
        .expect("a private set")
        .0;
        assert!(matches!(
            semop_attempt(
                &set,
                &[buf(0, 1, 0), buf(1, -1, IPC_NOWAIT)],
                None,
                1,
                1,
                Some(TaskId(1))
            ),
            Attempt::Refused(SemError::WouldBlock)
        ));
        assert_eq!(set.value(0), Some(0));
        assert_eq!(set.value(1), Some(0));
    }

    /// Both ends of the range refuse: a raise past `SEMVMX` and a take below
    /// zero when the caller asked not to wait.
    #[test]
    fn the_range_refuses_at_both_ends() {
        let set = fresh();
        assert!(matches!(
            semop_attempt(&set, &[buf(0, SEMVMX, 0)], None, 1, 1, None),
            Attempt::Done
        ));
        assert!(matches!(
            semop_attempt(&set, &[buf(0, 1, IPC_NOWAIT)], None, 1, 1, Some(TaskId(1))),
            Attempt::Refused(SemError::Range)
        ));
        assert!(matches!(
            set.set_value(0, SEMVMX + 1, 1),
            Err(SemError::Range)
        ));
    }

    /// `SEM_UNDO` records the *requested* delta, and applying the list moves the
    /// value back.
    #[test]
    fn an_undo_record_is_applied_to_the_set() {
        let _lock = crate::sched::test_lock::take();
        let set = fresh();
        let list = alloc::sync::Arc::new(UndoList::new());
        assert!(matches!(
            semop_attempt(&set, &[buf(0, 2, SEM_UNDO)], Some(&list), 1, 1, None),
            Attempt::Done
        ));
        assert_eq!(set.value(0), Some(2));
        assert_eq!(list.len(), 1);
        apply_undo(&list, |_| {});
        assert_eq!(set.value(0), Some(0));
        assert!(list.is_empty());
    }

    /// `working_value` is the sequential reading an operation array needs: a
    /// second entry naming the same slot sees the first's effect.
    #[test]
    fn a_second_operation_on_one_slot_sees_the_first() {
        let values = [10, 20];
        let changes = [(0usize, 11i32)];
        assert_eq!(working_value(&values, &changes, 0), 11);
        assert_eq!(working_value(&values, &changes, 1), 20);
        let changes = [(0, 11), (0, 12)];
        assert_eq!(working_value(&values, &changes, 0), 12);
    }
}
