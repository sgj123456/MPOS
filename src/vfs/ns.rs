//! Namespace identity: the number a namespace is known by, and the text
//! `/proc/<pid>/ns/<kind>` reads back as.
//!
//! A namespace is an object a task holds (see `crates/uts`'s header for why),
//! and Linux gives each *instance* a number so that userland can tell two of
//! them apart without holding either: `/proc/<pid>/ns/mnt` is a link whose
//! target reads `mnt:[4026531832]`, `lsns` groups processes by that number,
//! and a caller that opens the link gets a descriptor naming the namespace the
//! number names. Measured on a current host (7.2.9): the ten names in the
//! directory, every one of them a symlink (`lstat` mode 777), each target
//! `kind:[<n>]`, the numbers drawn from **one pool shared by every kind** (that
//! host's `net`, `uts`, `ipc`, `pid`, `user`, `mnt`, `cgroup` and `time` hold
//! 4026531833 down to 4026531832 - consecutive, in the order the namespaces
//! were made), and the *opened* descriptor reporting the **namespace's own
//! number** as its `st_ino` (4026531832 for `mnt:[4026531832]`), which is the
//! number the text carries and the reason two names of one namespace agree on
//! it. The procfs *link* keeps an inode number of its own (the procfs counter),
//! which is what `lstat` reports.
//!
//! This module is the two facts both halves need: the pool, and the text. The
//! pool is one counter because the measurement is one pool; the text is written
//! here rather than at the renderer because three places have to agree on it -
//! the link's `readlink`, the `setns` validation that parses the kind back out,
//! and the tests that pin both. The third fact - what an *opened* descriptor is
//! - is [`NsFile`], the file the walk denotes for a followed name.
//!
//! This module is the two facts both halves need: the pool, and the text. The
//! pool is one counter because the measurement is one pool; the text is written
//! here rather than at the renderer because three places have to agree on it -
//! the link's `readlink`, the `setns` validation that parses the kind back out,
//! and the tests that pin both.
//!
//! **What is not here**: the namespace *objects*. A [`Namespace`] names one of
//! the four this kernel has (the mount table, the numbers, the names and the
//! network stack) as a handle to the value itself, because `setns` joins the
//! object rather than copying it -
//! Linux's `mntns_install`/`utsns_install` point the caller at the namespace
//! the descriptor holds, which is what makes a `setns` different from an
//! `unshare`. The kinds this kernel does not implement have no entry at all in
//! `/proc/<pid>/ns` - a machine configured without them, which is what a real
//! kernel without `CONFIG_TIME_NS` answers - so nothing here has to invent a
//! number for a namespace that does not exist.

use alloc::format;

use crate::sync::spin::RefLock;
use alloc::string::String;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// How many network namespaces one machine may make. Their stacks live in
/// `net`'s registry for the rest of the boot - the registry is a named gap,
/// because a net namespace's identity is a bare number rather than a
/// refcounted object - so this is the number that keeps `unshare(CLONE_NEWNET)`
/// in a loop from growing it for ever. 64 deviceless stacks are a few
/// megabytes; a container host that needs more is a shape this kernel does
/// not serve yet, and the refusal is `ENOMEM`.
pub const NET_NAMESPACE_MAX: usize = 64;

/// A ceiling a value may only grow to, with no release of a *spent* place: the
/// network registry never frees a stack and the user-namespace count does not
/// know when a namespace dies (its object lives in a leaf crate), so both count
/// creations. [`NamespaceBudget::release`] exists for the one other shape - a
/// place reserved for a word that a later refusal emptied before it was spent.
/// A value rather than two loose statics so a host test can drive a budget it
/// owns beside the machine's one.
pub struct NamespaceBudget {
    created: AtomicUsize,
    max: AtomicUsize,
}

impl NamespaceBudget {
    pub const fn new(max: usize) -> NamespaceBudget {
        NamespaceBudget {
            created: AtomicUsize::new(0),
            max: AtomicUsize::new(max),
        }
    }

    pub fn try_create(&self) -> bool {
        let mut current = self.created.load(Ordering::Relaxed);
        loop {
            if current >= self.max.load(Ordering::Relaxed) {
                return false;
            }
            match self.created.compare_exchange_weak(
                current,
                current + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(now) => current = now,
            }
        }
    }

    pub fn created(&self) -> usize {
        self.created.load(Ordering::Relaxed)
    }

    /// Give back a place a creation reserved and did not spend.
    ///
    /// Only a caller that took a place and then met a *later* refusal may call
    /// this - the two namespace budgets here count creations and do not return
    /// a successful one. A saturating loop rather than `fetch_sub` so a release
    /// that raced a `set_max` cannot wrap the count.
    pub fn release(&self) {
        let mut current = self.created.load(Ordering::Relaxed);
        while current > 0 {
            match self.created.compare_exchange_weak(
                current,
                current - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(now) => current = now,
            }
        }
    }

    pub fn max(&self) -> usize {
        self.max.load(Ordering::Relaxed)
    }

    pub fn set_max(&self, max: usize) {
        self.max.store(max, Ordering::Relaxed);
    }
}

static NET_NAMESPACES: NamespaceBudget = NamespaceBudget::new(NET_NAMESPACE_MAX);

/// How many IPC namespaces may be **alive** at once.
///
/// Linux bounds the same set with the per-uid ucount ceiling
/// `/proc/sys/user/max_ipc_namespaces`. Measured on a current host
/// (`docs/notes/probes/probe_ipcns_limit.c`, 2026-12-13): a user namespace's
/// task held 125 239 IPC namespaces through `/proc/self/ns/ipc` descriptors,
/// then both `unshare(CLONE_NEWIPC)` and the raw `clone(CLONE_NEWIPC)` answered
/// `ENOSPC`; closing one descriptor let the next unshare through, so the count
/// is **live**, not creations.
///
/// This kernel's ceiling is 64 and machine-wide rather than per-uid - the same
/// two divergences `NET_NAMESPACE_MAX` and `USER_NAMESPACE_MAX` carry. What it
/// bounds is a store a program could otherwise pin one descriptor per
/// namespace: each namespace brings its own `MSGMNI` queues, `SEMMNI`
/// semaphore sets, `SHMMNI` segments and POSIX queue table, and 65 536
/// descriptors (`fs.file-max`) times those per-namespace capacities is far past
/// this machine's heap. A loop of `unshare` that *replaces* its namespace
/// instead of holding it stays inside the ceiling, which is the sequence Linux
/// serves; only a live set is counted.
#[cfg(not(miri))]
pub const IPC_NAMESPACE_MAX: usize = 64;
/// A small live ceiling under Miri; the ceiling test derives its counts from
/// this constant and exercises the same live-budget contract.
#[cfg(miri)]
pub const IPC_NAMESPACE_MAX: usize = 8;

/// A live-count ceiling: a place is taken when the object is made and comes
/// back when its last reference drops. The network registry's budget cannot be
/// reused for this - it counts creations, because a net stack is never freed.
struct LiveBudget {
    live: AtomicUsize,
    max: AtomicUsize,
}

impl LiveBudget {
    const fn new(max: usize) -> LiveBudget {
        LiveBudget {
            live: AtomicUsize::new(0),
            max: AtomicUsize::new(max),
        }
    }

    fn take(&self) -> bool {
        let mut live = self.live.load(Ordering::Relaxed);
        loop {
            if live >= self.max.load(Ordering::Relaxed) {
                return false;
            }
            match self.live.compare_exchange_weak(
                live,
                live + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(now) => live = now,
            }
        }
    }

    fn give(&self) {
        // Saturating, for the same reason `NamespaceBudget::release` is: a
        // release that raced a `set_max` must not wrap.
        let _ = self
            .live
            .try_update(Ordering::AcqRel, Ordering::Acquire, |live| {
                Some(live.saturating_sub(1))
            });
    }

    fn live(&self) -> usize {
        self.live.load(Ordering::Relaxed)
    }

    fn max(&self) -> usize {
        self.max.load(Ordering::Relaxed)
    }

    fn set_max(&self, max: usize) {
        self.max.store(max, Ordering::Relaxed);
    }
}

static IPC_NAMESPACES: LiveBudget = LiveBudget::new(IPC_NAMESPACE_MAX);

/// Take one IPC namespace's place, or answer the machine's refusal.
///
/// `unshare` reserves it **before any kind moves** (the rule its USER and NET
/// reservations keep), so a refusal leaves every namespace untouched; the
/// object is made later by [`IpcNs::fresh_reserved`], which cannot fail.
pub fn reserve_ipc_namespace() -> bool {
    IPC_NAMESPACES.take()
}

/// Give back an IPC place a **later** refusal in the same `unshare` word
/// emptied: the one extra caller is the mount budget, asked after IPC's.
pub fn release_ipc_namespace() {
    IPC_NAMESPACES.give();
}

/// How many mount namespaces may be **alive** at once.
///
/// Linux bounds the same set with the per-uid ucount ceiling
/// `/proc/sys/user/max_mnt_namespaces`. Measured on a current host
/// (`docs/notes/probes/probe_mntns_limit.c`, 2026-12-13): a fresh user
/// namespace pinned 125 239 mount namespaces through `/proc/self/ns/mnt`
/// descriptors, then both `unshare(CLONE_NEWNS)` and the raw
/// `clone(CLONE_NEWNS)` answered `ENOSPC`, and closing one descriptor let the
/// next unshare through - the count is **live**, not creations.
///
/// This kernel's ceiling is 64 and machine-wide rather than per uid - the same
/// two divergences `IPC_NAMESPACE_MAX`, `NET_NAMESPACE_MAX` and
/// `USER_NAMESPACE_MAX` carry. The mount table is the heaviest namespace
/// object here (a copy carries every mount and its strings), so the live set is
/// what a descriptor per namespace could multiply; the machine-wide byte budget
/// in `vfs::mount` is what bounds the mounts themselves.
pub const MNT_NAMESPACE_MAX: usize = 64;

static MNT_NAMESPACES: LiveBudget = LiveBudget::new(MNT_NAMESPACE_MAX);

/// Take one mount namespace's place; `MountTable::copy_unowned` is the only
/// caller, and it gives the place back if the mount budget refuses the copy.
pub(crate) fn reserve_mnt_namespace() -> bool {
    MNT_NAMESPACES.take()
}

/// Return a mount namespace's place: the table's last reference dropped, or a
/// copy refused by the mount budget.
pub(crate) fn release_mnt_namespace() {
    MNT_NAMESPACES.give();
}

/// How many mount namespaces are alive - the pin's window and the file's value.
pub fn mnt_namespace_count() -> usize {
    MNT_NAMESPACES.live()
}

/// `/proc/sys/user/max_mnt_namespaces`: the ceiling this machine enforces.
pub fn mnt_namespace_max() -> usize {
    MNT_NAMESPACES.max()
}

pub fn set_mnt_namespace_max(max: usize) {
    MNT_NAMESPACES.set_max(max);
}

/// How many IPC namespaces are alive - the pin's window and the file's value.
pub fn ipc_namespace_count() -> usize {
    IPC_NAMESPACES.live()
}

/// `/proc/sys/user/max_ipc_namespaces`: the ceiling this machine enforces.
pub fn ipc_namespace_max() -> usize {
    IPC_NAMESPACES.max()
}

pub fn set_ipc_namespace_max(max: usize) {
    IPC_NAMESPACES.set_max(max);
}

/// Take one network namespace's place, or answer the machine's refusal.
pub fn reserve_net_namespace() -> bool {
    NET_NAMESPACES.try_create()
}

/// Give back a NET place a **later** refusal in the same `unshare` word
/// emptied, before this caller minted anything: the one caller is IPC's
/// ceiling, which is asked after NET's.
pub fn release_net_namespace() {
    NET_NAMESPACES.release();
}

/// The machine's net-namespace count, for a diagnostic.
pub fn net_namespace_count() -> usize {
    NET_NAMESPACES.created()
}

/// `/proc/sys/user/max_net_namespaces`: the ceiling this machine enforces.
pub fn net_namespace_max() -> usize {
    NET_NAMESPACES.max()
}

pub fn set_net_namespace_max(max: usize) {
    NET_NAMESPACES.set_max(max);
}

/// How many user namespaces one machine may make.
///
/// A user namespace is a refcounted object, so its memory *would* return when
/// the last task and descriptor left it - but every `unshare(CLONE_NEWUSER)`
/// makes the next namespace from the one the caller stands in, and the new
/// object holds its parent (`UserNs::parent`). One task looping the call
/// therefore grows a chain as long as it runs: `MAX_TASKS` caps tasks, not
/// namespaces. Linux bounds the same loop with its per-uid ucount ceiling,
/// `/proc/sys/user/max_user_namespaces` (measured: with the ceiling at 2 a
/// fresh uid is served two user namespaces through either door and the third
/// is `ENOSPC`, exactly - `docs/notes/probes/probe_userns_limit.c`), so this
/// machine carries Linux's path and errno.
///
/// Two named divergences: the count is machine-wide rather than per-uid (this
/// kernel has one user, as for NET above), and it counts creations rather than
/// live namespaces (the object's lifetime is the leaf crate's, so the kernel
/// cannot see its last drop; a successful creation is never returned). The
/// default of 1024 is a bound rather than a working-set estimate - roughly a
/// quarter-megabyte of objects even if every place is spent - and root may
/// raise it through the file.
pub const USER_NAMESPACE_MAX: usize = 1024;

static USER_NAMESPACES: NamespaceBudget = NamespaceBudget::new(USER_NAMESPACE_MAX);

/// Take one user namespace's place, or answer the machine's refusal.
pub fn reserve_user_namespace() -> bool {
    USER_NAMESPACES.try_create()
}

/// Return a place reserved for a word whose later refusal left it unspent.
pub fn release_user_namespace() {
    USER_NAMESPACES.release();
}

/// The machine's user-namespace count, for a diagnostic.
pub fn user_namespace_count() -> usize {
    USER_NAMESPACES.created()
}

/// `/proc/sys/user/max_user_namespaces`: the ceiling this machine enforces.
pub fn user_namespace_max() -> usize {
    USER_NAMESPACES.max()
}

pub fn set_user_namespace_max(max: usize) {
    USER_NAMESPACES.set_max(max);
}

/// Make a user namespace: a fresh number, the parent the caller stands in, and
/// the uid that made it.
///
/// The number comes from [`mint`], **not** [`mint_pending`], and that is a
/// lifetime rule rather than a saving. A user namespace's owner is its parent,
/// which [`crate::userns::UserNs`] already holds; `Namespace::owner` answers the
/// `User` arm as the object itself. An owner-table row would therefore never be
/// read, while its strong `Arc<UserNs>` kept the parent alive - a program that
/// unshared once and exited left its whole chain to the row's references.
pub fn fresh_user_ns(
    parent: Arc<crate::userns::UserNs>,
    owner_uid: u32,
) -> Arc<crate::userns::UserNs> {
    crate::userns::UserNs::fresh(mint(), parent, owner_uid)
}

/// The kinds `/proc/<pid>/ns` names here.
///
/// Six of Linux's eight kinds - eight of its ten *names*, since PID and TIME
/// each have a `_for_children` spelling ([`Entry`]) - and the six the ladder
/// has built (§6.3). The rest are absent, which is the honest surface: a kernel
/// built without a namespace has no entry for it either
/// (`/proc/self/ns/time` is `ENOENT` on a machine whose `CONFIG_TIME_NS` is
/// off), so a reader sees a machine that has these and is told nothing it cannot
/// check.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// `CLONE_NEWCGROUP`: the root of the cgroup hierarchy a task's group
    /// path is rendered from - the one kind whose namespace has no objects
    /// and no tables, only a view of a tree that stays the machine's.
    ///
    /// Measured on a current host (7.2.11): `unshare -C` makes
    /// `/proc/self/cgroup` answer `0::/` for a task whose real group is
    /// deeper in the hierarchy, and the tree the task can then `mkdir` in
    /// and move itself through is still the same one - the writes reach the
    /// real files. A `t-ns-cgroup` holds both halves here: the render moves
    /// and the membership writes keep moving the process in the machine's
    /// tree.
    Cgroup,
    /// `CLONE_NEWNS`: what is mounted where.
    Mount,
    /// `CLONE_NEWIPC`: the four objects `ipcs` lists - POSIX message queues,
    /// and SysV's shared-memory segments, semaphore sets and message queues.
    ///
    /// The one kind whose state lives in **four** modules and in three crates
    /// (`sched`'s three SysV tables, `vfs`'s POSIX queue table): each keys its
    /// own table by this namespace's number, exactly as `net` keys its stack, so
    /// nothing here has to name any of them. Measured on a current host
    /// (`docs/notes/probes/probe_ipcns.c`, as root inside a user namespace, which is the
    /// only way an unprivileged caller may make one): the number a queue is known
    /// by **restarts at 0** in a fresh namespace, an id from the namespace left
    /// behind answers `EINVAL`, all four families move together, `/proc/sysvipc/*`
    /// follows the reader, and a `fork` stays where its parent is (§6.16).
    Ipc,
    /// `CLONE_NEWPID`: the numbers a task is known by.
    ///
    /// The one kind whose *entry* is a namespace of its own rather than a view
    /// of shared state: a task's number is a fact about the namespace it is in,
    /// so two namespaces number one task differently and neither is "the"
    /// answer.
    Pid,
    /// `CLONE_NEWUTS`: the names `uname(2)` reports.
    Uts,
    /// `CLONE_NEWNET`: the network stack a task resolves and binds through.
    ///
    /// The one kind whose handle is a *number* rather than an object here: the
    /// stacks live in `net`'s own registry, keyed by this number, because a
    /// `sched` holding an `Arc<NetNs>` would have to name `net` - and `net`
    /// already names `sched` (it wakes tasks), so that is a mutual dependency the
    /// design does not have (`ARCHITECTURE.md` §2/§3; the ratchet in
    /// `cargo xtask depgraph` counts those pairs). The number is the identity
    /// either way, and this is where the identity layer keeps it.
    Net,
    /// `CLONE_NEWTIME`: the offsets a task's monotonic clocks are read through.
    ///
    /// The one kind whose *only* way in is `unshare`: `clone(CLONE_NEWTIME)` is
    /// `EINVAL` on a real kernel (measured, §6.3), so there is no flag path
    /// through child creation and the namespace is always made by the caller
    /// that then hands it to its children.
    Time,
    /// `CLONE_NEWUSER`: the table an id is translated through at the boundary.
    ///
    /// The one kind that is a *mapping* rather than a view of shared state, and
    /// the one whose creation is itself a grant: an unprivileged caller may make
    /// one, and the moment it does it holds the full capability set *inside*
    /// (measured, §6.3). It moves its caller like `NET`, so it has no
    /// `_for_children` spelling, and the object is held by `Arc` because nothing
    /// else keys state by it.
    User,
}

impl Kind {
    /// The word the link's target starts with.
    pub const fn name(self) -> &'static str {
        match self {
            Kind::Cgroup => "cgroup",
            Kind::Mount => "mnt",
            Kind::Ipc => "ipc",
            Kind::Net => "net",
            Kind::Pid => "pid",
            Kind::Uts => "uts",
            Kind::Time => "time",
            Kind::User => "user",
        }
    }

    /// The single `CLONE_*` bit `setns` must be given for this kind, and the
    /// bit the link's own `readlink` validation accepts. Zero is not a kind:
    /// `setns(fd, 0)` means "whatever this descriptor names", which the caller
    /// answers from the descriptor rather than from a bit.
    pub const fn flag(self) -> usize {
        match self {
            Kind::Cgroup => crate::abi::CLONE_NEWCGROUP,
            Kind::Mount => crate::abi::CLONE_NEWNS,
            Kind::Ipc => crate::abi::CLONE_NEWIPC,
            Kind::Net => crate::abi::CLONE_NEWNET,
            Kind::Pid => crate::abi::CLONE_NEWPID,
            Kind::Uts => crate::abi::CLONE_NEWUTS,
            Kind::Time => crate::abi::CLONE_NEWTIME,
            Kind::User => crate::abi::CLONE_NEWUSER,
        }
    }

    /// Whether this kind has a *second* spelling in `/proc/<pid>/ns`, naming the
    /// namespace the task's **children** are created in rather than the one the
    /// task itself is in.
    ///
    /// True for exactly the two kinds whose entry is a children's slot:
    /// `unshare(CLONE_NEWPID)` and `unshare(CLONE_NEWTIME)` both replace what
    /// `nsproxy` keeps *for the next child* and leave the caller where it was,
    /// so a reader that wants to see either has to be given a name for that
    /// slot. `pid_for_children` and `time_for_children` are those names
    /// (measured: a real kernel's `/proc/self/ns` lists all ten, the two of
    /// these among them).
    pub const fn has_children_slot(self) -> bool {
        matches!(self, Kind::Pid | Kind::Time)
    }

    /// The kind a `CLONE_*` bit names, if it names one of these.
    pub fn of_flag(bit: usize) -> Option<Kind> {
        match bit {
            b if b == crate::abi::CLONE_NEWNS => Some(Kind::Mount),
            b if b == crate::abi::CLONE_NEWIPC => Some(Kind::Ipc),
            b if b == crate::abi::CLONE_NEWNET => Some(Kind::Net),
            b if b == crate::abi::CLONE_NEWPID => Some(Kind::Pid),
            b if b == crate::abi::CLONE_NEWUTS => Some(Kind::Uts),
            b if b == crate::abi::CLONE_NEWTIME => Some(Kind::Time),
            b if b == crate::abi::CLONE_NEWUSER => Some(Kind::User),
            b if b == crate::abi::CLONE_NEWCGROUP => Some(Kind::Cgroup),
            _ => None,
        }
    }

    /// The kind a link's target text names, for the reader that got it from
    /// `readlink`. A `_for_children` word names the same kind - the flag and the
    /// kind are one question, which slot is another (see [`Entry`]).
    pub fn of_name(name: &str) -> Option<Kind> {
        match name {
            "ipc" => Some(Kind::Ipc),
            "mnt" => Some(Kind::Mount),
            "net" => Some(Kind::Net),
            "pid" | "pid_for_children" => Some(Kind::Pid),
            "uts" => Some(Kind::Uts),
            "time" | "time_for_children" => Some(Kind::Time),
            "user" => Some(Kind::User),
            "cgroup" => Some(Kind::Cgroup),
            _ => None,
        }
    }

    /// Every kind, in name order.
    ///
    /// Note that this is *not* what the directory is built from: the names
    /// `/proc/<pid>/ns` lists are [`Entry`]s, because PID and TIME have two
    /// names each. This is the kinds alone, which is what the flag vocabulary
    /// and a reader that only wants "which namespaces does this machine have"
    /// are asking for.
    pub const ALL: &'static [Kind] = &[
        Kind::Cgroup,
        Kind::Ipc,
        Kind::Mount,
        Kind::Net,
        Kind::Pid,
        Kind::Time,
        Kind::User,
        Kind::Uts,
    ];
}

/// Which namespace *slot* of a task an entry of `/proc/<pid>/ns` reads.
///
/// The distinction exists because two kinds have two names each: a task has a
/// pid namespace it is *in* and a (possibly different) one its children will be
/// created in, and the same split Linux makes for time. The task's own slot is
/// the one that answers `getpid` and the one its own clocks come from; the
/// children's slot is what `unshare` and `setns` replace. Naming them apart is
/// the whole reason the directory has ten entries where it has eight kinds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    Own,
    ForChildren,
}

/// One name in `/proc/<pid>/ns`: a kind, and which of its slots the name reads.
///
/// The listing is built from these rather than from [`Kind::ALL`] because the
/// directory's names are not one per kind: `pid` and `pid_for_children` are two
/// names for one kind's two slots, and so are `time` and `time_for_children`.
/// Keeping both in the vocabulary means the reader parses a name straight to the
/// entry it names, and a `setns` against either spelling asks the same kind
/// question it always did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Entry {
    pub kind: Kind,
    pub slot: Slot,
}

impl Entry {
    /// Every name the directory lists, in name order - which is the order a real
    /// kernel lists them in, measured.
    pub const ALL: &'static [Entry] = &[
        Entry {
            kind: Kind::Cgroup,
            slot: Slot::Own,
        },
        Entry {
            kind: Kind::Ipc,
            slot: Slot::Own,
        },
        Entry {
            kind: Kind::Mount,
            slot: Slot::Own,
        },
        Entry {
            kind: Kind::Net,
            slot: Slot::Own,
        },
        Entry {
            kind: Kind::Pid,
            slot: Slot::Own,
        },
        Entry {
            kind: Kind::Pid,
            slot: Slot::ForChildren,
        },
        Entry {
            kind: Kind::Time,
            slot: Slot::Own,
        },
        Entry {
            kind: Kind::Time,
            slot: Slot::ForChildren,
        },
        Entry {
            kind: Kind::User,
            slot: Slot::Own,
        },
        Entry {
            kind: Kind::Uts,
            slot: Slot::Own,
        },
    ];

    /// The word this entry is listed and read back as.
    pub const fn name(self) -> &'static str {
        match (self.kind, self.slot) {
            (Kind::Pid, Slot::ForChildren) => "pid_for_children",
            (Kind::Time, Slot::ForChildren) => "time_for_children",
            (kind, Slot::Own) => kind.name(),
            // A kind with no children's slot has no such name, and
            // [`Entry::of_name`] cannot produce one: this arm is unreachable and
            // says so by answering the kind's own name rather than panicking in
            // a `const fn`.
            (kind, Slot::ForChildren) => kind.name(),
        }
    }

    /// The entry a directory name names, for the reader that got it from the
    /// listing or from a `readlink`.
    pub fn of_name(name: &str) -> Option<Entry> {
        let kind = Kind::of_name(name)?;
        // The `_for_children` suffix is the slot, and only a kind that has that
        // slot has the name: `mnt_for_children` is not a namespace this or any
        // other kernel has, so it stays `None` rather than resolving to MNT.
        let slot = if name.ends_with("_for_children") {
            if !kind.has_children_slot() {
                return None;
            }
            Slot::ForChildren
        } else {
            Slot::Own
        };
        Some(Entry { kind, slot })
    }
}

/// A namespace, as the object a descriptor holds and `setns` joins.
///
/// The handle is the value's own `Arc` rather than a copy of what it holds:
/// joining a namespace means *sharing* it (a mount made after a `setns` is seen
/// by everyone in that namespace, which is the point of the call), and the arms
/// are the kinds this kernel has - minus `net`, whose handle is the number its
/// stack is registered under rather than the stack itself (the `Net` arm says
/// why). A descriptor keeps the `Arc` alive, so a namespace outlives the process
/// that opened it - which is why `/proc/<pid>/ns/mnt` stays openable after that
/// process exits.
#[derive(Clone)]
pub enum Namespace {
    /// A cgroup namespace, held as the **object** the number is minted for and
    /// the view-root the task's group path renders from. The root is a place
    /// in the machine's tree rather than a namespace table, but the identity
    /// is still the namespace's own: two `unshare(CLONE_NEWCGROUP)` calls from
    /// the same group are two namespaces on Linux (measured,
    /// `docs/notes/probes/probe_cgroup_ns_identity.c`), so a number derived from
    /// the path would make them one.
    Cgroup(Arc<CgroupNs>),
    Mount(Arc<crate::vfs::mount::MountTable>),
    /// An IPC namespace, held as the **object** the four tables hang their state
    /// off; `None` is the machine's own.
    ///
    /// The object and not a number, unlike `Net`: those four tables need to know
    /// when their state may go, and a number cannot say that. The four families
    /// key their state by [`IpcNs::id`], while the `Arc` count is what says when
    /// to free it - a task that is in the namespace, or a
    /// `/proc/<pid>/ns/ipc` descriptor that names it, holds one (Linux's
    /// `ns_common` refcount).
    Ipc(Option<Arc<IpcNs>>),
    /// A network namespace, by the number `net` knows its stack by.
    Net(u64),
    Pid(Arc<crate::pidns::PidNs>),
    Uts(Arc<crate::uts::Uts>),
    /// A time namespace, as the object rather than a number: nothing else keys
    /// state by it (the offsets *are* the whole namespace), so there is no
    /// registry for a number to index and the `Arc` is the identity.
    Time(Arc<crate::timens::TimeNs>),
    /// A user namespace, as the object for the same reason TIME's is: the maps
    /// *are* the whole namespace, so there is nothing for a number to key and
    /// the `Arc` is the identity.
    User(Arc<crate::userns::UserNs>),
}

impl Namespace {
    pub fn kind(&self) -> Kind {
        match self {
            Namespace::Cgroup(_) => Kind::Cgroup,
            Namespace::Mount(_) => Kind::Mount,
            Namespace::Ipc(_) => Kind::Ipc,
            Namespace::Net(_) => Kind::Net,
            Namespace::Pid(_) => Kind::Pid,
            Namespace::Uts(_) => Kind::Uts,
            Namespace::Time(_) => Kind::Time,
            Namespace::User(_) => Kind::User,
        }
    }

    /// The number this namespace is known by, as its own object reports it.
    pub fn id(&self) -> u64 {
        match self {
            // The namespace's own number, minted once when it was made: the
            // view-root is what it *shows*, not what it is.
            Namespace::Cgroup(ns) => ns.id(),
            Namespace::Mount(table) => table.ns_id(),
            Namespace::Ipc(ns) => ns.as_ref().map_or_else(machine_ipc_id, |ns| ns.id()),
            Namespace::Net(ns_id) => *ns_id,
            Namespace::Pid(pidns) => pidns.ns_id(),
            Namespace::Uts(uts) => uts.ns_id(),
            Namespace::Time(timens) => timens.id(),
            Namespace::User(userns) => userns.id(),
        }
    }

    /// The text `/proc/<pid>/ns/<kind>` reads back as.
    pub fn link_text(&self) -> String {
        link_text(self.kind(), self.id())
    }

    /// The user namespace this namespace belongs to: the one its maker stood in
    /// when it was made.
    ///
    /// A capability question about a namespace *object* is asked of that
    /// object's owner, not of the caller's own - Linux's
    /// `ns_capable(ns->user_ns, cap)`, whose walk and measurements are
    /// [`crate::userns::Caller::capable_in`]. Measured on a current host
    /// (`docs/notes/probes/probe_ns_owner.c`): a caller inside a bare user namespace is
    /// `EPERM` joining the mount namespace it is standing in, and served joining
    /// one made inside its own.
    ///
    /// The owner is kept **here**, beside the pool that numbers the namespace,
    /// rather than on the six objects: a mount table, a pid namespace, a uts
    /// namespace, a time namespace, a stack's number and a user namespace live
    /// in five crates, and the alternative is six fields and five dependencies
    /// for one fact that is only ever read through the number. The row is
    /// reclaimed when the object dies (the weak handle in [`OWNERS`]), so the
    /// table is the live namespaces rather than every one ever made. A namespace
    /// that is not in the table was made before anybody unshared, so its owner
    /// is the machine's.
    ///
    /// The one kind that is **its own** owner is `USER`: Linux's
    /// `struct ns_common` carries `user_ns`, and a user namespace's own points
    /// at itself - `setns` into one asks the namespace itself rather than the
    /// one it was made from, which is why joining a *sibling* from inside one
    /// is `EPERM` while joining one made *inside* it is served (the walk's
    /// third clause, [`crate::userns::Caller::capable_in`]).
    pub fn owner(&self) -> Arc<crate::userns::UserNs> {
        match self {
            crate::vfs::ns::Namespace::User(ns) => Arc::clone(ns),
            _ => owner_of(self.id()),
        }
    }
}

/// The file an opened namespace descriptor is: the namespace it named, pinned.
///
/// `/proc/<pid>/ns/<kind>` is a procfs *link*, and what opening it means is the
/// object it names - Linux resolves that at the open and hands back an `nsfs`
/// inode whose private data is the namespace itself, so the descriptor names
/// that namespace for as long as it is held. That is what makes `setns(fd)` a
/// join rather than a question about where the maker stands *now*, and what
/// lets a namespace outlive the process that opened it.
///
/// This inode is the shape that was missing (measured on a current host before
/// any of it was written, `docs/notes/probes/probe_ns_fd_stat.c`, Linux 7.2.9, as root
/// and as an unprivileged caller):
///
/// | the door | Linux | this kernel, before |
/// |---|---|---|
/// | `lstat` of the name | symlink `0777`, the procfs inode's own number | the same |
/// | `stat` of the name (followed) | regular `0444`, size 0 | the link again |
/// | `fstat` of the opened descriptor | regular `0444`, `st_ino` the **namespace's own number** | the link again |
/// | `read` | `EINVAL` | `EINVAL` |
/// | `lseek` | `ESPIPE` | `ESPIPE` |
/// | `open` with `O_WRONLY`, `O_RDWR` or `O_TRUNC` | `EPERM`, root and unprivileged alike | served |
/// | `open` with `O_APPEND` | served | served |
/// | open, then `unshare(CLONE_NEWNS)`, then `setns(fd)` | back in the namespace the descriptor named | left in the copy |
///
/// The inode number is the namespace's own, which is Linux's arrangement rather
/// than a coincidence: two names of one namespace (`/proc/self/ns/mnt` and
/// `/proc/1/ns/mnt`) report the same `st_ino` there, and it is the number the
/// link's text carries. `readlink` is untouched by any of this - it answers by
/// asking the live process, which is the *link's* own question.
pub struct NsFile {
    /// Resolved when the name was opened, and held from then on.
    ns: Namespace,
}

/// `0444`: the word Linux's `nsfs` inode carries. This kernel only *reports*
/// it - procfs keeps no modes to police (`docs/uapi/` §5.2) - which is why the
/// write-ish refusal below is the inode's own rule and not the bits'.
const NS_FILE_MODE: u32 = 0o444;

/// The open flags that ask for write access to a file that has none: an access
/// mode that is not `O_RDONLY` (the low two bits: `O_WRONLY` is 1, `O_RDWR` is
/// 2) and `O_TRUNC`, which Linux's `may_open` treats as a write whatever the
/// mode word says. The numbers are POSIX's and are written here rather than
/// imported from the ABI for the reason `ramfs`'s FIFO open gives: a filesystem
/// has no business naming the syscall layer.
const WRITE_ACCESS: usize = 0o3 | 0o1000;

impl NsFile {
    /// The inode a name under `/proc/<pid>/ns` denotes once it is known.
    pub fn opened(ns: Namespace) -> Arc<dyn crate::vfs::Inode> {
        Arc::new(NsFile { ns })
    }
}

impl crate::vfs::Inode for NsFile {
    fn metadata(&self) -> crate::vfs::Metadata {
        crate::vfs::Metadata {
            ino: self.ns.id(),
            kind: crate::vfs::NodeKind::File,
            size: 0,
        }
    }

    fn mode(&self) -> u32 {
        NS_FILE_MODE
    }

    fn as_namespace(&self) -> Option<Namespace> {
        Some(self.ns.clone())
    }

    fn open_replacement(
        &self,
        flags: usize,
    ) -> crate::vfs::VfsResult<Option<Arc<dyn crate::vfs::Inode>>> {
        // A namespace is not writable through, and Linux refuses a write-ish
        // open with `EPERM` whatever the caller's standing is (measured: the
        // same answer for root and for an unprivileged caller, which is what
        // says it is not the mode bits' `EACCES`). `O_APPEND` alone asks for
        // no write and is served, also measured.
        if flags & WRITE_ACCESS != 0 {
            return Err(crate::vfs::VfsError::NotPermitted);
        }
        Ok(None)
    }

    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> crate::vfs::VfsResult<usize> {
        // A namespace is not bytes, and `EINVAL` is Linux's answer rather than
        // a zero-length read.
        Err(crate::vfs::VfsError::Invalid)
    }

    fn seekable(&self) -> bool {
        false
    }
}

/// A handle to a namespace object that says whether it is still alive.
///
/// The five kinds' objects live in five places (`vfs::mount`, this module,
/// `pidns`, `uts`, `timens`) and the two it cannot reach are leaf crates, so a
/// `Drop` hook in each object is not available to the one table that needs to
/// know. A type-erased `Weak` is: it names the same allocation the scheduler's
/// `Arc` does, and its `strong_count` answers the question without the object
/// ever naming this table.
type ObjectWeak = alloc::sync::Weak<dyn core::any::Any + Send + Sync>;

/// One row per namespace the kernel can see die: the number, whose it is, and
/// the weak handle that says when to forget the row.
///
/// `None` is a row with no object to watch - the network namespace's stack is a
/// registry row rather than an `Arc`, so it is permanent; that registry's own
/// `NET_NAMESPACE_MAX` bounds it. Everything else is swept, which makes this
/// table's size the number of *live* namespaces rather than every namespace
/// since boot.
type OwnerTable = crate::sync::spin::RefLock<
    alloc::vec::Vec<(u64, Arc<crate::userns::UserNs>, Option<ObjectWeak>)>,
>;

/// Whose each namespace is, by the number it was given.
///
/// Read by [`Namespace::owner`] and written by the mint/own pair below. The row
/// used to live for the rest of the boot: a task that looped
/// `unshare(CLONE_NEWNS)` (or IPC, PID, UTS, TIME) grew this `Vec` by one row
/// per call, and the row's strong `Arc` outlived the namespace - a heap store
/// under a panicking allocator (§8.0), which is why the row now carries the
/// weak handle that lets the next mint or lookup retire it.
static OWNERS: OwnerTable = crate::sync::spin::RefLock::new(alloc::vec::Vec::new());

/// Drop every row whose namespace object has died.
fn sweep(rows: &mut alloc::vec::Vec<(u64, Arc<crate::userns::UserNs>, Option<ObjectWeak>)>) {
    rows.retain(|(_, _, object)| object.as_ref().is_none_or(|weak| weak.strong_count() > 0));
}

/// Mint a number for a namespace made by a caller standing in `owner`, with a
/// row [`own`] is about to give the object to.
///
/// The sweep happens before the push, so a create/close loop holds the live
/// rows and not one per call. A namespace whose constructor fails between mint
/// and own would leave a row with no object; every constructor here is
/// infallible once its number exists, and the fresh functions below are the
/// only callers, which is what keeps that true by shape.
pub(crate) fn mint_pending(owner: Arc<crate::userns::UserNs>) -> u64 {
    let id = mint();
    crate::sync::irq::with(|cs| {
        let mut rows = OWNERS.borrow(cs).borrow_mut();
        sweep(&mut rows);
        rows.push((id, owner, None));
    });
    id
}

/// A number whose owner row is permanent: the network namespace's stack is a
/// registry row rather than an `Arc`, so there is no object to watch and no
/// `own` to call. [`NET_NAMESPACE_MAX`] is what bounds those rows.
pub fn mint_unowned(owner: Arc<crate::userns::UserNs>) -> u64 {
    mint_pending(owner)
}

/// Attach the live object `object` to the row `id`, so the row goes when the
/// object does.
pub(crate) fn own<T: core::any::Any + Send + Sync>(id: u64, object: &Arc<T>) {
    let concrete = Arc::clone(object);
    let erased: Arc<dyn core::any::Any + Send + Sync> = concrete;
    let weak: ObjectWeak = Arc::downgrade(&erased);
    crate::sync::irq::with(|cs| {
        let mut rows = OWNERS.borrow(cs).borrow_mut();
        sweep(&mut rows);
        if let Some(row) = rows.iter_mut().find(|(held, _, _)| *held == id) {
            row.2 = Some(weak);
        }
    });
}

/// The user namespace that owns the namespace numbered `id`.
///
/// The machine's own for one that was never registered, which is every
/// namespace that exists before the first `unshare`: those are the machine's
/// tables, and the machine's user namespace is the only owner they can have.
/// A row whose object has died is swept first, so an id from a namespace that
/// is gone answers the fallback rather than a stale owner.
pub fn owner_of(id: u64) -> Arc<crate::userns::UserNs> {
    let found = crate::sync::irq::with(|cs| {
        let mut rows = OWNERS.borrow(cs).borrow_mut();
        sweep(&mut rows);
        rows.iter()
            .find(|(held, _, _)| *held == id)
            .map(|(_, owner, _)| Arc::clone(owner))
    });
    found.unwrap_or_else(machine_user_ns)
}

/// A fresh UTS namespace owned by `owner` - the one kind whose copy is a leaf
/// crate's, so the row is attached here rather than inside `Uts::copied`.
pub fn fresh_uts(
    parent: &Arc<crate::uts::Uts>,
    owner: Arc<crate::userns::UserNs>,
) -> Arc<crate::uts::Uts> {
    let id = mint_pending(owner);
    let fresh = parent.copied(id);
    own(id, &fresh);
    fresh
}

/// A fresh pid namespace owned by `owner`, a child of `parent` - the same
/// registration [`fresh_uts`] performs, for the other leaf crate.
pub fn fresh_pid(
    parent: &Arc<crate::pidns::PidNs>,
    owner: Arc<crate::userns::UserNs>,
) -> Arc<crate::pidns::PidNs> {
    let id = mint_pending(owner);
    let fresh = crate::pidns::PidNs::child(parent, id);
    own(id, &fresh);
    fresh
}

/// A fresh, empty time namespace owned by `owner` - `unshare(CLONE_NEWTIME)`'s
/// object, registered like the two above.
pub fn fresh_time(owner: Arc<crate::userns::UserNs>) -> Arc<crate::timens::TimeNs> {
    let id = mint_pending(owner);
    let fresh = crate::timens::TimeNs::fresh(id);
    own(id, &fresh);
    fresh
}

/// The owner-row count, for the boot self-test's churn claim.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) fn owner_rows() -> usize {
    crate::sync::irq::with(|cs| OWNERS.borrow(cs).borrow().len())
}

/// Sweep dead rows, for the boot self-test: a case that has just reaped the
/// task holding the namespaces must see the table unchanged.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) fn sweep_now() {
    crate::sync::irq::with(|cs| sweep(&mut OWNERS.borrow(cs).borrow_mut()));
}

/// The link's target text: `kind:[<id>]`, which is what a real kernel's
/// `readlink` answers (measured above).
pub fn link_text(kind: Kind, id: u64) -> String {
    format!("{}:[{}]", kind.name(), id)
}

/// The machine's own network namespace, minted on first use from the same pool
/// as every other kind's.
///
/// It lives *here* rather than in `net` because two layers need it and neither
/// may name the other: `/proc/<pid>/ns/net` is `sched`'s to answer (for a task in
/// the machine's namespace, which holds no number of its own), and the stack the
/// number keys is `net`'s to keep. `sched` names `vfs` and `net` names `vfs`, so
/// the identity belongs with the pool - which is where every other namespace's
/// number is minted anyway.
static MACHINE_NET_ID: AtomicU64 = AtomicU64::new(0);

pub fn machine_net_id() -> u64 {
    let id = MACHINE_NET_ID.load(Ordering::Relaxed);
    if id != 0 {
        return id;
    }
    let fresh = mint();
    MACHINE_NET_ID.store(fresh, Ordering::Relaxed);
    fresh
}

/// One cgroup namespace: the number that is its identity, and the view-root its
/// tasks' group paths render from.
///
/// The root alone used to be this kind's whole state, with the number cached by
/// path in a global map. That made two namespaces rooted at the same group one
/// namespace - Linux mints a fresh `ns_common.inum` per `unshare`, measured with
/// `docs/notes/probes/probe_cgroup_ns_identity.c`: two unshares from one group
/// read `4026533310` and `4026533312`, and a fork reads the second - and the map
/// was pruned by nothing, so a program that made a group, moved in, unshared,
/// moved back and removed the group could add one path row per iteration for the
/// rest of the boot. The object is held by every task in the namespace and by
/// every `/proc/<pid>/ns/cgroup` descriptor (Linux's `ns_common` refcount), and
/// its owner row goes with it like the other five kinds' ([`sweep`]).
pub struct CgroupNs {
    root: Arc<str>,
    id: u64,
}

impl CgroupNs {
    /// A fresh namespace viewing `root`, owned by `owner` - the user namespace
    /// its maker stood in, which is what a `setns` into it asks for
    /// `CAP_SYS_ADMIN`.
    pub fn fresh(root: Arc<str>, owner: Arc<crate::userns::UserNs>) -> Arc<CgroupNs> {
        let id = mint_pending(owner);
        let ns = Arc::new(CgroupNs { root, id });
        own(id, &ns);
        ns
    }

    /// The view-root: what `/proc/<pid>/cgroup` renders the task's group path
    /// against.
    pub fn root(&self) -> &Arc<str> {
        &self.root
    }

    pub fn id(&self) -> u64 {
        self.id
    }
}

/// The machine's own cgroup namespace: root `/`, minted once and held here, so
/// a task that has moved nowhere and every descriptor opened for its view read
/// one number. `None` in a task's `cgroup_ns` means this namespace, exactly as
/// it does for the other kinds.
static MACHINE_CGROUP: RefLock<Option<Arc<CgroupNs>>> = RefLock::new(None);

pub fn machine_cgroup_ns() -> Arc<CgroupNs> {
    crate::sync::irq::with(|cs| {
        let mut slot = MACHINE_CGROUP.borrow(cs).borrow_mut();
        if let Some(ns) = slot.as_ref() {
            return Arc::clone(ns);
        }
        let ns = Arc::new(CgroupNs {
            root: Arc::from("/"),
            id: mint(),
        });
        *slot = Some(Arc::clone(&ns));
        ns
    })
}

/// The machine's own IPC namespace, minted on first use from the same pool.
///
/// The same shape and the same reason as [`machine_net_id`]: a task that has
/// never unshared holds no number of its own, so `/proc/<pid>/ns/ipc` and a
/// `setns` into the machine's namespace both need one, and the four tables key
/// their state by it. The machine's own is therefore a number like any other -
/// which is also what keeps the table keys unambiguous (§6.16).
static MACHINE_IPC_ID: AtomicU64 = AtomicU64::new(0);

pub fn machine_ipc_id() -> u64 {
    let id = MACHINE_IPC_ID.load(Ordering::Relaxed);
    if id != 0 {
        return id;
    }
    let fresh = mint();
    MACHINE_IPC_ID.store(fresh, Ordering::Relaxed);
    fresh
}

/// One IPC namespace, as the object the four IPC tables hang their state off.
///
/// Its `id` is the number every lookup takes; **this** is what says when the
/// state behind that number may go. A namespace is alive while a task is in it
/// or a descriptor names it - Linux's `ns_common` refcount - so the last `Arc`
/// drop is the moment to free the four tables' slot spaces. That matters
/// because the leak it closes is reachable from a program: `unshare(CLONE_NEWIPC)`
/// in a loop with one queue created each time grows the kernel without bound
/// (`MAX_TASKS` caps tasks, not namespaces), which is exactly the kind of
/// growth §8.0's panicking allocator makes fatal (§6.16).
///
/// The machine's own namespace is **not** one of these: it is `None` in
/// [`Namespace::Ipc`], numbered by [`machine_ipc_id`], and never freed.
pub struct IpcNs {
    id: u64,
}

impl IpcNs {
    /// A fresh namespace, owned by `owner` - the user namespace its maker stood
    /// in, which is what a `setns` into it asks for `CAP_SYS_ADMIN`.
    ///
    /// `None` at [`IPC_NAMESPACE_MAX`]: the caller answers `ENOSPC`, Linux's
    /// answer at its own live ceiling.
    pub fn fresh(owner: Arc<crate::userns::UserNs>) -> Option<Arc<IpcNs>> {
        if !reserve_ipc_namespace() {
            return None;
        }
        Some(Self::fresh_reserved(owner))
    }

    /// A namespace whose place was already taken by [`reserve_ipc_namespace`].
    ///
    /// `unshare` takes the place before any namespace kind moves, so the object
    /// made afterwards cannot fail; the place is released by [`Drop`].
    pub fn fresh_reserved(owner: Arc<crate::userns::UserNs>) -> Arc<IpcNs> {
        let id = mint_pending(owner);
        let ns = Arc::new(IpcNs { id });
        own(id, &ns);
        ns
    }

    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for IpcNs {
    fn drop(&mut self) {
        // The last holder is gone. Each family drops the slot space it kept for
        // this number; anything a task that *left* still holds stays alive by
        // its own `Arc` - a segment mapped into an address space, a POSIX queue
        // an open descriptor names - which is Linux's shape too: a namespace's
        // exit takes the *ids*, not the objects somebody is still using.
        crate::sched::sysv_msg::forget(Some(self.id));
        crate::sched::sysv_sem::forget(Some(self.id));
        crate::mm::sysv_shm::forget(Some(self.id));
        crate::vfs::mqueue::forget(Some(self.id));
        // And the live ceiling's place: the object is what the place was for.
        release_ipc_namespace();
    }
}

/// The machine's own time namespace, made on first use from the same pool.
///
/// The same shape as [`machine_net_id`] and for the same reason - a task in the
/// machine's namespace holds no namespace of its own, so `/proc/<pid>/ns/time`
/// and `/proc/<pid>/timens_offsets` both have to answer with the machine's - but
/// the answer is an `Arc` rather than a number, because nothing else keys state
/// by a time namespace: the offsets are the whole of it, so the object *is* the
/// identity and a registry would have nothing to hold.
///
/// It is **frozen** from the instant it exists, which is the measured rule for a
/// namespace `init` is already in: writing `/proc/self/timens_offsets` on a
/// machine that has never unshared answers `EACCES`, and the file reads two zero
/// lines (§6.3).
static MACHINE_TIME: crate::sync::spin::RefLock<Option<Arc<crate::timens::TimeNs>>> =
    crate::sync::spin::RefLock::new(None);

pub fn machine_time_ns() -> Arc<crate::timens::TimeNs> {
    crate::sync::irq::with(|cs| {
        let mut slot = MACHINE_TIME.borrow(cs).borrow_mut();
        slot.get_or_insert_with(|| crate::timens::TimeNs::machine(mint()))
            .clone()
    })
}

/// The machine's own user namespace, made on first use from the same pool.
///
/// The same shape as [`machine_time_ns`] and for the same reason - a task in the
/// machine's namespace holds no namespace of its own, so `/proc/<pid>/ns/user`
/// and the three map files all have to answer with the machine's - and the
/// answer is an `Arc` because the maps are the whole of it.
///
/// It is the **identity map** (`"0 0 4294967295"`, which is what a real kernel
/// reports here) and it is **already written**, so every id translates to itself
/// and a write to its map is `EPERM`: the machine's ids are not a namespace's to
/// rename.
static MACHINE_USER: crate::sync::spin::RefLock<Option<Arc<crate::userns::UserNs>>> =
    crate::sync::spin::RefLock::new(None);

pub fn machine_user_ns() -> Arc<crate::userns::UserNs> {
    crate::sync::irq::with(|cs| {
        let mut slot = MACHINE_USER.borrow(cs).borrow_mut();
        slot.get_or_insert_with(|| crate::userns::UserNs::machine(mint()))
            .clone()
    })
}

/// The pool every kind's numbers come from.
///
/// Linux's numbers are per-*type* inode numbers from one allocator, which is
/// why that host's are consecutive across kinds; one counter here is the same
/// arrangement, and the starting value is Linux's own (`0xf0000000` region) so
/// that a number printed by this kernel cannot be mistaken for a small file
/// inode by a reader that only eyeballs them.
static NEXT_ID: AtomicU64 = AtomicU64::new(0xf000_0000);

/// Mint the next namespace number. Called where a namespace is *made*: the
/// machine's tables at boot, a copy at `unshare`, and never at read time - an
/// identity that changed between two reads of one namespace would be no
/// identity at all.
pub fn mint() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_namespace_budget_refuses_at_its_ceiling() {
        let budget = NamespaceBudget::new(2);
        assert!(budget.try_create());
        assert!(budget.try_create());
        assert_eq!(budget.created(), 2);
        assert!(
            !budget.try_create(),
            "the third namespace is past a ceiling of two"
        );
        budget.set_max(3);
        assert!(budget.try_create(), "the ceiling is a value, not a latch");
        assert!(!budget.try_create());
    }

    /// A place taken for a word a later refusal emptied is given back: the
    /// combined `unshare(CLONE_NEWUSER|CLONE_NEWNET)` reserves the user place
    /// first and releases it when the network registry refuses, so the refusal
    /// cannot spend the machine's user-namespace allowance.
    #[test]
    fn a_released_place_is_not_charged_to_the_budget() {
        let budget = NamespaceBudget::new(1);
        assert!(budget.try_create());
        assert!(!budget.try_create(), "one place, taken");
        budget.release();
        assert_eq!(budget.created(), 0);
        assert!(budget.try_create(), "the released place is available again");
        // A release with nothing to give back is harmless rather than wrapping
        // the counter.
        budget.release();
        budget.release();
        assert_eq!(budget.created(), 0);
    }

    /// A user namespace takes a number but **no owner-table row**: its owner is
    /// its parent, which the object holds, and `Namespace::owner` answers the
    /// `User` arm as the object itself. A row would never be read, and its
    /// strong `Arc<UserNs>` would outlive every namespace a chain replaced.
    #[test]
    fn a_user_namespace_is_not_registered_with_an_owner() {
        // The IPC test below mints owner rows; the two must not interleave for
        // this delta to mean anything (`docs/notes/` §12.4a).
        let _lock = crate::sched::test_lock::take();
        let machine = machine_user_ns();
        let rows = || crate::sync::irq::with(|cs| OWNERS.borrow(cs).borrow().len());
        let before = rows();
        let child = fresh_user_ns(Arc::clone(&machine), 1000);
        let grandchild = fresh_user_ns(Arc::clone(&child), 1000);
        assert!(
            Arc::ptr_eq(&child.parent().expect("its parent"), &machine),
            "the object still names the namespace it was made from"
        );
        assert!(
            Arc::ptr_eq(&grandchild.parent().expect("its parent"), &child),
            "and a chain of them names the previous one"
        );
        drop(grandchild);
        drop(child);
        assert_eq!(rows(), before, "a user namespace took an owner-table row");
    }

    /// A namespace's owner row goes with the namespace, for all five kinds a
    /// program can make in a loop.
    ///
    /// The row is what made `unshare(CLONE_NEWNS)` (or IPC, PID, UTS, TIME) in a
    /// loop grow the kernel by one entry per call for the rest of the boot: the
    /// row kept the owner strongly and nothing ever removed it, and the
    /// namespace object's own `Arc` drop is invisible to a table that only
    /// numbers ids. It now carries a type-erased `Weak` to the object, swept
    /// before every mint and lookup - so this test creates one of each, drops
    /// them, and requires the table's size to be what it was.
    #[test]
    fn a_dead_namespace_takes_its_owner_row_with_it() {
        // The IPC test below mints rows too; the two must not interleave for
        // this delta to mean anything (`docs/notes/` §12.4a).
        let _lock = crate::sched::test_lock::take();
        let rows = || crate::sync::irq::with(|cs| OWNERS.borrow(cs).borrow().len());
        let sweep_now = || crate::sync::irq::with(|cs| sweep(&mut OWNERS.borrow(cs).borrow_mut()));
        sweep_now();
        let before = rows();
        let owner = machine_user_ns();

        let ipc = IpcNs::fresh(Arc::clone(&owner)).expect("room for an IPC namespace");
        let uts_parent = crate::uts::init(mint());
        let uts = fresh_uts(&uts_parent, Arc::clone(&owner));
        let pid_parent = crate::pidns::PidNs::root(mint());
        let pid = fresh_pid(&pid_parent, Arc::clone(&owner));
        let time = fresh_time(Arc::clone(&owner));
        let mount = crate::vfs::mount::machine_table()
            .copy(Arc::clone(&owner))
            .expect("room for a mount namespace copy");
        let ids = [ipc.id(), uts.ns_id(), pid.ns_id(), time.id(), mount.ns_id()];
        for id in ids {
            assert!(
                Arc::ptr_eq(&owner_of(id), &owner),
                "a live namespace's row names its maker"
            );
        }
        assert_eq!(rows(), before + ids.len(), "one row per live namespace");

        drop(ipc);
        drop(uts);
        drop(pid);
        drop(time);
        drop(mount);
        sweep_now();
        assert_eq!(
            rows(),
            before,
            "a dropped namespace left its owner row behind, which a loop of \
             unshare(CLONE_NEW*) would grow for the rest of the boot"
        );
    }

    /// Two cgroup namespaces from one view-root are two namespaces, not one
    /// number looked up by path.
    ///
    /// The kind used to hold only its root, with the number cached per path in
    /// a global map: two `unshare(CLONE_NEWCGROUP)` calls from one group read
    /// one id where Linux mints a fresh `ns_common.inum` per call (measured on
    /// a current host, `docs/notes/probes/probe_cgroup_ns_identity.c`: two
    /// unshares from one group read `4026533310` and `4026533312`, and a fork
    /// reads the second). The object also means the cache - and its unbounded
    /// row per distinct path a boot ever saw - is gone, while the row that
    /// records its owner is reclaimed by the same weak handle as the other
    /// five kinds'.
    #[test]
    fn two_cgroup_namespaces_from_one_group_are_two() {
        let _lock = crate::sched::test_lock::take();
        let rows = || crate::sync::irq::with(|cs| OWNERS.borrow(cs).borrow().len());
        let sweep_now = || crate::sync::irq::with(|cs| sweep(&mut OWNERS.borrow(cs).borrow_mut()));
        let machine = machine_cgroup_ns();
        assert_eq!(
            machine.id(),
            machine_cgroup_ns().id(),
            "the machine's own view is one namespace"
        );
        assert_eq!(machine.root().as_ref(), "/");
        sweep_now();
        let before = rows();
        let owner = machine_user_ns();
        let root: Arc<str> = Arc::from("/grp");
        let first = CgroupNs::fresh(Arc::clone(&root), Arc::clone(&owner));
        let second = CgroupNs::fresh(Arc::clone(&root), Arc::clone(&owner));
        assert_eq!(first.root().as_ref(), "/grp");
        assert_ne!(
            first.id(),
            second.id(),
            "two unshares from one group are two namespaces on Linux"
        );
        assert_eq!(
            Namespace::Cgroup(Arc::clone(&first)).id(),
            first.id(),
            "the descriptor's number is the object's"
        );
        assert!(
            Arc::ptr_eq(&owner_of(first.id()), &owner),
            "a live namespace's row names its maker"
        );
        // A fork holds the same object: a child that did not ask for a new
        // namespace is in this one, so the number must not move.
        let forked = Arc::clone(&first);
        assert_eq!(forked.id(), first.id());
        assert_eq!(rows(), before + 2, "one owner row per live namespace");

        drop(forked);
        drop(first);
        drop(second);
        sweep_now();
        assert_eq!(
            rows(),
            before,
            "a dropped cgroup namespace left its owner row behind"
        );
    }

    /// The text is the format a reader parses, and it is pinned against a real
    /// kernel's answer rather than against itself: measured on this host,
    /// `/proc/self/ns/mnt` reads `mnt:[4026531832]`.
    #[test]
    fn the_link_text_is_what_a_reader_parses() {
        assert_eq!(link_text(Kind::Mount, 4026531832), "mnt:[4026531832]");
        assert_eq!(link_text(Kind::Uts, 4026531838), "uts:[4026531838]");
        // And the kind is recoverable from the word, which is how `setns`
        // checks that a descriptor's kind matches the bit it was given.
        assert_eq!(Kind::of_name("mnt"), Some(Kind::Mount));
        assert_eq!(Kind::of_name("uts"), Some(Kind::Uts));
        assert_eq!(link_text(Kind::Pid, 4026531836), "pid:[4026531836]");
        assert_eq!(Kind::of_name("pid"), Some(Kind::Pid));
        assert_eq!(link_text(Kind::Net, 4026531833), "net:[4026531833]");
        assert_eq!(Kind::of_name("net"), Some(Kind::Net));
        assert_eq!(link_text(Kind::Time, 4026531834), "time:[4026531834]");
        assert_eq!(Kind::of_name("time"), Some(Kind::Time));
        // The two `_for_children` words name the same kinds as the plain ones:
        // which *slot* they read is the entry's business, not the kind's.
        assert_eq!(Kind::of_name("time_for_children"), Some(Kind::Time));
        assert_eq!(Kind::of_name("pid_for_children"), Some(Kind::Pid));
        assert_eq!(link_text(Kind::Ipc, 4026531839), "ipc:[4026531839]");
        assert_eq!(Kind::of_name("ipc"), Some(Kind::Ipc));
        // `cgroup` parses back now - the last kind to graduate, with the
        // tree it views behind it.
        assert_eq!(Kind::of_name("cgroup"), Some(Kind::Cgroup));
        assert_eq!(Kind::of_name("user"), Some(Kind::User));
    }

    /// A namespace's state lives exactly as long as the namespace does: the last
    /// `Arc` drop frees the four tables' slot spaces for its number.
    ///
    /// The counterfactual is the leak this closes, and it is reachable from a
    /// program: `unshare(CLONE_NEWIPC)` in a loop with one queue made each time
    /// grows the kernel without bound (`MAX_TASKS` caps tasks, not namespaces),
    /// which §8.0's panicking allocator turns into a dead machine (§6.16).
    #[test]
    fn the_last_reference_frees_the_ipc_tables() {
        // This test creates a POSIX queue in the machine-wide mqueue registry,
        // and the mqueue ceiling test computes its baseline from that table's
        // count: the two must not interleave (`docs/notes/` §12.4a).
        let _lock = crate::sched::test_lock::take();
        let ns = IpcNs::fresh(machine_user_ns()).expect("room for an IPC namespace");
        let id = ns.id();
        let key = Some(id);
        // One object in each of the four families, each in this namespace.
        let queue = crate::sched::sysv_msg::get_or_create(
            key,
            crate::sched::sysv_msg::New {
                key: 0,
                mode: 0o600,
                uid: 0,
                gid: 0,
                now: 1,
            },
            true,
            false,
        )
        .expect("a queue")
        .0;
        let set = crate::sched::sysv_sem::get_or_create(
            key,
            crate::sched::sysv_sem::New {
                key: 0,
                nsems: 1,
                mode: 0o600,
                uid: 0,
                gid: 0,
                now: 1,
            },
            true,
            false,
        )
        .expect("a set")
        .0;
        let segment = crate::mm::sysv_shm::get_or_create(
            key,
            crate::mm::sysv_shm::New {
                key: 0,
                size: 4096,
                mode: 0o600,
                uid: 0,
                gid: 0,
                cpid: 0,
                now: 1,
            },
            true,
            false,
        )
        .expect("a segment")
        .0;
        let name = "/mpos-ns-lifetime";
        let mq = crate::vfs::mqueue::create(key, String::from(name), 10, 8192, 0, u64::MAX)
            .expect("a POSIX queue");

        // All four are live in the namespace, and none of them is in the
        // machine's own space.
        assert!(crate::sched::sysv_msg::lookup(key, queue.id() as i64).is_some());
        assert!(crate::sched::sysv_sem::lookup(key, set.id() as i64).is_some());
        assert!(crate::mm::sysv_shm::lookup(key, segment.id() as i64).is_some());
        assert!(crate::vfs::mqueue::lookup(key, name).is_some());
        assert!(
            !crate::sched::sysv_msg::all(None)
                .iter()
                .any(|q| Arc::ptr_eq(q, &queue))
        );

        drop(ns);

        // The namespace is gone, so its state is: every table has let the space
        // go, and the numbers it had resolve to nothing.
        assert!(crate::sched::sysv_msg::all(key).is_empty());
        assert!(crate::sched::sysv_sem::all(key).is_empty());
        assert!(crate::mm::sysv_shm::all(key).is_empty());
        assert!(crate::vfs::mqueue::lookup(key, name).is_none());
        assert!(crate::sched::sysv_msg::lookup(key, queue.id() as i64).is_none());
        assert!(crate::sched::sysv_sem::lookup(key, set.id() as i64).is_none());
        assert!(crate::mm::sysv_shm::lookup(key, segment.id() as i64).is_none());

        // The objects themselves are still alive - a task that *left* the
        // namespace holds its own reference - which is why dropping the space
        // cannot free memory somebody is still using.
        assert_eq!(queue.stats().1, 0);
        assert_eq!(set.nsems(), 1);
        // The segment is *marked* destroyed rather than freed: a mapping that
        // outlived the namespace still holds it, and its frames come back when
        // that last reference goes (`Segment`'s `Drop`).
        assert!(segment.is_reapable());
        assert_eq!(mq.name(), name);
    }

    /// The IPC namespace ceiling is a **live** count: the place is taken when
    /// the object is made and comes back when its last reference drops - the
    /// shape Linux's own ucount has (measured, `probe_ipcns_limit.c`: closing
    /// one descriptor let the next unshare through).
    #[test]
    fn an_ipc_namespace_place_comes_back_with_its_object() {
        let _lock = crate::sched::test_lock::take();
        let before = ipc_namespace_count();
        let mut held = alloc::vec::Vec::new();
        while let Some(ns) = IpcNs::fresh(machine_user_ns()) {
            held.push(ns);
        }
        assert_eq!(held.len(), IPC_NAMESPACE_MAX - before);
        assert_eq!(ipc_namespace_count(), IPC_NAMESPACE_MAX);
        assert!(IpcNs::fresh(machine_user_ns()).is_none());
        // One object drops: its place is the next creation's.
        held.pop();
        assert_eq!(ipc_namespace_count(), IPC_NAMESPACE_MAX - 1);
        let again = IpcNs::fresh(machine_user_ns()).expect("the freed place is usable");
        assert_eq!(ipc_namespace_count(), IPC_NAMESPACE_MAX);
        // And every holder dropping returns the ceiling to where it started.
        drop(again);
        drop(held);
        assert_eq!(ipc_namespace_count(), before);
    }

    /// The directory's names, pinned as the *complete* list against a measured
    /// one: a real kernel lists ten (`cgroup, ipc, mnt, net, pid,
    /// pid_for_children, time, time_for_children, user, uts`) and this one lists
    /// the ten of those whose kinds are built, in the same order - and all
    /// ten are built now: `cgroup` landed with the tree it views
    /// (`src/vfs/cgroupfs.rs`), the last rung of `namespaces(7)`'s eight.
    #[test]
    fn the_directory_names_are_the_ones_a_real_kernel_lists() {
        let names: alloc::vec::Vec<&str> = Entry::ALL.iter().map(|entry| entry.name()).collect();
        assert_eq!(
            names,
            [
                "cgroup",
                "ipc",
                "mnt",
                "net",
                "pid",
                "pid_for_children",
                "time",
                "time_for_children",
                "user",
                "uts"
            ]
        );
        // Every listed name parses back to the entry that produced it, so the
        // listing and the reader cannot drift - and a `_for_children` word for a
        // kind that has no such slot is not a name at all.
        for entry in Entry::ALL {
            assert_eq!(Entry::of_name(entry.name()), Some(*entry));
        }
        assert_eq!(Entry::of_name("mnt_for_children"), None);
        assert_eq!(Entry::of_name("net_for_children"), None);
        assert_eq!(Entry::of_name("uts_for_children"), None);
        // `cgroup` is a name now: the kind landed with the tree it views.
        assert_eq!(
            Entry::of_name("cgroup"),
            Some(Entry {
                kind: Kind::Cgroup,
                slot: Slot::Own
            })
        );
    }

    /// The pool hands out a new number every time.
    #[test]
    fn the_pool_hands_out_a_new_number_every_time() {
        let a = mint();
        let b = mint();
        assert_ne!(a, b);
        assert!(b > a);
    }

    /// The opened descriptor's *shape*, walked row by row against the host
    /// measurement in [`NsFile`]'s own table: a regular file of size zero whose
    /// inode number is the namespace's, `0444`, readable as nothing (`EINVAL`),
    /// unseekable - and a write-ish open refused `EPERM` while `O_APPEND`, which
    /// asks for no write, is left to the opener.
    ///
    /// The kind is `Net` because a *number* is the whole of that namespace: the
    /// shape does not depend on which kind it is, and this is the one a host
    /// build can make without a mount table or a task table behind it.
    #[test]
    fn an_opened_namespace_descriptor_has_the_shape_a_host_measured() {
        use crate::vfs::{NodeKind, VfsError};
        let id = 4026531833;
        let file = NsFile::opened(Namespace::Net(id));

        let meta = file.metadata();
        assert_eq!(
            meta.ino, id,
            "the descriptor's inode number is the namespace's"
        );
        assert_eq!(
            meta.kind,
            NodeKind::File,
            "`stat` reports a regular file, not the link"
        );
        assert_eq!(meta.size, 0, "and no size, as Linux reports");
        assert_eq!(file.mode(), 0o444, "the word Linux's nsfs inode carries");
        assert!(!file.seekable(), "`lseek` is ESPIPE");

        let mut buf = [0u8; 4];
        assert_eq!(
            file.read_at(0, &mut buf),
            Err(VfsError::Invalid),
            "`read` is EINVAL"
        );

        // The pin: what the descriptor answers is the namespace it was made
        // with, whatever the process has done since.
        match file.as_namespace() {
            Some(Namespace::Net(held)) => assert_eq!(held, id),
            Some(other) => panic!("the descriptor names the wrong kind: {:?}", other.kind()),
            None => panic!("the descriptor must name a namespace at all"),
        }

        // The write-ish open, measured as `EPERM` for root and for an
        // unprivileged caller alike - so it is the inode's rule and not the
        // mode bits' `EACCES` - with the two controls that must *not* refuse.
        for flags in [1, 2, 0o1000, 0o1001, 0o1002, 0o4001] {
            assert_eq!(
                file.open_replacement(flags).err(),
                Some(VfsError::NotPermitted),
                "open flags {flags:#o} ask for write access and must be EPERM"
            );
        }
        // `O_APPEND` alone asks for none - and `O_NONBLOCK` with it changes
        // nothing, because a namespace descriptor never parks.
        for flags in [0, 0o4000, 0o2000, 0o6000] {
            assert!(
                matches!(file.open_replacement(flags), Ok(None)),
                "open flags {flags:#o} ask for no write and must be served"
            );
        }
    }

    /// Every kind's name and bit, in one place, so the three readers of the
    /// vocabulary cannot drift.
    #[test]
    fn the_kinds_carry_their_flag_and_their_name() {
        for kind in Kind::ALL {
            assert_eq!(Kind::of_flag(kind.flag()), Some(*kind));
            assert_eq!(Kind::of_name(kind.name()), Some(*kind));
        }
        // A bit that is a namespace and not one of these is *not* a kind: the
        // caller hears their own word back rather than a wrong namespace.
        // `CLONE_NEWCGROUP` is a kind now - the last of `namespaces(7)`'s
        // eight to be built, served with the tree it views.
        assert_eq!(
            Kind::of_flag(crate::abi::CLONE_NEWCGROUP),
            Some(Kind::Cgroup)
        );
        assert_eq!(Kind::Cgroup.flag(), crate::abi::CLONE_NEWCGROUP);
        assert_eq!(Kind::of_flag(crate::abi::CLONE_NEWUSER), Some(Kind::User));
        assert_eq!(Kind::User.flag(), crate::abi::CLONE_NEWUSER);
        assert_eq!(Kind::of_flag(0), None);
        assert_eq!(Kind::of_flag(0x1000), None);
        // `CLONE_NEWTIME` is a kind now, and its bit is the one in the signal
        // byte - which is why the value is pinned in `abi` as well.
        assert_eq!(Kind::of_flag(crate::abi::CLONE_NEWTIME), Some(Kind::Time));
        assert_eq!(Kind::Time.flag(), crate::abi::CLONE_NEWTIME);
    }
}
