//! The virtual filesystem: inodes, name edges, mounts, and path resolution.
//!
//! The seam here is the [`Inode`] trait. Everything above it - resolution, the
//! fd table, later syscalls - speaks only in `Arc<dyn Inode>`; everything below
//! it (ramfs, devfs, the tar initramfs, the ext2/ext4 driver) implements the
//! trait over its own storage. Operations a filesystem cannot support keep
//! their default bodies, which return errors, so a read-only filesystem never
//! writes a stub for `write_at`.
//!
//! Dentries - the name-to-inode edges - have no cache of their own yet. Each
//! filesystem holds its edges directly (ramfs in per-directory maps), and
//! [`mount::MountTable::resolve`] is the only walker, treating every edge as fresh.
//! A shared dcache becomes worth its complexity with the disk-backed
//! filesystems, whose directories are worth caching; the memory ones
//! are their own cache.
//!
//! [`mount::MountTable`] is instantiable rather than global so tests can build
//! isolated tables; the kernel holds one instance, exposed by [`mount_root`],
//! [`mount`] and [`resolve`].

/// The wall clock in unix seconds, the one every filesystem stamps with.
///
/// `ext2/ext4` and `ramfs` each carried this body before the read path needed
/// it; they are one fact - the RTC anchor riding the **free-running** counter,
/// the same sum `clock_gettime(CLOCK_REALTIME)` and `gettimeofday` report - so
/// it lives above them all. On the host there is no clock: a counter that
/// moves is what the tests need, and deterministic beats real.
///
/// The addend used to be the tick counter, and it is not the same clock. A tick
/// is a number an interrupt adds, so it goes missing whenever that interrupt
/// cannot be delivered - a masked window, a TCG vCPU the host did not schedule -
/// while `since_boot_nanos` is the free-running counter (`CNTPCT` on aarch64, the
/// TSC or the HPET on x86_64). Measured on the x86_64 arm (2026-12-06): `btime`
/// read `1796534959` against a `now - uptime` of `1796534971` - twelve seconds
/// of ticks the boot core never received over a 113-second sweep, and
/// `t-procstat`/`t-starttime` both red because `time(2)` and `clock_gettime`
/// answered two different clocks. Linux keeps one base for both; so does this.
#[cfg(target_os = "none")]
pub fn now_seconds() -> u64 {
    (crate::hal::boot_epoch_nanos() + crate::hal::since_boot_nanos()) / 1_000_000_000
}

#[cfg(not(target_os = "none"))]
pub fn now_seconds() -> u64 {
    use core::sync::atomic::{AtomicU32, Ordering};
    static HOST_NOW: AtomicU32 = AtomicU32::new(1_700_000_000);
    HOST_NOW.fetch_add(1, Ordering::Relaxed) as u64
}

/// The legacy POSIX AIO family (`io_setup` and friends): a context handle and a
/// completion queue. Host-compiled, because its whole body is a table and a
/// `Vec` - the operations a context submits are executed by the syscall door.
pub mod aio;
/// `/sys/fs/cgroup`: the cgroup2 control-group tree - the hierarchy a
/// process belongs to, `/proc/<pid>/cgroup`'s answer and the cgroup
/// namespace's subject. Organizational only (no controllers), measured
/// against a current host before it was built; the module's header carries
/// the probe.
pub mod cgroupfs;
pub mod devfs;
pub mod devpts;
#[cfg(target_os = "none")]
pub mod dmabuf;
pub mod epoll;
pub mod eventfd;
pub mod ext4;
pub mod fanotify;
/// `/proc/<pid>/fdinfo/<n>`: the four lines every descriptor has, rendered in
/// Linux's radixes. The per-kind lines after them are each node's own
/// (`Inode::fdinfo_lines`), because that is where the state lives.
// The tab stops in `fdinfo`'s docs are the `/proc` file's own layout - what a
// reader compares its output against - so they stay literal.
#[allow(clippy::tabs_in_doc_comments)]
pub mod fdinfo;
pub mod file;
/// The private-file page source a lazily-paged mapping and a lazily-loaded
/// program image share - see the module header for why it lives here rather
/// than beside the mappings that hold it.
///
/// Machine-compiled only, per the `no_std` split: it allocates frames and
/// walks the direct map, so the host build has none of it. On a machine,
/// [`InodeSource::page_object`] answers it for a file-backed source; the host
/// build has no such source, and the trait's own `None` is the eager fill the
/// host tests exercise.
#[cfg(target_os = "none")]
pub mod filepages;
#[cfg(target_os = "none")]
pub use filepages::FilePages;
/// The descriptor `open_tree(2)` hands out: a mount rather than a file, so
/// `move_mount` can attach it by name later.
pub mod fscontext;
pub mod inotify;
/// The `io_uring` ring: frames, Linux's header layout, and the three mmap
/// regions. Bare metal only - the ring hands out physical pages.
#[cfg(target_os = "none")]
pub mod io_uring;
/// The `io_uring` ring's layout: Linux's offsets, the params words, and the
/// entry rounding. Host-compiled because it is pure ABI, and pinned here.
pub mod io_uring_abi;
/// The filesystem layer's suite for a test build: the bootstrap ramfs, a mounted
/// tree and two tasks sharing one file, with the syscall gate's cases beside them
/// until they follow the tty-and-signals half to `mpos::syscall::kunit`
/// (`docs/NOTES.md` §15.22). Listed by the wiring layer's harness.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub mod kunit;
pub mod locks;
#[cfg(target_os = "none")]
pub mod memfd;
pub mod mount;
pub mod mountfd;
pub mod mountstat;
pub mod mqueue;
/// The namespace identities the kernel knows, and the text `/proc/<pid>/ns/<kind>`
/// reads back as. Home: `vfs`, because the mount namespace and the renderer are
/// both here, and a concept with four readers belongs where its subject lives -
/// the graph's own ratchet refused a module of its own for making a
/// `ns <-> vfs` cycle.
pub mod ns;
/// 9P client. Reached only through `drivers::virtio::fs9p`, which carries the
/// `P9Device` contract whichever bus opened the device (`NOTES.md` §13.29), and
/// mounted by the `mount -t 9p` factory in `syscall` - no core vfs module
/// constructs it.
pub mod p9;
pub mod path;
pub mod pidfd;
pub mod pipe;
/// `/proc`: the process tree, `/proc/net`'s socket table (built from
/// `crate::net`, which both machines have) and `/proc/bus/pci`.
///
/// Built on both machines since `/proc` became something the second machine
/// needs: a real init reads it (`openrc` mounts and reads it on every boot), and
/// nothing in the filesystem's own logic is x86_64's. The parts that *are*
/// machine-specific sit behind capability flags rather than an architecture
/// gate - the PCI config-space read/write pair behind `mpos_pci_config`, since a
/// machine may truthfully have no PCI bus - so a machine without one builds the
/// tree from the neutral `crate::pci` model, which is that machine's own
/// enumeration (empty on a machine with no bus), and never reaches the absent
/// method. Both machines declare the flag now: x86_64 reads through its port
/// pair or the firmware's window, aarch64 through the window its device tree
/// names.
pub mod procfs;
pub mod pty;
pub mod ramfs;
pub mod signalfd;
/// `/sys`: the device tree `udev` and every `/sys/class` reader walk. Same
/// machine arrangement as `procfs`: the class directories are shared, and the
/// machine-dependent leaves - the PCI config pair and the evdev registry
/// `/sys/class/input` enumerates - sit behind `mpos_pci_config` and
/// `mpos_input_registry`, which both machines declare.
pub mod sysfs;
pub mod tar;
pub mod termios;
pub mod timerfd;
pub mod tty;
#[cfg(target_os = "none")]
pub mod userfaultfd;
/// `userfaultfd`'s published shape (the struct layouts, the request words and
/// the validation rules), host-compiled so its tests hold it to Linux's
/// measured answers without booting anything. The half that needs frames and
/// parked tasks is [`userfaultfd`], bare-metal only - its machinery lives in
/// [`crate::sched::userfault`] because the fault path calls it.
pub mod userfaultfd_abi;
/// The console multiplexer: one serial wire, six terminals, and the switch a seat
/// manager drives between them.
///
/// Both machines since `NOTES.md` §13.16. It names no driver: what it needs from
/// the display - wake the render task, who holds the card, hand the card over - is
/// asked through `crate::console`'s `display_*` seams, which answer "nothing to do"
/// on a machine with no framebuffer. Those seven references to
/// `drivers::{video::render,drm}` were the whole of what kept it x86_64's, and with
/// them gone the second machine's `/dev/tty1`..`tty6` - which have always existed,
/// as pty-backed slaves - are terminals a login can reach over the wire.
///
/// Kept out of the host build as before (its non-driver half, the handover table,
/// is the `term` crate's `vtmode` and is host-tested there).
#[cfg(target_os = "none")]
pub mod vcmux;

/// Extended attributes: the store a memory filesystem keeps, and the name
/// vocabulary's rules. Host-tested here, wired to the syscall layer there.
pub mod xattr;

pub use file::{
    File, RawFd, close, dup2, open, open_inode, open_opt, pre_read, pre_read_mode, pre_write,
    pre_write_mode, read, write, write_quiet,
};
pub use mount::{
    fs_serving_inode_of, global, is_mount_point, mount, mount_root, pivot_root, resolve,
    resolve_at, resolve_entry_at, resolve_no_follow_at, resolve_parent_at, unmount,
};

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// An inode number. Unique within the filesystem that minted it.
pub type Ino = u64;

/// What a node is, as far as this kernel cares for now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    File,
    Dir,
    /// A character device: reads and writes go to a driver, not storage.
    CharDev,
    /// A block device: random-access storage, addressed by offset. The kernel
    /// exposes the disk and its partitions this way, which is what puts the
    /// `mount` decision in the hands of userland - mounting "the device named
    /// by this path" is a question only the node can answer.
    BlockDev,
    /// A symbolic link: a name holding another path, followed by resolution
    /// and *not* by whoever asks for the link itself. A whole userspace can be
    /// built out of these - Alpine's `/bin` is one busybox and three hundred
    /// names pointing at it.
    Symlink,
    /// A socket: a name whose "contents" are a connection endpoint, created
    /// by `bind(2)` and answered by `connect(2)`. It is a node so that the
    /// file system owns its namespace - `ls -l` shows `srw-rw-rw-`,
    /// `find -type s` finds it, and unlinking it retires the name while the
    /// listening socket behind it lives on by its descriptors, exactly as
    /// Linux behaves. Nothing reads or writes one through the file doors;
    /// opening a socket path answers `ENXIO` here and `connect` reaches the
    /// socket layer through the bind table.
    Socket,
    /// A FIFO: a *name* two processes meet at, whose bytes cross through a
    /// [`pipe::Channel`] rather than through storage. It is a node - `stat`
    /// reports `S_IFIFO`, `mknod(2)` makes it, `unlink` retires the name -
    /// but it holds no bytes of its own: `open(2)` runs Linux's rendezvous
    /// (a reader parks until a writer arrives and the reverse) and hands the
    /// opener a [`pipe::PipeEnd`], so the reads and writes behind the name
    /// are a pipe's. `docs/uapi/` §5.2 carries the whole measured contract.
    Fifo,
    /// An anonymous inode with no file-type bits at all: the family Linux's
    /// `anon_inode` mount names, whose `st_mode` is permission bits alone. It
    /// is not a character device and must not be reported as one: `S_ISCHR` is
    /// a question tools ask, and a descriptor that answers yes is then handed
    /// to a terminal or a device probe it is not.
    ///
    /// The carried word is those permission bits, because Linux's own family
    /// does not share one: `eventfd`, `timerfd`, `signalfd`, `epoll` and
    /// `inotify` answer `0600`, while a pidfd answers `0700` - all measured on
    /// a current host (`docs/notes/probes/probe_anon_fd_stat.c`). The type bits are
    /// zero in every row, which is why this is one kind and not a `CharDev`
    /// with a mode.
    Anon {
        /// The permission bits `stat` reports (the type is always zero).
        mode: u32,
    },
}

/// What a descriptor can do right now, for `poll(2)`.
///
/// `read` is "a read would not block", which includes end-of-file: a pipe whose
/// last writer has gone is readable, and reading it is what reports the end.
/// `write` is "a write would not block", which on a pipe whose last reader has
/// gone is also true - the write is what reports `EPIPE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ready {
    pub read: bool,
    pub write: bool,
}

impl Ready {
    /// Everything: the answer for a node that never blocks, which is most of
    /// them. A regular file is always readable and always writable.
    pub const ALL: Ready = Ready {
        read: true,
        write: true,
    };
    /// Nothing: a pipe with no data and a writer still attached.
    pub const NONE: Ready = Ready {
        read: false,
        write: false,
    };
}

/// How many times a node's readiness has **arrived**, per direction, since it
/// was made - the count `epoll`'s `EPOLLET` compares instead of comparing two
/// scans of the level.
///
/// Two counters rather than one because Linux's edge is **per direction**, and
/// every part of that is measured on Linux 7.3.6 rather than reasoned from the
/// code (the  probe):
///
/// * a **read** edge is the data arriving, and it fires on **every** write -
///   even one that lands beside bytes nobody has taken yet (`c.c`: `'a'`
///   unread, then `'b'` written, `epoll_wait` reports `EPOLLIN`). A condition
///   that never dips cannot be seen by comparing scans, which is the whole
///   reason a count exists;
/// * a **write** edge is the room appearing, and the two node families
///   disagree about how often it arrives: a **pipe** wakes its writers only
///   when a read begins on a pipe that was *full* (`j.c`: freeing 4096 from a
///   full pipe reports `EPOLLOUT`, the next 4096 does not, and the pipe has to
///   be refilled before a read reports again - `pipe_read`'s `was_full`), while
///   an **eventfd** wakes them on **every** read (`m.c`: a semaphore read
///   leaving the count at 2 still reports `EPOLLOUT`);
/// * and the two directions must not share a count: a socket whose peer drains
///   its send window moves the *write* side only, and `EPOLLIN|EPOLLET` must
///   not report for it (`l.c`), while data arriving moves the read side only
///   and `EPOLLOUT|EPOLLET` must not report for that (`g.c`).
///
/// [`Arrivals::UNSEEN`] is what an interest list records for an entry it has
/// never reported, so a descriptor that is already ready when it is registered
/// is reported once - `epoll(7)`'s answer to "is ADD of a ready fd an event?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrivals {
    pub read: u64,
    pub write: u64,
}

impl Arrivals {
    /// A node that does not count: the edge detector then compares scans, which
    /// is what a node whose readiness only ever appears once can afford.
    pub const NONE: Arrivals = Arrivals { read: 0, write: 0 };

    /// What an entry that has reported nothing yet holds, so the first scan
    /// sees a count that has moved for any direction that is ready now.
    pub const UNSEEN: Arrivals = Arrivals {
        read: u64::MAX,
        write: u64::MAX,
    };
}

/// The facts about a node that outlive any particular open of it.
#[derive(Clone, Copy, Debug)]
pub struct Metadata {
    pub ino: Ino,
    pub kind: NodeKind,
    /// Bytes for a file; directories report 0 rather than pretending.
    pub size: u64,
}

/// The two clocks `utimensat`/`futimens` hand a node, for a node that has
/// somewhere to put them.
///
/// Which nodes have somewhere is not a matter of taste, and it was measured
/// rather than decided (`docs/notes/probes/utimensat_host.c`, run on a Linux host):
/// a pipe, a socket, a `memfd`, `/dev/null`, a directory and a `/proc` file all
/// report a real `st_mtime` afterwards, and the only ones that refuse are the
/// *anonymous-inode* descriptors - `eventfd`, `epoll`, `timerfd`, `signalfd`
/// and `inotify` - which answer `EPERM`. A `/proc` *directory* answers `EPERM`
/// too.
///
/// So a node here either carries one of these, or answers `EPERM`. What none of
/// them may do is answer `EOPNOTSUPP`, which is the shape that put
/// `mpos: syscall 88 (fd -100) -> EOPNOTSUPP` on a desktop boot's console and
/// made `note_eopnotsupp` name a syscall number with no way to say whose
/// (§15.33): the note is printed once per *number*, so a second refusing node
/// stays silent behind the first.
pub struct Clocks {
    /// `(atime, mtime)`, both under the one lock so `utimensat`'s pair lands
    /// as one step - and `Locked` rather than a shared `Cell`, because an
    /// inode is reachable from every core.
    stamps: crate::sync::spin::Locked<(u64, u64)>,
}

impl Default for Clocks {
    fn default() -> Self {
        Clocks::new()
    }
}

impl Clocks {
    /// Both clocks start at the epoch, which is what a node that has never been
    /// named by `utimensat` reports.
    pub fn new() -> Self {
        Clocks {
            stamps: crate::sync::spin::Locked::new((0, 0)),
        }
    }

    /// Both clocks at once, which is all `utimensat` ever asks for.
    pub fn set(&self, atime: u64, mtime: u64) {
        self.stamps.with_mut(|stamps| *stamps = (atime, mtime));
    }

    pub fn atime(&self) -> u64 {
        self.stamps.with(|stamps| stamps.0)
    }

    pub fn mtime(&self) -> u64 {
        self.stamps.with(|stamps| stamps.1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VfsError {
    /// ENOENT: a named entry does not exist.
    NoEntry,
    /// ENOTDIR: a path component turned out not to be a directory.
    NotDir,
    /// EISDIR: a file operation named a directory.
    IsDir,
    /// EEXIST: an entry of that name is already there.
    Exists,
    /// ENOTEMPTY: `rmdir` named a directory that still holds something.
    NotEmpty,
    /// EBUSY: the mountpoint is already mounted.
    Busy,
    /// ESRCH: a number that names no process was written to a membership
    /// door - the cgroup tree's `cgroup.procs`, whose whole business is
    /// naming processes.
    NoProcess,
    /// EBADF: no such open file description.
    BadFd,
    /// ENODATA: the object has no data to read back - a filesystem context's
    /// `read(2)`, which Linux answers with the same `ENODATA` an extended
    /// attribute's absence does.
    NoData,
    /// The tree has no root filesystem mounted yet.
    NoRoot,
    /// EINVAL: the path is unusable, e.g. relative with no cwd yet.
    Invalid,
    /// ENOMEM: the machine could not build the buffer this needed - a `Vec`
    /// whose capacity the frame allocator refused. It is the number Linux's
    /// own loader answers when it cannot allocate an image, and it was once
    /// reported as `NoSpace`, which told a caller to free disk space that was
    /// never the problem (a 296 MB binary against a 64 MiB allocation ceiling,
    /// item 272).
    NoMemory,
    /// ENOSPC: the filesystem has no free blocks or inodes left.
    NoSpace,
    /// EFBIG: a write would push the file past the filesystem's size limit.
    FileTooBig,
    /// EPIPE: a pipe's read end is gone.
    BrokenPipe,
    /// The filesystem does not support this operation.
    Unsupported,
    /// A write to a filesystem that was mounted read-only.
    ReadOnly,
    /// ESTALE: the handle names an incarnation of an inode number that no
    /// longer exists - the number was handed back to the allocator and reused
    /// for a different file. Linux's answer for exactly this (`ESTALE`, which
    /// NFS uses for a file handle that outlived its file), and the honest one
    /// here: the alternative is describing somebody else's file, which is what
    /// a bare `(fs, ino)` handle did before items 185/186.
    Stale,
    /// EIO: the filesystem says something that cannot be true - a directory
    /// entry pointing at an inode with no links left, say. Linux's answer for
    /// damage it can see but cannot repair, and a better one than either
    /// alternative: taking the machine down over it, or freeing the inode a
    /// second time and handing its blocks to two owners.
    Corrupt,
    /// EUCLEAN: the filesystem found a state it cannot serve and did not
    /// repair - the one here is a directory entry naming an inode whose link
    /// count is already zero, which Linux's ext4 refuses with `EUCLEAN`
    /// ("Structure needs cleaning"), measured on the same state for both
    /// `newfstatat` and `unlinkat` (`docs/notes/` §3.33). Different from
    /// [`Self::Corrupt`] in what it tells the caller: `EIO` is a transfer that
    /// failed, this is the tree telling it to run `fsck`.
    Unclean,
    /// EIO: the address does not name a mapped page of the address space it
    /// was asked about - `/proc/<pid>/mem`'s answer for a page no VMA covers
    /// (measured: a read or write `EIO(5)` at a hole, at `vaddr 0`, and at the
    /// user limit, the n.c probe). Linux shares the word with a
    /// damage report, so this and [`Self::Corrupt`] both answer `EIO`; the two
    /// are kept apart because a caller reading them means two different things.
    Unmapped,
    /// EXDEV: a hard link whose two ends live on different filesystems -
    /// the one request `link(2)` refuses by design, since a name edge is
    /// the filesystem's own bookkeeping and cannot reach into another's.
    CrossDevice,
    /// A read or write that would block, on a descriptor the caller asked
    /// not to block on.
    Again,
    /// EMFILE: allocating a new descriptor would put it at or above the
    /// process's `RLIMIT_NOFILE` soft ceiling - it has used its allowance.
    TooManyDescriptors,
    /// ENFILE: the machine-wide open-file budget is full - Linux's
    /// `fs.file-max`, which this kernel enforces because its allocator stops
    /// the machine on pressure instead of the OOM killer reclaiming.
    FileTableFull,
    /// ECANCELED: an operation undone by something outside it - a timer
    /// whose clock was set underneath it, the `TFD_TIMER_CANCEL_ON_SET`
    /// case of timerfd_create(2), where the read that would have counted
    /// expirations reports the cancellation instead.
    Canceled,
    /// EACCES: the caller's identity may not do this to the node - the
    /// directory it is writing to, or the file it is opening, says so.
    Access,
    /// EPERM: the operation is refused for a reason the node's own bits
    /// cannot express. One case: removing a name from a *sticky* directory
    /// (`/tmp`, `1777`) that belongs to somebody else - which is the whole
    /// point of the bit, and the answer Linux gives.
    NotPermitted,
    /// ENXIO: the device's name answers nothing for this caller. `/dev/tty`
    /// is the one case: a controlling terminal is a property of the opening
    /// process, and a process that has acquired none cannot open the name at
    /// all - POSIX's answer, and the one a shell reads as "job control off"
    /// rather than as a terminal it does not own.
    NoDevice,
    /// ENODEV: the descriptor's access to its device has been revoked. An
    /// evdev file description on which `EVIOCREVOKE` was asked is dead to its
    /// reader - every later `read` and `ioctl` answers `ENODEV` - which is
    /// Linux's `evdev_read`/`evdev_ioctl` behaviour for a client carrying the
    /// revoke bit, and the seat mechanism that retakes a device from a
    /// compositor that no longer owns it.
    Revoked,
    /// ENOTCONN: an operation that needs a connection found none. The
    /// listening and unnamed ends of an AF_UNIX socket read through the
    /// file door answer this - Linux's `read(2)` on a socket that is not
    /// connected - rather than the `Unsupported` "this kind of file has no
    /// reads at all", which would misdescribe a socket one call before it
    /// connects.
    NotConnected,
    /// ECONNREFUSED: a **datagram** connection's peer is gone. Linux answers
    /// the first send that finds it so with `ECONNREFUSED` and forgets the
    /// connection, so the next call is [`Self::NotConnected`] (measured,
    /// `docs/notes/probes/probe_sigpipe2.c`, Linux 7.2.11). A sequenced-packet
    /// connection's dead peer is [`Self::BrokenPipe`] instead and is not
    /// forgotten; an unconnected socket is [`Self::NotConnected`] from the
    /// start.
    ConnectionRefused,
    /// EINTR: a wait this node was about to take was ended by a signal the
    /// caller can catch, and **nothing was consumed** - no byte read, no byte
    /// written, no offset moved. A node reports this rather than answering a
    /// count, because both of the counts it could otherwise pick are lies: 0
    /// on the read side means end of input, which is how this kernel's tty
    /// once mistook a timeout for a closed terminal, and a full count would
    /// claim bytes that never arrived.
    ///
    /// The measured Linux answer to a blocking terminal `read` interrupted by
    /// a catchable `SIGALRM`, `SIGWINCH` or `SIGCHLD` is `-1/EINTR` with the
    /// handler having run first, for every one of those signals - the wait is
    /// interruptible as a rule, not per signal.
    Interrupted,
}

pub type VfsResult<T> = Result<T, VfsError>;

/// The concrete type behind a node, for a caller that already knows which type
/// it is asking about.
///
/// A plain trait upcast - the [`core::any::Any`] supertrait on [`Inode`] is
/// what makes it one - followed by the caller's own `downcast_ref::<T>()`.
/// The *caller* is what names `T`, and the caller is the layer that owns `T`:
/// `syscall/linux/fs.rs` asks for the device it is about to drive, `net` for
/// its own socket family, a driver for its own device. Nothing in this module
/// names any of them.
///
/// A node that is not a `T` answers `None`, which is the same "not this kind of
/// node" the `as_*` method this replaced answered; the difference is that the
/// question is typed where it is asked rather than in the trait. That is the
/// whole of Phase 11 B1: before it, the trait carried a method per concrete
/// device and socket type, so it could not be compiled without naming every
/// driver, and a seventh device type meant editing the filesystem layer
/// (`NOTES.md` §11.1.1, V-1).
impl dyn Inode {
    pub fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

/// One node of one filesystem, in the only form the rest of the kernel sees.
///
/// Every method has a default that fails, so each filesystem overrides exactly
/// what its storage can do.
///
/// The [`core::any::Any`] supertrait is what lets a holder of `Arc<dyn Inode>`
/// reach the concrete type it knows is behind the node without this trait ever
/// naming that type - see `impl dyn Inode`'s `as_any`. It costs no impl in the
/// tree a line, because `Any` is implemented for every `'static` type already.
pub trait Inode: Send + Sync + core::any::Any {
    fn metadata(&self) -> Metadata;

    /// The node's own number, without reading storage.
    ///
    /// The default goes through [`Inode::metadata`], which is honest for every
    /// caller in task context. It exists as its own door because exactly one
    /// caller is *not* in task context: the process-exit path, where a park is
    /// the machine stopped - the picker never schedules a task whose `exited`
    /// flag is set, so `exit()` must not block, and a filesystem whose metadata
    /// read is a device transfer must answer this without one (`ext4` overrides
    /// it with the number it already holds).
    fn number(&self) -> u64 {
        self.metadata().ino
    }

    /// The named child of this directory.
    fn lookup(&self, name: &str) -> VfsResult<Arc<dyn Inode>> {
        let _ = name;
        Err(VfsError::NotDir)
    }

    /// Create a child of this directory. The kind is advisory: a filesystem
    /// that cannot represent a kind returns [`VfsError::Unsupported`].
    ///
    /// `rdev` is the device number a **char or block** node carries - the pair
    /// `mknod(2)`'s `dev` argument names once it has been decoded, and nothing
    /// at all for every other kind. Linux asks it to be there: `vfs_mknod`
    /// hands the new inode its `i_rdev`, and a filesystem that invented a
    /// device node with no number would be handing `stat` a device it cannot
    /// name (`docs/uapi/` §5.1 item 71). Passing `None` for a device kind is
    /// therefore not an option a caller has - the doors ask for the pair or do
    /// not make the node.
    fn create(
        &self,
        name: &str,
        kind: NodeKind,
        rdev: Option<(u32, u32)>,
    ) -> VfsResult<Arc<dyn Inode>> {
        let _ = (name, kind, rdev);
        Err(VfsError::Unsupported)
    }

    /// [`Self::create`] with the mode the create will carry. The default is
    /// the two calls a caller would make anyway; a filesystem that keeps
    /// metadata in one transaction overrides it so the new inode's record is
    /// stamped once instead of twice.
    fn create_with_mode(
        &self,
        name: &str,
        kind: NodeKind,
        rdev: Option<(u32, u32)>,
        mode: u32,
    ) -> VfsResult<Arc<dyn Inode>> {
        let inode = self.create(name, kind, rdev)?;
        inode.set_mode(mode);
        Ok(inode)
    }

    /// Create a file with no name, in this directory, and hand back the node
    /// it is: `O_TMPFILE`.
    ///
    /// The caller writes it whole and then links it into the tree under the
    /// name it wants - `apk` refreshes a repository index exactly this way, so
    /// a fetch cannot be seen half-written. No directory entry holds it yet,
    /// so its link count starts at zero and [`Inode::link`] is what gives it
    /// one.
    ///
    /// The default refuses, which is what a filesystem without the feature
    /// answers and what sends a caller down the named-temporary-and-rename
    /// path it keeps for exactly this. One difference from Linux is worth
    /// naming: an unnamed file that is never linked keeps its blocks here,
    /// because nothing reclaims it when the last descriptor closes.
    fn create_tmpfile(&self) -> VfsResult<Arc<dyn Inode>> {
        Err(VfsError::Unsupported)
    }

    /// [`Self::create_tmpfile`] with the mode in the same transaction.
    fn create_tmpfile_with_mode(&self, mode: u32) -> VfsResult<Arc<dyn Inode>> {
        let inode = self.create_tmpfile()?;
        inode.set_mode(mode);
        Ok(inode)
    }

    /// Drop the child called `name` from this directory. The node it named
    /// lives on while anything still names it; the last name going is what
    /// frees it.
    fn unlink(&self, name: &str) -> VfsResult<()> {
        let _ = name;
        Err(VfsError::Unsupported)
    }

    /// Drop the **empty** directory called `name`.
    ///
    /// A separate operation from [`Self::unlink`] because a directory is not
    /// just a name: it holds its own `.` and every child's `..`, so removing
    /// one is a different piece of accounting, and it is only legal when there
    /// is nothing underneath. Answering `NotEmpty` is the whole reason the
    /// kernel has a separate `rmdir` - a call that removed a directory and its
    /// contents would be a recursive delete wearing the wrong name.
    fn rmdir(&self, name: &str) -> VfsResult<()> {
        let _ = name;
        Err(VfsError::Unsupported)
    }

    /// Move the **directory** called `name` out of this directory and into
    /// `to`, under the name `to_name`. The subtree underneath travels with it,
    /// and the moved directory's `..` is rewritten to name `to`.
    ///
    /// This is `rename(2)`'s directory half, and it is its own primitive rather
    /// than a sequence of [`Self::unlink`] + [`Self::link`] + `mkdir` because a
    /// directory is the one node whose *contents* record where it lives: every
    /// child holds a `..` that must follow the move, and a filesystem that
    /// moved the name and left them naming the old parent hands the kernel a
    /// tree that does not close. Linux makes the same split
    /// (`vfs_rename` → `->rename`, with `-EXDEV` for a cross-filesystem pair).
    ///
    /// The caller has already asked everything that does not need the nodes:
    /// the directory's own name edges, both directories' permissions, the
    /// destination's emptiness and the "into its own subtree" refusal (measured,
    /// the rename_dir2.c probe). What is left for this method is
    /// the accounting only the filesystem can do.
    ///
    /// The default refuses, which is the honest answer for a node whose
    /// filesystem has no `rename` op - and it is why the syscall layer still
    /// answers `EISDIR` rather than `ENOSYS` for the ones that do not: the
    /// caller asked to rename something that *is* a directory, and "this kernel
    /// cannot" is not the same question as "you asked wrongly".
    fn rename_dir_into(&self, name: &str, to: &Arc<dyn Inode>, to_name: &str) -> VfsResult<()> {
        let _ = (name, to, to_name);
        Err(VfsError::Unsupported)
    }

    /// Move the **entry** `name` to `to_name` in `to`, without touching the
    /// node it names - a same-filesystem rename's whole content for a node
    /// that is not a directory.
    ///
    /// The default refuses, and a caller that hears the refusal falls back to
    /// its copy path. That is the honest split: a filesystem that can move a
    /// dirent should answer [`Self::same_filesystem`] and this, and one that
    /// cannot (a synthetic tree, a share) keeps the old behaviour rather than
    /// a wrong answer. The difference is not cosmetic - a copy gives the name
    /// a **new inode**: a hard link's other name keeps pointing at the body
    /// that was left behind, the owner and the mode have to be re-applied by
    /// hand, every extended attribute is lost, and a crash between the copy
    /// and the unlink leaves two bodies where Linux leaves one name moved.
    ///
    /// `replaced` is the node currently holding `to_name`, when the caller
    /// found one; the caller has already refused every kind mismatch, so it is
    /// a non-directory here (or `None`).
    fn rename_child(
        &self,
        name: &str,
        to: &Arc<dyn Inode>,
        to_name: &str,
        replaced: Option<&Arc<dyn Inode>>,
    ) -> VfsResult<()> {
        let _ = (name, to, to_name, replaced);
        Err(VfsError::Unsupported)
    }

    /// Whether this directory and `other` are two names on **one filesystem
    /// instance** - the question `rename(2)` and `link(2)` decide `EXDEV` by,
    /// and the one a rename has to ask before it may move an entry instead of
    /// copying bytes.
    ///
    /// The default answers no, which keeps every filesystem that has not
    /// thought about it on the safe side (a copy is a correct answer where an
    /// entry move across two filesystems is not even expressible).
    fn same_filesystem(&self, other: &Arc<dyn Inode>) -> bool {
        let _ = other;
        false
    }

    /// Whether `other` is known to live on a **different** filesystem
    /// instance - the question `rename(2)` answers `EXDEV` by.
    ///
    /// [`Self::same_filesystem`] cannot express it: a filesystem that has not
    /// thought about identity answers no, and "no" there means "copy, that is
    /// safe", so a pair of *known* different filesystems would silently take
    /// the copy path where Linux refuses. This door separates the two: `Some`
    /// is a measured identity (answers true only when both sides are known
    /// instances of the same volume), `None` is unknown and keeps the copy.
    ///
    /// Measured on Linux 7.3.4: `rename(2)` between two mounts answers `EXDEV`
    /// even when the node is a regular file the copy could carry, and
    /// `renameat2(..., EXCHANGE)` answers `EXDEV` too - the refusal is about
    /// the *pair* of names, not about what the copy would lose.
    fn different_filesystem(&self, other: &Arc<dyn Inode>) -> Option<bool> {
        let _ = other;
        None
    }

    /// Swap the two names this directory holds: `a` comes to name what `b`
    /// named and `b` what `a` did. `RENAME_EXCHANGE`'s whole content.
    ///
    /// Its own primitive rather than two calls to [`Self::rename_dir_into`],
    /// because the two cannot be sequenced: the second would find the name the
    /// first had just taken. Its own *method* rather than a kernel-side pair of
    /// `unlink`s for the same reason a directory rename is one - a name is a
    /// filesystem's record, and the swap is one step of its accounting.
    ///
    /// `RENAME_EXCHANGE` has a rule the other shapes do not: **both names must
    /// exist**. Measured on Linux 7.3.4
    /// (the rex.c probe), `renameat2(a, missing, EXCHANGE)` is
    /// `ENOENT` and nothing moves - where a plain rename would create the
    /// missing one. So the caller has both nodes in hand already, and the
    /// mismatch is refused before this is reached.
    fn exchange_children(&self, a: &str, b: &str) -> VfsResult<()> {
        let _ = (a, b);
        Err(VfsError::Unsupported)
    }

    /// Swap the name `a` **in this directory** with the name `b` **in `other`**.
    ///
    /// The cross-directory half of `RENAME_EXCHANGE`, and it is a separate
    /// method rather than a special case of [`Self::exchange_children`] because
    /// the two directories are two different filesystems' business: this one
    /// gives up a name and takes a foreign inode, `other` does the mirror.
    ///
    /// No parent is rewritten and no subtree follows - measured on Linux 7.3.4
    /// (the rex5.c probe), an exchanged directory keeps the
    /// `..` it had, because **both names stay where they are** and only the
    /// inode behind each changes. That is the whole difference from a rename.
    fn exchange_with(&self, a: &str, other: &Arc<dyn Inode>, b: &str) -> VfsResult<()> {
        let _ = (a, other, b);
        Err(VfsError::Unsupported)
    }

    /// Leave a **whiteout** in place of the name `a`, and give what it named
    /// the name `b` (in this same directory - `RENAME_WHITEOUT`'s shape).
    ///
    /// A whiteout is a character device with device number `0`, which is what
    /// overlayfs uses to record "this name was deleted from the lower layer".
    /// Measured on Linux 7.3.4 (the wout2.c probe): the node
    /// left behind reads `mode 0000`, `S_ISCHR`, `rdev 0`; the move itself is
    /// an ordinary rename (the target is replaced, or created if missing); a
    /// directory may be whited out and its tree travels to the new name.
    ///
    /// **Which filesystems can answer is the call's own rule, not a kernel
    /// one.** The man page says `RENAME_WHITEOUT` "requires support from the
    /// underlying filesystem", and the list is the filesystems that can store
    /// an `i_rdev` - tmpfs and ext4 among them in Linux's implementation. Both
    /// answer here: `RamDir` and `Ext4Ino` each keep the number and each has
    /// its own `whiteout_rename`. Ext4 refused it while `Inode::create` refused
    /// a device node there, and that stopped being true when `i_rdev` began to
    /// be stored (item 372) - so this comment's old reason was stale for as
    /// long as the feature it explained was missing (`docs/BUGS.md` BUG-008).
    ///
    /// The default refuses for a filesystem that cannot make the node at all.
    fn whiteout_rename(&self, a: &str, b: &str) -> VfsResult<()> {
        let _ = (a, b);
        Err(VfsError::Unsupported)
    }

    /// Whether this directory has nothing under it but `.` and `..` - the
    /// question `rename(2)` asks of a replaced target and `rmdir(2)` of its
    /// subject.
    ///
    /// Its own method because the answer is a filesystem's, not a kernel's:
    /// ramfs asks its `BTreeMap` and ext4 reads the dirent blocks, and a caller
    /// that asked `read_dir()` instead would be allocating a `Vec` of every
    /// entry to learn one bit - on a directory that may hold thousands.
    fn dir_is_empty(&self) -> VfsResult<bool> {
        Ok(self
            .read_dir()?
            .iter()
            .all(|(name, _)| name == "." || name == ".."))
    }

    /// Whether this node has a *position* at all - whether `lseek(2)` on a
    /// descriptor for it can succeed.
    ///
    /// A regular file and a directory do; a pipe, a socket and a terminal do
    /// not, and Linux answers those `ESPIPE`. That refusal is load-bearing
    /// rather than pedantic: the way a reader gives back bytes it has taken
    /// too many of is to seek backwards, so a kernel that reports a position
    /// for something that has none makes the caller believe the push-back
    /// worked and throw the bytes away. `fish`'s `read` is exactly that
    /// caller, which is why a `while read` loop over a pipe stopped after one
    /// line here.
    fn seekable(&self) -> bool {
        true
    }

    /// Read at an absolute offset. Returns how many bytes landed in `buf`;
    /// fewer than asked means end of file was reached.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        let _ = (offset, buf);
        Err(VfsError::Unsupported)
    }

    /// What a read of this node costs the machine: memory, or a device.
    ///
    /// The fact `/proc/<pid>/stat`'s `majflt` is built from. Linux counts a
    /// page the kernel had to fetch from storage as a **major** fault and one
    /// it found already in memory as a **minor** one - measured on 7.3.6, one
    /// page of one mapping moves `majflt` on its first read after an eviction
    /// and `minflt` on the re-touch that follows
    /// (`docs/notes/probes/probe-page-books.c`). This kernel's block cache is
    /// the same book at 4 KiB granularity: a block it already holds is a hit,
    /// one it has to load is a device call.
    ///
    /// So the *node* answers, because the node is what knows: a `memfd`, a
    /// DMA buffer, a System V segment and a pipe hold bytes in memory and are
    /// [`Fill::Minor`]; a filesystem inode reads blocks from its device and
    /// answers [`Fill::Major`] when the block was not resident. The default is
    /// `Minor` for the reason [`MappedObject::page_at`]'s is - a node that
    /// does not override keeps today's answer rather than inventing one.
    ///
    /// # This may read a cache
    ///
    /// A node that answers `Major` only when its cache missed has to ask the
    /// cache, which is a lock - never take it from interrupt context, and
    /// never inside the task table's borrow.
    fn fill_cost(&self, _offset: u64) -> crate::mm::vma::Fill {
        crate::mm::vma::Fill::Minor
    }

    /// Write at an absolute offset, extending as needed. Returns bytes stored.
    fn write_at(&self, offset: u64, buf: &[u8]) -> VfsResult<usize> {
        let _ = (offset, buf);
        Err(VfsError::Unsupported)
    }

    /// Resize the file to `len` bytes, the way `truncate(2)` means it: a
    /// shorter file loses its tail, a longer one gains a hole that reads as
    /// zeros, and the name keeps pointing at the same file either way.
    ///
    /// It is not a convenience. A writer that opens a name it has written
    /// before - `wget -O page.html` over yesterday's page, `rename` replacing
    /// a name that is already there - replaces the *contents*, and a writer
    /// that can only overwrite from the front leaves whatever tail was longer
    /// than the new data. The file is then corrupt in a way nothing reports:
    /// the new bytes, followed by the old ones nobody overwrote.
    fn truncate(&self, len: u64) -> VfsResult<()> {
        let _ = len;
        Err(VfsError::Unsupported)
    }

    /// The tty this node is, if it is one.
    ///
    /// A device is more than the bytes it reads and writes: `TCGETS` and
    /// `TCSETS` ask the terminal itself, and a descriptor can only say which
    /// terminal by handing back the node it points at. Everything else is not
    /// a terminal, and the termios ioctls answer `ENOTTY` for it.
    fn as_tty(&self) -> Option<&crate::vfs::tty::Tty> {
        None
    }

    /// The pty pair this node belongs to, if it is a pty master.
    ///
    /// `/dev/ptmx`'s answers are about the *pair*, not a terminal: `TIOCGPTN`
    /// names the number the slave will appear under in `/dev/pts`, and
    /// `TIOCSPTLCK` is the lock `grantpt` clears. Only a master can answer
    /// them, and the syscall layer has nothing but the inode to ask.
    fn as_pty(&self) -> Option<&crate::vfs::pty::Pty> {
        None
    }

    /// What opening this node really hands back, when the node is a door
    /// rather than a thing.
    ///
    /// `/dev/ptmx` is one name with no fixed device behind it: every open
    /// mints a *new* pty pair and returns that pair's master, the way
    /// `posix_openpt` does in one step. A shared inode cannot be "a different
    /// thing each time", so the opener is told what the name meant this time.
    /// `Ok(None)` - the default - opens the node itself; a locked pty's slave
    /// answers [`VfsError::Corrupt`] (`EIO`), which is exactly what Linux
    /// opens with.
    ///
    /// The open's own *flags* ride along because some doors need them: a FIFO's
    /// direction decides which end of its channel the open takes (a reader, a
    /// writer, or - `O_RDWR` - one description that is both), and `O_NONBLOCK`
    /// decides whether a peerless open parks or answers. A door that mints the
    /// same thing whatever it was asked for (`ptmx`) ignores the word.
    fn open_replacement(&self, flags: usize) -> VfsResult<Option<alloc::sync::Arc<dyn Inode>>> {
        let _ = flags;
        Ok(None)
    }

    /// The node's own last word on an open that has already passed the shape,
    /// the permission word and the flag refusals - Linux's `proc_reg_open`
    /// calling the file's own `proc_open`.
    ///
    /// The *place* is the point, and it is measured. `/proc/<pid>/auxv` and
    /// `/proc/<pid>/environ` grab the task's address space in their `open`
    /// (`mm_access`), which is why a zombie's is `ESRCH` - and a stranger's is
    /// `EACCES` first, from the `0400` word: a root-owned zombie opened by
    /// uid 65534 answers `EACCES`, its owner `ESRCH`
    /// (the s.c probe, Linux 7.2.14, under `sudo`). A refusal
    /// riding [`Self::open_replacement`] would run before the permission
    /// check and answer `ESRCH` where Linux answers `EACCES`.
    ///
    /// A node that has something to do here does it, rather than merely
    /// checking: the file's own open may *capture* the body it will serve, as
    /// Linux's open holds the address space it grabbed
    /// (`crate::vfs::procfs::ProcFile`).
    fn open_check(&self) -> VfsResult<()> {
        Ok(())
    }

    /// The socketpair end this node is, if it is one.
    ///
    /// A descriptor that carries a connected stream has one operation a file
    /// does not: `shutdown`, which closes one direction and leaves the other
    /// running. It is the only way a program can say "that was all I had to
    /// send" without also saying "stop reading", and the syscall layer has
    /// nothing but an `Arc<dyn Inode>` to ask with. Same shape as [`Self::as_tty`],
    /// for the same reason.
    fn as_duplex(&self) -> Option<&crate::vfs::pipe::DuplexEnd> {
        None
    }

    /// The pipe end this node is, if it is one.
    ///
    /// `splice(2)`'s contract names a pipe specifically - one of its two
    /// descriptors must be one, and a pipe forbids the explicit offsets a
    /// file takes - which is a question only the node can answer. Same
    /// shape as [`Self::as_tty`], for the same reason.
    fn as_pipe(&self) -> Option<&crate::vfs::pipe::PipeEnd> {
        None
    }

    /// The node is an eventfd, if it is one - the one place `F_SETFL`'s
    /// `O_NONBLOCK` bit has to reach an inode that blocks on read. Same shape
    /// as [`Inode::as_pipe`], for the same reason.
    fn as_eventfd(&self) -> Option<&crate::vfs::eventfd::EventFd> {
        None
    }

    /// The signal descriptor this node is, if it is one - the shape
    /// [`Inode::as_eventfd`] has, for the same reason: `/proc/<pid>/fdinfo`'s
    /// `mnt_id` line names the *filesystem* a descriptor is on, and a
    /// `signalfd` lives on `anon_inodefs` like the four kinds beside it
    /// (the rel.c probe: all five answer `mnt_id: 19`).
    fn as_signalfd(&self) -> Option<&crate::vfs::signalfd::SignalFd> {
        None
    }

    /// The POSIX message queue this node is one open descriptor for, if it is
    /// one.
    ///
    /// `mq_send` and its five siblings arrive holding a descriptor number and
    /// nothing else, and the queue behind it is reachable only through the
    /// inode - the same shape as [`Self::as_eventfd`]. A descriptor that is not
    /// a queue answers `None`, which the doors turn into the `EBADF` Linux
    /// gives when an `mq_*` call is handed a non-queue descriptor.
    fn as_mqueue(&self) -> Option<&crate::vfs::mqueue::MqueueFile> {
        None
    }

    /// The process descriptor this node is, if it is one.
    ///
    /// `pidfd_send_signal` and `waitid(P_PIDFD)` arrive holding nothing but a
    /// descriptor number, and the task behind it is reachable only through the
    /// inode - the same shape as [`Self::as_eventfd`] and [`Self::as_timerfd`].
    /// A descriptor that is not a pidfd answers `None`, which the doors turn
    /// into the `EBADF` Linux gives for a pidfd argument that is some other
    /// kind of file.
    fn as_pidfd(&self) -> Option<&crate::vfs::pidfd::PidFd> {
        None
    }

    /// The name `/proc/<pid>/fd/<n>` reports this node by, when the node has a
    /// spelling of its own that a path search could not find.
    ///
    /// Anonymous inodes have no name in any tree, so the only place Linux's
    /// `anon_inode:[pidfd]` can come from is the inode itself. [`File::display_name`]
    /// asks here after the recorded label and before searching the tree, so a
    /// descriptor that really was opened by a path still reports that path.
    fn fd_name(&self) -> Option<alloc::string::String> {
        None
    }

    /// The lines `/proc/<pid>/fdinfo/<n>` prints *after* the four every
    /// descriptor has, when this node's kind has more to say.
    ///
    /// Linux's `seq_file` for one descriptor is the generic part - `pos`,
    /// `flags`, `mnt_id`, `ino` - and then whatever the node's own `show_fdinfo`
    /// adds, which is per-kind: an `eventfd` prints its counter and whether it
    /// is the semaphore shape, a `timerfd` its clock and the arm it holds, an
    /// `epoll` one line per watched description, an `unix` stream how many
    /// descriptors are queued to be received. Measured whole on Linux 7.2.14
    /// (the pertype.c probe): each kind's block is a fixed set of
    /// lines and each line has its own radix - `eventfd-count` is hex with a
    /// 16-wide right-aligned field, `eventfd-id`/`eventfd-semaphore` decimal,
    /// `timerfd`'s `it_value`/`it_interval` decimal pairs, `signalfd`'s
    /// `sigmask` 16 hex digits.
    ///
    /// It is a hook on the *node* and not a table in procfs for the reason
    /// [`Self::fd_name`] is: the state a line reports lives on the object the
    /// descriptor opens, and the node is the only thing procfs has. The return
    /// is the text to append, each line newline-terminated, `Some("")` when the
    /// kind has nothing to add - which is different from `None` only in that
    /// `None` means "this node has no opinion", so a kind that is asked but has
    /// no extra lines says so without cost.
    fn fdinfo_lines(&self) -> Option<alloc::string::String> {
        None
    }

    /// The descriptor this node is a second name for, if it is one.
    ///
    /// `/proc/self/fd/3` and the `/dev/stdin`, `/dev/stdout` and `/dev/stderr`
    /// links that point into it are not files: opening one opens the
    /// descriptor it names, sharing its file and its position, which is the
    /// whole point - a `> /dev/stdout` has to write to wherever standard
    /// output goes, and a program listing `/dev/fd` is looking at what it has
    /// open. Resolution hands back the link's own inode, so this is how the
    /// opener is told what the name really meant.
    fn as_fd(&self) -> Option<usize> {
        None
    }

    /// The inode a magic link names when the descriptor is **another**
    /// process's.
    ///
    /// [`Inode::as_fd`] hands back a descriptor *number*, which only means
    /// something in the caller's own table - so it answers for the caller's own
    /// group and nobody else's. But `/proc/<pid>/fd/<N>` is a magic link for
    /// any caller: `stat` of it names the file that process holds, and Linux
    /// follows it there (measured, the p2.c probe, `docs/notes/`
    /// §3.22). That second answer is an inode rather than a number, and the
    /// walk follows it the same way (`crate::vfs::mount`).
    fn as_fd_inode(&self) -> Option<Arc<dyn Inode>> {
        None
    }

    /// Whether the word this node reports is the **verdict** for reading,
    /// writing and searching it, rather than the node handler's business.
    ///
    /// A filesystem that keeps its modes answers access by them ([`Self::
    /// keeps_modes`]); a node that reports one and keeps none - procfs, and
    /// sysfs before it owned its word - has to say whether the report is also
    /// the rule. Linux's procfs says yes for the nodes under `/proc/<pid>`: an
    /// `0400` `maps`/`environ` refuses another user's read with `EACCES` and
    /// an `0500` `fd` directory refuses its listing, while a `0444` `status`
    /// answers everyone (measured, the p.c probe, uid 1000 and
    /// root over a plain and a dropped child). Naming it separately keeps the
    /// refusal doors this tree already answers by name: `chmod` is `EPERM`
    /// because the node has no attributes, `chown` of `0` because it accepts
    /// and drops, and neither is a permission verdict on the word.
    fn mode_polices_access(&self) -> bool {
        false
    }

    /// Whether this node has an operation that can write it at all.
    ///
    /// Linux's `do_dentry_open` asks the *method*, not the word: a sysfs
    /// attribute kernfs has no writer for refuses `open(O_WRONLY)` with
    /// `EACCES` **for root too** (measured, the q.c probe: root's
    /// `open("/sys/kernel/uevent_seqnum", O_WRONLY)` is `EACCES`, while root's
    /// write-open of a writable attribute - `net/lo/mtu` - is a descriptor, and
    /// of a `0444` *regular* file is a descriptor too). The word is a
    /// permission; the method is what an open for writing needs.
    fn has_write_method(&self) -> bool {
        true
    }

    /// The process a node describes, when the node is one that answers *about*
    /// a process rather than being one of its files.
    ///
    /// A magic link (`/proc/<pid>/fd/<N>`, `exe`, `ns/<kind>`) is the case:
    /// Linux checks `ptrace_may_access` before it answers the link's target,
    /// which is why a dropped process's `exe` is `EACCES` to another user even
    /// though the link's own word is `0777` (measured, the probe above). The
    /// walk and the `readlink` door both ask this door.
    fn describes_task(&self) -> Option<usize> {
        None
    }

    /// The namespace this node names, if it names one.
    ///
    /// `/proc/<pid>/ns/<kind>` is a *magic* link in the same sense
    /// [`Inode::as_fd`] is: its `readlink` answers a report (`mnt:[<id>]`, which
    /// is not a path anybody can reopen) and what opening it really means is
    /// the namespace object itself, which `setns` then joins. Two inodes answer
    /// this, and they are the two sides of one split: the *link* (a
    /// `procfs` name) resolves the object by asking the live process, so a
    /// `readlink` or a fresh `open` names the namespace that process is in
    /// *now*; and the namespace-shaped file the walk hands on for a followed
    /// name (`crate::vfs::ns::NsFile`) answers with the object it pinned when
    /// it was resolved, so a descriptor keeps naming the namespace it was
    /// opened in. That split is Linux's own, measured (`docs/notes/probes/probe_ns_fd_stat.c`).
    fn as_namespace(&self) -> Option<crate::vfs::ns::Namespace> {
        None
    }

    /// The epoll instance this node is, if it is one.
    ///
    /// `epoll_ctl` and `epoll_wait` arrive holding nothing but a descriptor
    /// number, and the only way from a number to the interest list it names
    /// is through the inode it opens - which is the same shape as
    /// [`Self::as_tty`], for the same reason: the syscall layer must be able
    /// to ask the node what it really is, without knowing which filesystem
    /// or registry minted it.
    fn as_epoll(&self) -> Option<&crate::vfs::epoll::Epoll> {
        None
    }

    /// The timer this node is, if it is one.
    ///
    /// `timerfd_settime` and `timerfd_gettime` are the timerfd(2) pair the
    /// same way `epoll_ctl` is the epoll one: a descriptor number is all they
    /// hold, and the timer behind the number is reachable only through the
    /// inode. See [`Self::as_epoll`].
    fn as_timerfd(&self) -> Option<&crate::vfs::timerfd::TimerFd> {
        None
    }

    /// The inotify descriptor this node is, if it is one.
    ///
    /// `inotify_add_watch` and `inotify_rm_watch` hold nothing but a
    /// descriptor number, and the queue behind it is reachable only here -
    /// the same shape as [`Self::as_timerfd`].
    fn as_inotify(&self) -> Option<&crate::vfs::inotify::InotifyInstance> {
        None
    }

    /// The fanotify group this node is, if it is one.
    ///
    /// `fanotify_mark(2)` arrives with a descriptor number and asks that
    /// group to take a mark; `as_fanotify` is how the syscall layer turns the
    /// number back into the queue and the mark table behind it, the same shape
    /// as [`Self::as_inotify`].
    fn as_fanotify(&self) -> Option<&crate::vfs::fanotify::FanotifyGroup> {
        None
    }

    /// The block device this node stands for, if it is one.
    ///
    /// `mount(2)` is told "mount this device on that directory" and receives
    /// the device as a *path*. Only the node can turn that into storage, which
    /// is what hands the mount decision - which filesystems exist, and what is
    /// mounted where - to userland rather than keeping it in the kernel's boot
    /// code.
    fn as_block(&self) -> Option<alloc::sync::Arc<dyn crate::blk::BlockDev>> {
        None
    }

    /// The network-stack handle this node carries, if it is a socket.
    ///
    /// Sockets have no filesystem storage behind them - they are anonymous
    /// channels that happen to use descriptors - so they do not fit any of
    /// the methods above. What they need is a way for the syscall layer,
    /// holding nothing but an `Arc<dyn Inode>`, to ask: is this a socket, and
    /// if so, which one? Zero is "not a socket"; the socket registry in
    /// `net` numbers its entries from one.
    fn socket_handle(&self) -> usize {
        0
    }

    /// The physical frame `mmap` should map for page `index` of this node,
    /// if the node owns memory it can share rather than copy.
    ///
    /// The kernel's file mappings are read-in copies - right for every file
    /// a program merely reads, and wrong for the one thing that must not be
    /// a copy: a framebuffer, where a program drawing into its mapping is
    /// drawing *on the screen*. A node that owns shareable pages answers
    /// with their physical address and the mapping becomes those very
    /// frames; the rest answer `None` and get the copy the contract always
    /// promised. The node's own protection against those frames being
    /// recycled - the pin, for the GPU's DMA - is the node's business,
    /// which is why this is a method and not a type.
    fn mmap_frame(&self, _index: u64) -> Option<usize> {
        None
    }

    /// [`Self::mmap_frame`] with the "there is no such page" answer split out,
    /// which is the difference between the process's `SIGSEGV` and Linux's
    /// `SIGBUS`/`BUS_ADRERR`.
    ///
    /// A frame-backed node can know its own length, and one that does must
    /// answer [`crate::mm::vma::PageFetch::BeyondEnd`] for a page lying wholly
    /// past it: a program that walks a mapping's tail then dies, where the
    /// default would let the fault path's `None` reach it as zeros or a
    /// `SIGSEGV`. Measured on Linux 7.3.6 (`p.c`/`q.c`): a shared *and* a
    /// private mapping of a `memfd` raise `SIGBUS`/`BUS_ADRERR` on a read and
    /// on a write past its length, and the fault does not grow the object.
    ///
    /// The default forwards to [`Self::mmap_frame`], so a node that does not
    /// answer keeps today's behaviour - the refusal is opt-in per kind, the
    /// way `MappedObject::page_at` already splits it for the file-backed
    /// kinds.
    fn mmap_page_at(&self, index: u64) -> crate::mm::vma::PageFetch {
        match self.mmap_frame(index) {
            // A node that owns frames holds them in memory: no device read, so
            // a fault of one is minor (`docs/BUGS.md` BUG-005).
            Some(frame) => crate::mm::vma::PageFetch::Frame {
                frame,
                fill: crate::mm::vma::Fill::Minor,
            },
            None => crate::mm::vma::PageFetch::Absent,
        }
    }

    /// Whether [`Self::mmap_frame`] is this node's real answer rather than the
    /// default "no".
    ///
    /// `mmap` asks *before* it maps a single page, and that is what makes such
    /// a mapping lazy: a range of a node that answers here is recorded as a
    /// frame-backed VMA and populated a page at a time from [`Self::mmap_frame`]
    /// as the program touches it - the same aliasing the eager loop used to
    /// give, with the pages arriving on the fault that needs them rather than
    /// all of them up front. A node that does not override this gets the
    /// read-in copy, which is what every ordinary file wants.
    fn frame_backed(&self) -> bool {
        false
    }

    /// Whether this node's bytes are *storage* - something a mapping can be
    /// filled from, the question Linux's `mmap` puts to the file as
    /// `f_op->mmap`.
    ///
    /// It is not the same question as [`Self::frame_backed`], which asks
    /// whether the node has frames to *alias*; a regular file has no frames of
    /// its own and is still mappable - its pages are read in on the faults that
    /// need them. What is left over after both questions is the set Linux
    /// answers `ENODEV`: a directory, a FIFO, a socket, a character device with
    /// no mmap operation, and the generated files of `procfs`/`sysfs`, whose
    /// bytes are produced per read rather than stored. Measured on Linux 7.2.14
    /// (the p.c/q.c/r.c probes): every one of those is `-1 ENODEV`,
    /// while `/etc/hostname` maps and reads `a` from its first byte.
    ///
    /// The default is **false**, and that direction is the whole point. A node
    /// that forgets to say "my bytes are storage" is refused with the number
    /// Linux gives for a node that has none; a default of true would let it
    /// accept a mapping its faults cannot serve, and the failure is not an
    /// errno at the `mmap` - it is a SIGSEGV on the first touch of the page,
    /// which is how `mkfontscale` died in the guest (it maps every entry of the
    /// directory it is asked to scan, and a directory's `read_at` answers
    /// `EISDIR`): the page is inside a mapping, and nothing brought it in.
    fn mappable(&self) -> bool {
        false
    }

    /// Keep this inode's number and blocks allocated while a mapping of it is
    /// alive, which is Linux's orphan list seen from the mapping's side.
    ///
    /// The pairing is [`Self::hold_number`] / [`Self::release_number`], and the
    /// object that keeps them equal is the mapping itself: `FilePages` calls
    /// this when it is built and the counterpart when it is dropped, and
    /// because a `fork` clones the *projection* and not the object, one
    /// mapping shared by five processes still pins once and unpins once.
    ///
    /// What it buys is the second half of `mmap`'s promise. A private mapping
    /// is filled a page at a time, so it may ask its file for a page long
    /// after `mmap` returned - and if the file was unlinked in the meantime
    /// and its number handed to somebody else, that request must still be
    /// answered from *the bytes that were mapped*, not refused and not
    /// answered about the new tenant. Measured: a page never touched before
    /// its file was unlinked and its number recycled faults with `SIGSEGV` on
    /// this kernel and reads its original byte on Linux
    /// (`docs/notes/06-process-management.md`, §6.200).
    ///
    /// Default: nothing to hold. Every node whose bytes this kernel reads by
    /// number already keeps them (a `memfd`, a tmpfs file, a device buffer),
    /// so the filesystem that recycles numbers is the one that overrides this.
    fn hold_number(&self) {}

    /// Release the claim [`Self::hold_number`] took. Called once per pin, from
    /// the mapping's `Drop`.
    ///
    /// # This must not block
    ///
    /// It runs in `Drop`, and one of the paths that drops a mapping is a
    /// process exit, inside the task table's critical section - where a park
    /// is the machine stopped (`schedule` asserts no closure is live when a
    /// switch is asked for, §6.181). So an implementation may only do memory
    /// work here: record that the number is free, and let the next operation
    /// that runs in task context do the I/O.
    fn release_number(&self) {}

    /// Whether a mapping of this node is **anonymous memory** rather than
    /// bytes read out of it - the one character device whose `mmap` Linux
    /// serves, `/dev/zero`.
    ///
    /// This is a third question, beside [`Self::frame_backed`] (does the node
    /// have frames to alias?) and [`Self::mappable`] (are its bytes storage?).
    /// `/dev/zero` answers *neither*: it has no frames, and it has no storage
    /// either - `read_at` invents zeros. What it hands a mapping is the same
    /// thing an `MAP_ANONYMOUS` request gets, which is why it is not served by
    /// the copy arms and not by `ENODEV` either.
    ///
    /// Measured on Linux 7.2.14 (the w.c/v.c/mat.c/n.c probes), and
    /// the measurements are what force the shape rather than a "device that
    /// maps" abstraction: two `MAP_SHARED` mappings of `/dev/zero` are *not*
    /// aliased (`a[0] = 0xabc` leaves `b[0] = 0`), a `MAP_PRIVATE` one is
    /// independent of both, a page-aligned offset a thousand pages past any
    /// file size is accepted, a 1 GiB length is accepted, and `smaps` calls a
    /// private `/dev/zero` page `Anonymous: 4 kB`. Fresh private memory is the
    /// only thing all five agree on. `/dev/null`, `/dev/full`, `/dev/random`
    /// and `/dev/urandom` are `ENODEV` under both flags (the same probe), so
    /// the default stays **false** and the device answers for itself.
    ///
    /// The default is false for the same reason [`Self::mappable`]'s is: a node
    /// that accepts a mapping it cannot serve fails on the first touch with a
    /// `SIGSEGV` rather than an errno at the call.
    fn maps_as_anonymous(&self) -> bool {
        false
    }

    /// Whether this node's pages are shmem-backed, for the resident-set split
    /// `/proc/<pid>/status` prints.
    ///
    /// Not gated with the `memfd` module, unlike [`Self::as_memfd`]: the one
    /// reader is `MappedInode`'s `MappedObject` impl below, which is compiled
    /// for the host, and a default on a trait method is an answer just as much
    /// as an override is. The default is the honest "not shmem" for every node
    /// except a memfd; a `MappedInode` wrapping one delegates here, so a
    /// `MAP_SHARED | MAP_ANONYMOUS` mapping is counted in `RssShmem` without
    /// a name or a downcast deciding it.
    fn is_shmem(&self) -> bool {
        false
    }

    /// Check a mapping request against the object's own regions before any
    /// frame is handed out. A frame-backed node with more than one region - an
    /// `io_uring` ring's SQ/CQ/SQE areas - answers which offsets it serves and
    /// how much of each; the default accepts every request, which is the
    /// single-region objects' answer (`memfd`, a dma-buf, the framebuffer).
    fn mmap_validate(&self, _offset: u64, _len: u64) -> VfsResult<()> {
        Ok(())
    }

    /// The `memfd` this node is, if it is one - how `fcntl`'s sealing
    /// (`F_ADD_SEALS`/`F_GET_SEALS`) reaches the seal state of an anonymous
    /// shared buffer. Gated with the `memfd` module, which the host has no
    /// page allocator to build.
    #[cfg(target_os = "none")]
    fn as_memfd(&self) -> Option<&crate::vfs::memfd::Memfd> {
        None
    }

    /// The dma-buf this node is, if it is one - how the DRM card's PRIME
    /// import recognizes a descriptor that names shareable pages (and hands
    /// the geometry and the pages back to build a GEM handle from), and how
    /// the dma-buf ioctls reach a buffer without knowing who exported it.
    /// Same shape as [`Self::as_memfd`], for the same reason. Gated with
    /// the `dmabuf` module.
    #[cfg(target_os = "none")]
    fn as_dmabuf(&self) -> Option<&crate::vfs::dmabuf::DmaBuf> {
        None
    }

    /// The descriptor behind a `userfaultfd`, the same shape as
    /// [`Self::as_io_uring`]: the `UFFDIO_*` requests drive the object, and
    /// the fault path finds the registered ranges through
    /// [`crate::sched::userfault`].
    #[cfg(target_os = "none")]
    fn as_userfaultfd(&self) -> Option<&crate::vfs::userfaultfd::UserfaultFd> {
        None
    }

    /// The ring behind an `io_uring` descriptor, the same shape as
    /// [`Self::as_dmabuf`]: `io_uring_enter`/`register` need the object, not a
    /// generic file.
    #[cfg(target_os = "none")]
    fn as_io_uring(&self) -> Option<&crate::vfs::io_uring::IoUring> {
        None
    }

    /// The mount behind an `open_tree` descriptor, if it is one. `move_mount`
    /// consumes these; its empty-path source is the descriptor's subject, and
    /// a descriptor that is not one answers `EINVAL` there.
    #[cfg(target_os = "none")]
    fn as_mount_fd(&self) -> Option<&crate::vfs::mountfd::MountFd> {
        None
    }

    /// Whether a description of this node refuses `read(2)` with `EBADF`
    /// *before* the kind is consulted, because the node is not a byte stream at
    /// all.
    ///
    /// A mount descriptor is the case this exists for: its `fstat` reports the
    /// root directory (Linux does the same), so the directory rule would answer
    /// `EISDIR` - but Linux's answer to reading *that descriptor* is `EBADF`
    /// (measured: `read(2)` on a `fsmount`/`open_tree` descriptor). The
    /// difference is what the object is: not a directory someone is reading,
    /// but a descriptor with no file behind it.
    fn refuses_file_io(&self) -> bool {
        false
    }

    /// The filesystem context behind an `fsopen` descriptor, if it is one.
    /// `fsconfig` and `fsmount` speak to these; a descriptor that is not one
    /// answers `EBADF` there, which is Linux's answer for a context command
    /// sent to a mount descriptor.
    #[cfg(target_os = "none")]
    fn as_fs_context(&self) -> Option<&crate::vfs::fscontext::FsContext> {
        None
    }

    /// The character stream this node wraps, if it is one - how a device
    /// family's ioctls reach the device without the dispatcher knowing which
    /// device implements them: the `'P'`-typed OSS requests on `/dev/dsp`
    /// ask the *stream* for its rate and format, and the stream is the one
    /// that knows.
    fn as_chardev(&self) -> Option<&dyn devfs::CharDevice> {
        None
    }

    /// The AF_UNIX socket this node is, if it is one - the same question
    /// [`Self::socket_handle`] puts to the network registry, answered with
    /// this module's own slot number. The unix syscalls hold nothing but a
    /// descriptor; the listener's queue and the bind record live behind this
    /// id in `net::unix`, and zero means "not a unix socket".
    fn unix_id(&self) -> usize {
        0
    }

    /// The AF_VSOCK socket this node is, if it is one - the id the close
    /// paths retire the socket by, numbered exactly like [`Self::unix_id`]:
    /// zero means "not a vsock socket", and the family's registry holds the
    /// rest.
    fn vsock_id(&self) -> usize {
        0
    }

    /// The connected stream channel behind this node, if any.
    ///
    /// A socketpair end *is* a [`DuplexEnd`](crate::vfs::pipe::DuplexEnd);
    /// a connected AF_UNIX socket *has* one, and forwards its whole file
    /// face through this handle. The message syscalls route by it, which is
    /// how both spellings of a connected unix stream read, write, poll and
    /// half-close through exactly the same pipe machinery.
    fn unix_end(&self) -> Option<alloc::sync::Arc<crate::vfs::pipe::DuplexEnd>> {
        None
    }

    /// The byte count `FIONREAD` (`0x541B`) reports for this node, when the
    /// node owns the queue the answer comes from.
    ///
    /// Linux answers the request per node kind rather than with one rule, and
    /// the whole zoo was measured on a current host before any of it was
    /// written (`docs/notes/probes/probe_fionread.c`, `probe_fionread2.c`,
    /// `probe_ttyinq.c`, `probe_netinq.c`): a regular file reports `size -
    /// pos`, a pipe reports its buffered bytes on both ends, a **stream**
    /// channel (a `SOCK_STREAM` socketpair end, a connected unix stream, TCP)
    /// reports the bytes queued in its receive buffer, a **datagram** one (a
    /// `SOCK_DGRAM` pair, UDP) reports the length of its **first** pending
    /// datagram, a terminal reports the bytes sitting in its input queue, and a
    /// pty **master** reports what the slave has printed. Every one of those is
    /// state the node holds and the syscall layer cannot see through an
    /// `Arc<dyn Inode>`, so the node is asked - the same shape as
    /// [`Self::as_pipe`] and [`Self::as_tty`].
    ///
    /// `Ok(n)` is the count. `Err` is the errno Linux answers for a channel
    /// that has a queue but no readable bytes (a *listening* TCP socket is
    /// `EINVAL`, measured). `None` means the node has no queue of its own and
    /// the caller decides from its kind - a regular file's `size - pos`, and
    /// `ENOTTY` for everything else (a directory, an eventfd, `/dev/null`, a
    /// netlink socket).
    fn fionread(&self) -> Option<VfsResult<usize>> {
        None
    }

    /// What this node can do without blocking, for `poll(2)`.
    ///
    /// The default is "everything": a node that never blocks - a file, a
    /// directory, a device that always has an answer - is always ready. Only
    /// the nodes that can make a caller wait say otherwise.
    fn poll_ready(&self) -> Ready {
        Ready::ALL
    }

    /// Whether the node's peer has gone for good: `POLLHUP`, `EPOLLHUP`.
    ///
    /// A different question from [`Self::poll_ready`], which answers what a
    /// call would *do*, and the two must not be folded together: Linux raises
    /// the hang-up and error conditions whether or not the caller asked for
    /// them, and a waiter that only ever hears "readable" cannot tell a slow
    /// writer from one that has finished. udev's `spawn_wait` is exactly such
    /// a waiter - read off its own binary, it watches its child's pipe with
    /// epoll and ends the wait on `EPOLLHUP` alone, *never* on a read that
    /// answered 0 - so a kernel that never raises the bit leaves the device
    /// manager parked on every `IMPORT{program}` rule until its own event
    /// timeout expires. That was the difference between a keyboard tagged at
    /// boot and the same keyboard tagged two minutes later.
    ///
    /// Default false: a node with no peer to lose - a file, an eventfd - has
    /// nothing to hang up.
    fn poll_hup(&self) -> bool {
        false
    }

    /// Whether the node's peer is gone in the other direction: `POLLERR`,
    /// `EPOLLERR`. Same contract as [`Self::poll_hup`], and the same reason for
    /// being asked separately.
    fn poll_err(&self) -> bool {
        false
    }

    /// How many times this node's readiness has arrived, per direction,
    /// counted since it was made.
    ///
    /// `epoll`'s `EPOLLET` reports an edge, and an edge is an arrival, not a
    /// difference between two scans: a level-triggered caller that drains the
    /// node between two scans never shows a scan the empty state, so a scan
    /// comparison loses the next arrival entirely. The measured shape is a
    /// TLS client's download stopping dead while its socket held unread bytes
    /// (`docs/notes/` §8.0.19, item 339). A node that can count its arrivals
    /// answers this; `None` means "no count", and the edge detector then falls
    /// back to comparing scans, which is what a node whose readiness only ever
    /// appears once - or whose caller cannot drain it - can afford.
    ///
    /// The count is **per direction** ([`Arrivals`]) because Linux's edge is:
    /// a socket's send window opening must not report a read edge, and a write
    /// landing must not report a write edge - both measured, and both wrong
    /// under the single counter this used to be (`docs/notes/`
    /// §3.44).
    fn poll_arrivals(&self) -> Option<Arrivals> {
        None
    }

    /// Ask to be woken when this node may have become ready, and stop asking.
    ///
    /// `poll` calls this before it sleeps and the matching `unsubscribe` after,
    /// on every node it was asked about. The default does nothing, which is
    /// right for a node that is always ready: there is no event to miss.
    fn poll_subscribe(&self, id: crate::sched::policy::TaskId) {
        let _ = id;
    }

    fn poll_unsubscribe(&self, id: crate::sched::policy::TaskId) {
        let _ = id;
    }

    /// Whether this node's readiness can become true with nobody in the
    /// kernel to announce it. `poll_subscribe` is the announcement's door and
    /// most nodes keep a waiting list behind it; the one that cannot is the
    /// clock bringing a `timerfd`'s expiration - no other task makes a call
    /// for that. A park that watches it must re-ask at least once a tick,
    /// which is what `poll(2)` has always done (a one-tick floor under every
    /// timeout); `epoll_wait` had no such floor, so a task parked on a
    /// `timerfd` slept until its own timeout (measured 3000 ms for a timer
    /// that fired at 150 ms, `docs/notes/` §3.13). A `signalfd` is measured
    /// *not* to need it: a blocked signal queued to the process wakes the
    /// park through the signal machinery in 0 ms, so this door stays false
    /// there.
    fn ready_without_waker(&self) -> bool {
        false
    }

    /// [`Self::read_at`] on behalf of a named client.
    ///
    /// Almost every node answers the same thing whoever is asking, and the
    /// default says so. A node whose answer *depends on the client* overrides
    /// this: an evdev node is the one that does today, because the events in it
    /// belong to whoever holds `EVIOCGRAB` - so a read there has to know who is
    /// asking before it can even decide whether to wait.
    ///
    /// The identity is the open file description's own address
    /// ([`crate::vfs::File::ofd`]), which is the key the same arbitrations
    /// already use: one description is one client, whatever names it.
    fn read_at_client(&self, offset: u64, buf: &mut [u8], client: u64) -> VfsResult<usize> {
        let _ = client;
        self.read_at(offset, buf)
    }

    /// [`Self::write_at`] on behalf of a named client, with the same reason and
    /// the same identity as [`Self::read_at_client`].
    ///
    /// A write needs it for the mirror of the read's problem: an evdev node's
    /// records belong to a grab, and a `/dev/uinput` description *is* a device -
    /// what gets written has to land in the device belonging to the description
    /// that wrote it, which an offset cannot say.
    fn write_at_client(&self, offset: u64, buf: &[u8], client: u64) -> VfsResult<usize> {
        let _ = client;
        self.write_at(offset, buf)
    }

    /// [`Self::poll_ready`] for a named client. A node whose readiness differs
    /// between its clients overrides this; the default is the clientless
    /// answer, which is right for every node that has only one readiness to
    /// report.
    fn poll_ready_client(&self, client: u64) -> Ready {
        let _ = client;
        self.poll_ready()
    }

    /// [`Self::poll_subscribe`] for a named client: the wait is registered as
    /// *this* client's, so a wake can be held back from a client that has
    /// nothing coming - which is what keeps a non-owner of a grabbed evdev
    /// device asleep instead of waking on every one of the owner's events.
    fn poll_subscribe_client(&self, client: u64, id: crate::sched::policy::TaskId) {
        let _ = client;
        self.poll_subscribe(id);
    }

    /// Where a symbolic link points. Anything that is not a link answers
    /// [`VfsError::Invalid`], which is what turns into `EINVAL` from
    /// `readlink(2)` - the error Linux gives for reading a non-link.
    ///
    /// The target is a path in the filesystem's own terms, not a resolved one:
    /// `bin/ls` may point at `/bin/busybox` or at `busybox`, and which of the
    /// two it is decides how it resolves. Only the filesystem knows.
    fn readlink(&self) -> VfsResult<String> {
        Err(VfsError::Invalid)
    }

    /// The device number this node carries, as `st_rdev` reports it. Only
    /// character and block devices answer - `ttyname` in libc identifies its
    /// descriptor by walking `/dev` and matching this number, and a node
    /// without one matches nothing.
    fn rdev(&self) -> Option<(u32, u32)> {
        None
    }

    /// The node's last write, in unix seconds - what `st_mtime` reports and
    /// what a freshness check decides by. `apk` judges a cached repository
    /// index this way, and an epoch of zero reads as 1970: infinitely stale,
    /// which turned every `apk add` into a re-fetch.
    ///
    /// The default is zero. A virtual filesystem whose nodes are not
    /// persisted has no timestamp to report - `stat`-ing a pipe was always
    /// epoch anything - and a persisted one that does keep times says so by
    /// overriding this.
    fn mtime(&self) -> u64 {
        0
    }

    /// The node's last read, in unix seconds - `st_atime`. The default reports
    /// the mtime, which is the honest answer for a filesystem that keeps one
    /// clock, and matches what a `stat` used to collapse all three to.
    fn atime(&self) -> u64 {
        self.mtime()
    }

    /// The node's last metadata change, in unix seconds - `st_ctime`. The
    /// default again reports the mtime; a persisted filesystem that keeps the
    /// word on disk (ext2's `i_ctime`) overrides it.
    fn ctime(&self) -> u64 {
        self.mtime()
    }

    /// Move the access clock after a successful read - Linux's `touch_atime`,
    /// called by [`crate::vfs::file::File::read`] rather than by each
    /// `read_at`. The door is the vfs's because two facts live there and
    /// nowhere below: the description's `O_NOATIME` flag, and the `relatime`
    /// policy's "has anything happened since" question. A filesystem answers
    /// only *where* the clock is kept.
    ///
    /// The default does nothing, and that is honest rather than lazy: a
    /// virtual filesystem whose nodes have no clock to report (a pipe, a
    /// `procfs` row, a `sysfs` attribute) would be inventing one. A filesystem
    /// that keeps atime - `ext4` on disk, `ramfs` in memory - overrides it with
    /// Linux's `relatime_need_update` rule.
    fn touch_atime(&self, _now: u64) -> VfsResult<()> {
        Ok(())
    }

    /// How many directory names reach this node - `st_nlink`. A hard link is
    /// the second name for one inode, and the count is what tells a caller a
    /// file has more than one.
    ///
    /// `None` means "this filesystem does not track the count", and the `stat`
    /// writer then falls back to the kind's convention (a directory's `.` and
    /// `..`). A filesystem that keeps `i_links_count` answers `Some` with the
    /// real number - **including `Some(0)`**, which is not "untracked" but the
    /// deleted-inode state a `stat` must be able to report: folding the two
    /// together is what made a directory entry naming a zero-link inode read as
    /// a healthy one-link file (`docs/notes/` §3.33).
    fn nlink(&self) -> Option<u64> {
        None
    }

    /// Whether every name that reached this node is gone - the question
    /// [`Self::nlink`]'s `None` cannot answer on its own, because "this
    /// filesystem does not track the count" is not "no names" (a filesystem
    /// that does track it answers `Some(0)` and this door is then redundant but
    /// harmless). A name is what `/proc/<pid>/fd/<n>` and `/proc/<pid>/maps`
    /// print,
    /// and Linux appends ` (deleted)` to it once it is unlinked; printing a bare
    /// path for a file that has none is naming something that is not there
    /// (`docs/notes/` §6.70). The default is `false`: a filesystem that keeps no
    /// count does not know, and "does not know" must not become "deleted".
    fn name_is_gone(&self) -> bool {
        false
    }

    /// Record how many names reach this node - the writing half of
    /// [`Self::nlink`], and the bookkeeping [`Self::link`] owes.
    ///
    /// The two halves are separate calls because they live on separate nodes:
    /// the *directory* makes the second edge and is the only node that can see
    /// both ends, while the number belongs to the *target*. A filesystem that
    /// stores the count on disk - ext4's `i_links_count` - moves it inside its
    /// own `link` and `unlink` and has nothing to add here; this is for the
    /// in-memory filesystems, whose nodes hold the number themselves.
    ///
    /// The default does nothing, like [`Self::set_mode`] on a filesystem that
    /// keeps no modes: a node that does not track a count cannot be told one.
    fn set_nlink(&self, links: u64) {
        let _ = links;
    }

    /// The permission bits (the low twelve) the filesystem stores for this
    /// node, or `0` when it carries none - the caller then falls back to what
    /// the node's kind implies. The disk filesystems carry the real thing,
    /// and OpenRC runs on them
    /// on it: it refuses to start any service script a `test -x` rejects, and
    /// a kernel that hands out one fixed mode per kind leaves every script
    /// 0644 and every runlevel silent.
    fn mode(&self) -> u32 {
        0
    }

    /// Whether this filesystem keeps permission bits at all.
    ///
    /// [`mode`](Inode::mode) answers zero both for a node nobody set a mode on
    /// and for one deliberately set to `0000`, and a permission check cannot
    /// tell those apart from the number alone. So the filesystem is asked
    /// directly: one that keeps modes is policed exactly, and one that keeps
    /// none refuses nothing rather than inventing permissions for nodes nobody
    /// set any on.
    fn keeps_modes(&self) -> bool {
        false
    }

    /// Whether this node's permission bits can be changed at all - the
    /// question a `chmod` asks before it asks who the caller is.
    ///
    /// A node whose mode is a *policy* has nothing to write the bits into, and
    /// Linux's answer for such a node is `EPERM` whatever the caller holds:
    /// procfs's inodes carry no `setattr` operation at all, so a `chmod` there
    /// is `EPERM` for root as well as for an ordinary user (measured,
    /// the p1.c probe, 2026-10-30 - the same probe read `0` on
    /// a sysfs directory as root, which is why this is not the mode-less
    /// filesystem's question but the "this node has no attributes" one).
    fn refuses_mode_change(&self) -> bool {
        false
    }

    /// Whether this node refuses a change of **owner**, whoever asks - the
    /// question the `chown` family asks before it asks who the caller is.
    ///
    /// Measured on Linux 7.2.11 (the p1.c probe, 2026-10-30, uid
    /// 1000 and root): `chown(2)` on a `/proc/sys` file and on a `/proc/<pid>`
    /// directory is `EPERM` for **root too**, because those inodes carry no
    /// `setattr` operation; `chown(2)` on a sysfs directory, on `/proc/<pid>/
    /// status` and on `/dev/null` answers `0` for root. So this is the same
    /// "the node has no attribute" answer [`Inode::refuses_mode_change`] is,
    /// asked about a second attribute - and the two are separate because
    /// procfs's `/proc/sys` file refuses the owner and accepts the timestamps.
    fn refuses_owner_change(&self) -> bool {
        false
    }

    /// Whether this node refuses a change of **timestamps**, whoever asks.
    ///
    /// Measured in the same run: the three `utimensat(2)` shapes on a
    /// `/proc/<pid>` directory are `EPERM` for root and for an ordinary user,
    /// while `/proc/sys`'s file, `/proc/uptime`, a sysfs directory and
    /// `/dev/null` answer `0` to root - the timestamps are *dropped*, not
    /// stored, and only the pid directory refuses them outright.
    fn refuses_times_change(&self) -> bool {
        false
    }

    /// Give the node the permission bits an archive or a `chmod` named.
    ///
    /// Not `chmod(2)` - that is a syscall with a caller to answer - but the
    /// way a filesystem that stores modes learns them from something that
    /// already knew: the initramfs unpack, whose members carry a mode in
    /// their ustar header and whose `/bin` is useless when they are dropped.
    /// The default keeps nothing, which is honest for a filesystem with
    /// nowhere to put it; a caller that only *offers* the bits has to be
    /// willing to hear no.
    fn set_mode(&self, _mode: u32) {}

    /// The user and group that own this node, as `stat` reports them.
    ///
    /// `(0, 0)` - root - is the answer for a filesystem that keeps no owner:
    /// a ramfs the kernel built for itself, or a node from before there was a
    /// second user. The disk filesystems carry the real thing.
    fn owner(&self) -> (u32, u32) {
        (0, 0)
    }

    /// Store the owner. The default keeps nothing, like [`Inode::set_mode`]:
    /// the node then answers `stat` as root's, which is what every node was
    /// before this existed.
    fn set_owner(&self, _uid: u32, _gid: u32) {}

    /// Inherit the ownership of the process this node describes.
    ///
    /// Only procfs asks this, and only of the nodes under a `/proc/<pid>`
    /// directory: Linux gives those the described process's ids rather than
    /// root's (`mpos_cred::task_dump_owner`, whose doc carries the measured
    /// table), and the directory that names a process keeps them even when the
    /// process has made itself un-dumpable. A filesystem whose nodes describe
    /// nothing inherits nothing, which is this default.
    fn adopt_process(&self, _ids: crate::cred::Ids, _dumpable: u8) {}

    /// The node's attribute flags: Linux's `FS_*_FL` vocabulary, the word
    /// `FS_IOC_GETFLAGS` returns and `lsattr` prints.
    ///
    /// The default refuses, and the refusal is an answer rather than a gap:
    /// Linux answers `ENOTTY` for a filesystem whose inode operations have no
    /// `fileattr` half, which is every filesystem here that stores no such
    /// flags - procfs, sysfs, devfs, a pipe, a socket. A caller that hears the
    /// refusal falls back to its own answer; a caller told "no flags" would be
    /// told something false about a file it asked a real question about.
    fn flags(&self) -> VfsResult<u32> {
        Err(VfsError::Unsupported)
    }

    /// Replace the node's attribute flags, on the same terms as
    /// [`Inode::flags`] and with the same default refusal.
    ///
    /// An implementation refuses what it cannot *keep*: a flag stored and not
    /// enforced is worse than a flag refused, because the caller that set it
    /// stops looking. It also ignores nothing - a change to a flag the
    /// filesystem owns is a refusal, not a silent no-op.
    fn set_flags(&self, _flags: u32) -> VfsResult<()> {
        Err(VfsError::Unsupported)
    }

    /// This node's extended-attribute store, if its filesystem keeps one.
    ///
    /// `None` is a filesystem that does not do attributes at all - what the
    /// syscall layer answers `EOPNOTSUPP` for, which is the same thing this
    /// kernel said to the whole family before a store existed. `Some` hands
    /// back the store and nothing else: which *names* are legal
    /// (`crate::vfs::xattr::classify`) and which inode *kinds* may carry them
    /// are the generic layer's rules and live beside the store, so a filesystem
    /// only has to say where its attributes go (`docs/notes/` §3.15).
    ///
    /// A `None` from a filesystem that keeps some node kinds without a store
    /// is not a claim about all of them: `RamFs` answers `Some` from the kinds
    /// Linux allows `user.*` on (a file, a directory, a socket) and `None` from
    /// the rest, which the caller turns into Linux's per-kind answer rather
    /// than into "unsupported".
    ///
    /// The store is an enum rather than a `&Vault` because a disk filesystem
    /// cannot lend out a heap-backed vault: its attributes live in the inode
    /// and every edit has to write them with the record and its checksum. Both
    /// halves answer the same [`crate::vfs::xattr::XattrOps`] questions, so the
    /// caller asks one interface whichever medium answered (`docs/notes/` §3.52).
    fn xattr_store(&self) -> Option<crate::vfs::xattr::XattrStore<'_>> {
        None
    }

    /// Set the node's access and modification clocks - what `utimensat`/`futimens`
    /// do when a caller (or `touch`) names times. The change clock moves with
    /// the metadata, so a filesystem that keeps the three stores a fresh ctime
    /// itself and takes only these two.
    ///
    /// The default is `EPERM` and not "unsupported": measured on a Linux host,
    /// that is what the nodes with nowhere to keep a time answer - every
    /// anonymous-inode descriptor (`eventfd`, `epoll`, `timerfd`, `signalfd`,
    /// `inotify`) and every `/proc` directory - and `EOPNOTSUPP` is not an
    /// answer Linux gives for this call at all. A node that *can* keep them
    /// carries a [`Clocks`] and forwards the three methods to it.
    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Err(VfsError::NotPermitted)
    }

    /// Name a new symbolic link in this directory. Separate from [`Inode::create`]
    /// because a link is made of a target, not just a kind - there is nothing
    /// useful to create without one.
    fn symlink(&self, name: &str, target: &str) -> VfsResult<Arc<dyn Inode>> {
        let _ = (name, target);
        Err(VfsError::Unsupported)
    }

    /// Hard-link `target` into this directory under `name`: a second name for
    /// the very same inode, the inode's link count going up by one. Linux's
    /// apk commits every extracted library this way - the versioned file is
    /// written once and every ABI name is linked to it - so a filesystem
    /// without this installs half of every package.
    fn link(&self, name: &str, _target: &Arc<dyn Inode>) -> VfsResult<()> {
        let _ = name;
        Err(VfsError::Unsupported)
    }

    /// The names in this directory, each with the kind of node it names. The
    /// order is the filesystem's own; "." and ".." are included where the
    /// filesystem keeps them, as POSIX readdir reports them. A non-directory
    /// has no names, and the default answers `NotDir` for one.
    fn read_dir(&self) -> VfsResult<Vec<(String, NodeKind)>> {
        let _ = self;
        Err(VfsError::NotDir)
    }

    /// The same listing, each entry carrying the **position** a reader resumes
    /// from after it has consumed that entry - Linux's `d_off`.
    ///
    /// The position has to survive a deletion of something the caller has
    /// already passed, because that is what every recursive delete does: read
    /// an entry, unlink it, read on. An index into the number of entries left
    /// does not survive it (the entry that moves into the freed slot is
    /// skipped), which is why a filesystem that stores entries at stable
    /// offsets (ext4 puts each record at a byte offset in its directory
    /// blocks) overrides this with that offset. The default keeps an ordinal,
    /// and is honest for a filesystem that never renumbers while it is read.
    fn read_dir_positioned(&self) -> VfsResult<Vec<(u64, String, NodeKind)>> {
        Ok(self
            .read_dir()?
            .into_iter()
            .enumerate()
            .map(|(at, (name, kind))| (at as u64, name, kind))
            .collect())
    }

    /// Push this node's cached writes to its storage. `fsync(2)`'s question,
    /// and the default says there is nothing to push: a memory filesystem's
    /// bytes live where the caller put them, and a node that never buffers a
    /// write is always in sync.
    ///
    /// It stopped being a formality when `ext4` began write-back caching
    /// (`docs/notes/` §3.37): an edit lands in the block cache and reaches the
    /// device on a later flush, so the descriptor's promise - the bytes and
    /// the metadata are on the medium - is only true after this call has
    /// written them out. `ext4` answers by flushing every dirty block, which
    /// is more than the descriptor needs and exactly the guarantee Linux's
    /// `fsync` makes for the file *and* its directory entry.
    fn sync(&self) -> VfsResult<()> {
        Ok(())
    }
}

/// An inode as `mm`'s *mapped object*: what a frame-backed mapping aliases its
/// pages from.
///
/// `mm` owns the address space, and a mapping of a `memfd`, a dma-buf, the
/// framebuffer or a DRM dumb buffer is a memory fact it has to keep - but the
/// thing behind those pages is a VFS inode, and an address space is not a file.
/// Before this wrapper existed, `mm` named [`Inode`] directly (`ARCHITECTURE.md`
/// V-13), which is what made `mm` and `vfs` a cycle; now it names
/// [`crate::mm::vma::MappedObject`] - three questions, no files - and this is where
/// the three answers come from, since the outer layer is the one allowed to know
/// both sides of the seam.
///
/// The comparison is the interesting one. `mm` merges two adjacent mappings of
/// the same object into the one line Linux prints, and it used to decide that
/// with `Arc::ptr_eq` on the two inode pointers. A trait object cannot be
/// compared by pointer across a crate-ish boundary without a downcast, so the
/// trait asks the object instead, and the default answer - equal
/// [`identity`](crate::mm::vma::MappedObject::identity) - is the same fact as a
/// value. For these four node types it is also unique per object: a `memfd` and
/// a dma-buf carry their own inode number, and the framebuffer and each dumb
/// buffer are devfs nodes that carry one too.
pub struct MappedInode {
    inode: Arc<dyn Inode>,
    /// The **filesystem** device the mapping's file lives on.
    ///
    /// It is carried here rather than looked up at report time because the
    /// lookup needs the **path the descriptor was opened through** (or the
    /// `File`'s recorded device), and a VMA outlives the descriptor it was made
    /// from - `close` does not unmap. A mapping made from a file whose `File` had
    /// already been dropped had no way back to that number, which is why
    /// `identity` used to answer `rdev()` and every ordinary file printed
    /// `00:00` (`docs/notes/07-chromium-analysis.md`, finding C). Looking it up
    /// at compare time was also a deadlock: `identity` runs under the VMA lock
    /// (`Vma::abuts` inside `vma_insert`), and the mount lookup takes the task
    /// table - the reverse of the table -> VMA order faults and procfs use.
    dev: u64,
}

impl MappedInode {
    /// Wrap an inode for a frame-backed mapping. The mapping holds the inner
    /// inode alive for as long as the VMA lives, which is what keeps a `memfd`'s
    /// frames from being released while somebody is still drawing into them.
    ///
    /// `dev` is the filesystem device the caller already knows - the `File`'s
    /// own answer, which is what `fstat` reports and therefore what `maps` must
    /// agree with. `None` resolves the mount table's answer once, here, rather
    /// than from `identity` under the VMA lock.
    // A factory, for the same reason as `FilePages::new`: the object is handed
    // back erased, because which page source answers is this module's business.
    #[allow(clippy::new_ret_no_self)]
    pub fn new(inode: Arc<dyn Inode>, dev: Option<u64>) -> Arc<dyn crate::mm::vma::MappedObject> {
        let dev = dev.unwrap_or_else(|| crate::vfs::mount::dev_of_inode(&inode));
        Arc::new(MappedInode { inode, dev })
    }
}

impl crate::mm::vma::MappedObject for MappedInode {
    fn frame_at(&self, index: u64) -> Option<usize> {
        self.inode.mmap_frame(index)
    }

    /// The frame-backed side of the same split the file-backed kinds get
    /// through [`FilePages`]: a node that knows its length answers
    /// `BeyondEnd` for the page past it, and the fault path turns that into
    /// Linux's `SIGBUS`/`BUS_ADRERR` instead of a `SIGSEGV` or a silent zero.
    fn page_at(&self, index: u64) -> crate::mm::vma::PageFetch {
        self.inode.mmap_page_at(index)
    }

    /// The pair `/proc/<pid>/maps` and `stat`'s `st_dev` both report: the
    /// **filesystem** the mapped file lives on, and its inode number.
    ///
    /// The device half used to be `rdev()`, which is the device a **device node**
    /// names - right for `/dev/*` and `(0, 0)` for every ordinary file. Linux's
    /// `maps` prints `st_dev`, which is the filesystem, and the two are different
    /// questions: measured in the guest on 2026-11-16, `stat -c %d` on
    /// `/usr/lib/chromium/chromium` answers `65026` while its `maps` line printed
    /// `00:00`. The consequence was not cosmetic - a snapshot reader that builds
    /// a module's layout from `maps` cannot tell two filesystems' files apart, and
    /// Chromium's crash handler read the wrong bytes because of it
    /// (`docs/notes/07-chromium-analysis.md`, finding C).
    ///
    /// The answer comes from the **mount table** (`vfs::mount::dev_of_inode`),
    /// the same door `stat` uses, so the two files cannot disagree again - which
    /// is what the old comment claimed while both were zero.
    fn identity(&self) -> ((u32, u32), u64) {
        // A device node's own `rdev` still wins: that is the device *it* names,
        // and `maps` prints it for a character or block device mapping.
        if let Some(rdev) = self.inode.rdev() {
            return (rdev, self.inode.metadata().ino);
        }
        // The device the mapping's `File` already reported (or the mount table's
        // answer resolved in `new`), split by `uevent` - which packed the number
        // in the first place (`mount::Mount::dev`'s own doc names it) and which
        // sits **below** this module.
        let packed = self.dev;
        (
            (
                crate::uevent::major_of(packed),
                crate::uevent::minor_of(packed),
            ),
            self.inode.metadata().ino,
        )
    }

    fn name_is_gone(&self) -> bool {
        self.inode.name_is_gone()
    }

    /// A memfd is shmem-backed; every other node this wraps answers the trait
    /// default's `false`. The `is_shmem` method is deliberately not gated on
    /// `target_os`, so this host-compiled impl can ask the inode.
    fn is_shmem(&self) -> bool {
        self.inode.is_shmem()
    }
}

/// The block/inode accounting `statfs(2)` reports, as the filesystem itself
/// counts it: `blocks`/`bfree`/`bavail` in `bsize`-sized blocks, `files`/
/// `ffree` in inodes.
#[derive(Clone, Copy)]
pub struct FsStats {
    pub bsize: u64,
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
}

/// A mounted filesystem instance: what other systems would call a superblock.
///
/// The instance owns the per-mount state (ramfs: its node graph; the disk
/// filesystems: the block device handle and on-disk counters) and hands
/// out its root.
pub trait FileSystem: Send + Sync {
    fn root(&self) -> Arc<dyn Inode>;

    /// The space accounting `statfs(2)` reports, in the filesystem's own
    /// block units. `None` - the default - says "no real numbers": the
    /// syscall layer then answers what it can for the type, and a `df` that
    /// reads zero total blocks filters the mount out, as Linux's own does.
    fn statfs(&self) -> Option<FsStats> {
        None
    }

    /// The name `mount(2)` spells this filesystem by, and the one /proc/mounts
    /// reports. A filesystem that cannot be named cannot be mounted from
    /// userland, which is the whole point of the call.
    fn name(&self) -> &'static str;

    /// Whether this filesystem was mounted read-only, and which is asked to
    /// become so or stop being so. `mount -o ro` is not a comment on how the
    /// caller intends to behave: it is a promise the filesystem keeps by
    /// refusing writes, and an initramfs relies on it while it checks the
    /// root it has not yet trusted.
    ///
    /// The default is "writable, and nothing to do": a filesystem with no
    /// writes to refuse - procfs, devfs, an empty sysfs - has nothing to say.
    fn read_only(&self) -> bool {
        false
    }

    fn set_read_only(&self, _read_only: bool) {}

    /// Push everything this filesystem is holding back onto its storage.
    ///
    /// The default is "nothing buffered", which is the truth for a filesystem
    /// that writes each edit through as it is made (`ramfs`, the virtual
    /// filesystems). A filesystem with a write-back cache answers this by
    /// handing its dirty blocks to the device, and until it has been called
    /// the last edits exist only in memory: that is exactly the window
    /// `sync(2)`, `syncfs(2)` and `fsync(2)` are defined to close, and it is
    /// why the first two are not answered with a constant any more
    /// (`docs/notes/` §3.37).
    fn sync(&self) {}
}

/// List the directory named by `path`, in one call. The convenience the
/// syscall layer wants: it has a path, not an inode.
pub fn read_dir(path: &str) -> VfsResult<Vec<(String, NodeKind)>> {
    resolve(path)?.read_dir()
}

/// Read a whole file into memory, sized by its metadata. What a program's
/// *interpreter* comes back through, and what a script's bytes come back
/// through: both are small, and both are handed over as one slice.
///
/// The image being exec'd is **not** read this way any more (item 272): it goes
/// to the loader through [`InodeSource`], page by page, because a program can
/// be larger than any single allocation this kernel can serve. A directory
/// names no bytes, so it is refused.
pub fn read_file(path: &str) -> VfsResult<Vec<u8>> {
    let inode = resolve(path)?;
    if inode.metadata().kind != NodeKind::File {
        return Err(VfsError::IsDir);
    }
    let file = File::new(inode);
    let size = file.metadata().size as usize;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|_| VfsError::NoMemory)?;
    let mut chunk = [0u8; 4096];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            return Ok(bytes);
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
}

/// Split `path` into its parent directory and the name at the end - the two
/// halves of every make-or-remove, since the name edge lives in the parent.
///
/// A bare name has no slash in it, and that does not make it unnameable: it
/// sits beside whatever directory the caller is in, which `.` spells exactly.
/// Resolving `.` against the caller's cwd is what turns `mkdir a` into `mkdir
/// /where/the/shell/is/a`, and getting this wrong is why it used to answer
/// `EINVAL`. The caller resolves the parent against its cwd, so this returns
/// `.` rather than reaching for the root.
///
/// The last name is still refused if it is `.` or `..`: those name a directory
/// that already exists, not an entry to make or remove.
pub(crate) fn split_parent(path: &str) -> VfsResult<(&str, &str)> {
    let trimmed = path.trim_end_matches('/');
    let (parent, name) = match trimmed.rfind('/') {
        Some(0) => ("/", &trimmed[1..]),
        Some(slash) => (&trimmed[..slash], &trimmed[slash + 1..]),
        None => (".", trimmed),
    };
    // A path that is *empty* names no file, which is a missing file rather than
    // a malformed request: Linux answers ENOENT for it, the same answer any
    // other unresolvable path gets. The cases below are the other kind - `.`,
    // `..` and a bare `/` all name directories that exist, so refusing to make
    // or remove one is about the operation, not about the name.
    if path.is_empty() {
        return Err(VfsError::NoEntry);
    }
    if name.is_empty() || name == "." || name == ".." {
        return Err(VfsError::Invalid);
    }
    Ok((parent, name))
}

/// Make an empty file at `path` and hand back the inode. `Exists` when the
/// name is taken.
pub fn create_file(path: &str) -> VfsResult<Arc<dyn Inode>> {
    let (parent, name) = split_parent(path)?;
    resolve(parent)?.create(name, NodeKind::File, None)
}

/// Remove the name `path`. `NoEntry` when nothing answers to it.
pub fn unlink_path(path: &str) -> VfsResult<()> {
    let (parent, name) = split_parent(path)?;
    resolve(parent)?.unlink(name)
}

/// The same walks with a caller-supplied start for relative paths. `None`
/// is the root, which is what every kernel caller means; a process passes
/// its cwd, and absolute paths ignore it, as `/` must.
pub fn resolve_opt(path: &str, start: Option<Arc<dyn Inode>>) -> VfsResult<Arc<dyn Inode>> {
    match start {
        Some(dir) => resolve_at(path, dir),
        None => resolve(path),
    }
}

/// [`read_dir`](fn.read_dir.html) with a caller-supplied start.
pub fn read_dir_opt(
    path: &str,
    start: Option<Arc<dyn Inode>>,
) -> VfsResult<Vec<(String, NodeKind)>> {
    resolve_opt(path, start)?.read_dir()
}

/// [`read_file`](fn.read_file.html) with a caller-supplied start.
///
/// The capacity is reserved with the fallible form: a file bigger than the
/// kernel's largest contiguous allocation comes back as `NoMemory` rather than
/// dying in the allocator, and the caller answers `ENOMEM` — the number Linux
/// answers when it cannot build an image. It was `NoSpace` once, which told a
/// caller to free disk space that was never the problem (item 272).
pub fn read_file_opt(path: &str, start: Option<Arc<dyn Inode>>) -> VfsResult<Vec<u8>> {
    let inode = resolve_opt(path, start)?;
    if inode.metadata().kind != NodeKind::File {
        return Err(VfsError::IsDir);
    }
    let file = File::new(inode);
    let size = file.metadata().size as usize;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|_| VfsError::NoMemory)?;
    let mut chunk = [0u8; 4096];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            return Ok(bytes);
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
}

/// A file handed to the loader as the file it is, rather than as bytes read
/// into memory first.
///
/// This is what makes an executable larger than the kernel's largest
/// contiguous allocation loadable: [`crate::sched::exec_replace`] reads the
/// image's headers and then each page of each segment through this source, so a
/// 296 MB program costs its own pages and nothing more (item 272). A short read
/// is the file ending early; `None` is an error the caller must refuse the
/// image for rather than serving a page of whatever was there.
pub struct InodeSource {
    inode: Arc<dyn Inode>,
    len: usize,
    /// The filesystem device, resolved once at construction for the same reason
    /// `FilePages` carries its own: a mapping's `identity` is asked while the
    /// VMA lock is held, and taking the task table from there deadlocks.
    dev: Option<u64>,
}

impl InodeSource {
    pub fn new(inode: Arc<dyn Inode>) -> Self {
        let len = inode.metadata().size as usize;
        let dev = inode
            .rdev()
            .is_none()
            .then(|| crate::vfs::mount::dev_of_inode(&inode));
        Self { inode, len, dev }
    }
}

impl crate::mm::elf::Source for InodeSource {
    fn len(&self) -> usize {
        self.len
    }

    /// The file's own identity, in the encoding `maps` prints: a device node's
    /// `rdev` first, else the mount table's `st_dev` - the same door
    /// the mapping-side objects use, so `maps` and `fstat` cannot disagree.
    fn identity(&self) -> Option<((u32, u32), u64)> {
        let packed = match self.inode.rdev() {
            Some(rdev) => {
                // A device node's own numbers are already a pair.
                return Some((rdev, self.inode.metadata().ino));
            }
            None => self
                .dev
                .unwrap_or_else(|| crate::vfs::mount::dev_of_inode(&self.inode)),
        };
        Some((
            (
                crate::uevent::major_of(packed),
                crate::uevent::minor_of(packed),
            ),
            self.inode.metadata().ino,
        ))
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> Option<usize> {
        self.inode.read_at(offset as u64, buf).ok()
    }

    /// The image's own file, as the page source a lazy `execve` faults from.
    ///
    /// `InodeSource` was built as the bounded reading of a program: the kernel
    /// heap's largest block is 64 MiB, so a browser's 296 MB image was read a
    /// page at a time and *placed* a page at a time - the allocation was the
    /// page, but every page of the program was read and every frame of it
    /// spent inside `execve` itself. Handing back [`FilePages`] moves the
    /// reading to the first touch of each page: the segments become VMAs over
    /// this object, an untouched page is neither read nor held, and the same
    /// `execve` of that 296 MB image costs the stack and the header pages.
    ///
    /// The object is the *private* one deliberately: an image's pages are the
    /// process's own - a write into `.data` must never reach the file it was
    /// exec'd from, which is the promise `MAP_PRIVATE` makes and
    /// [`FilePages::page_at`] keeps by handing out a fresh frame per page.
    ///
    /// Both machines answer it: the first's programs run from the ramfs, the
    /// second's from its ext4 root, and the block path that carries the
    /// second's faults was given its missing wake up on 2026-12-01 (the MMIO
    /// claim wait had no clock and could sleep for the machine's life -
    /// `docs/notes/07-device-drivers.md` §7 R.9's last open tail). The
    /// capability word that used to gate this on the first machine alone is
    /// gone; what makes a lazy image safe here is the transport's own
    /// progress, not which port compiled the kernel.
    #[cfg(target_os = "none")]
    fn page_object(&self) -> Option<alloc::sync::Arc<dyn crate::mm::vma::MappedObject>> {
        Some(FilePages::new(self.inode.clone(), self.dev))
    }
}

/// [`create_file`](fn.create_file.html) with a caller-supplied start.
pub fn create_file_opt(path: &str, start: Option<Arc<dyn Inode>>) -> VfsResult<Arc<dyn Inode>> {
    let (parent, name) = split_parent(path)?;
    resolve_opt(parent, start)?.create(name, NodeKind::File, None)
}

/// [`create_file_opt`] carrying the mode in the create itself.
pub fn create_file_opt_with_mode(
    path: &str,
    start: Option<Arc<dyn Inode>>,
    mode: u32,
) -> VfsResult<Arc<dyn Inode>> {
    let (parent, name) = split_parent(path)?;
    resolve_opt(parent, start)?.create_with_mode(name, NodeKind::File, None, mode)
}

/// The bit set `open(2)` and `access(2)` share: read, write, execute - the
/// numbers `access(2)` takes as its mode, and the ones each permission triad
/// holds in its low three bits.
pub const R_OK: u32 = 4;
pub const W_OK: u32 = 2;
pub const X_OK: u32 = 1;
/// The sticky bit: a directory whose entries only its own owner (and each
/// entry's owner) may remove.
const S_ISVTX: u32 = 0o1000;
/// The set-user-id and set-group-id bits. `chmod` writes them, `execve` reads
/// them, and the rules about who may keep them belong to both: a caller who
/// is not in a file's group cannot grant the group's authority to it.
pub const S_ISUID: u32 = 0o4000;
pub const S_ISGID: u32 = 0o2000;
/// The **group** triad's execute bit, which is what decides whether a node's
/// set-group-id bit is an authority or a mark: set together, they say "run me
/// as this group", and with this one absent the set-group-id bit is only
/// mandatory locking, which no rule about authority has anything to take away.
/// Measured - a `chown` on `06644` leaves `02644`, where one on `06755` leaves
/// `00755` (`docs/notes/probes/probe_chown_bits.c`).
pub const S_IXGRP: u32 = 0o010;

// ---------------------------------------------------------------------------
// The inode attribute flags: `lsattr`'s columns, and `FS_IOC_GETFLAGS`' word.
// ---------------------------------------------------------------------------

// Linux's names and Linux's values (`<linux/fs.h>`), because the number is the
// UAPI: a caller passes these bits through `FS_IOC_SETFLAGS` and reads them back
// through `FS_IOC_GETFLAGS`, and `lsattr` prints them by *position*. A private
// value would be a private dialect of a vocabulary userland already knows.
//
// They are grouped by what this kernel does with them, because that is what a
// reader needs from this list: the first six are the ones a caller may change
// and this kernel *honours*; the next three are the block layout the ext4 driver
// owns and only reports; the rest are named so that a caller passing one is
// refused for the right reason - `EOPNOTSUPP`, "this filesystem cannot do that"
// - rather than by falling off the end of a mask.

/// Append-only: the file may only be written at its end, and may not be
/// removed, renamed or truncated. Honoured by [`may_truncate`] and by
/// [`File::write`](crate::vfs::file::File).
pub const FS_APPEND_FL: u32 = 0x0000_0020;
/// Do not include this file in a `dump(8)` archive. Nothing in the kernel acts
/// on it, and nothing should: the flag's whole meaning is a promise *to
/// userland*, which reads it with `GETFLAGS` and skips the file. Honouring it
/// is storing it.
pub const FS_NODUMP_FL: u32 = 0x0000_0040;
/// Do not update the file's access time. Read where the access time would
/// otherwise move.
pub const FS_NOATIME_FL: u32 = 0x0000_0080;
/// Writes to this file are synchronous. Honoured by construction: this kernel's
/// filesystems are write-through - every `write_at` reaches the device before it
/// returns - so the promise this flag makes is one that is already kept.
pub const FS_SYNC_FL: u32 = 0x0000_0008;
/// Directory operations in this directory are synchronous, on the same terms as
/// [`FS_SYNC_FL`].
pub const FS_DIRSYNC_FL: u32 = 0x0001_0000;
/// Immutable: the file may not be written, truncated, removed, renamed or
/// linked, and its metadata may not be changed. Set and cleared only by a
/// caller holding `CAP_LINUX_IMMUTABLE`.
pub const FS_IMMUTABLE_FL: u32 = 0x0000_0010;

/// The block pointers of this inode are an extent tree rather than a block map.
/// Owned by the ext4 driver, which sets it on every file it creates: a caller
/// may read it (it is what `lsattr` prints as `e`) and may not change it.
pub const FS_EXTENT_FL: u32 = 0x0008_0000;
/// This directory is indexed (has a hash tree). Owned by the driver for the same
/// reason, and reported in the same way.
pub const FS_INDEX_FL: u32 = 0x0000_1000;
/// `i_blocks` counts filesystem blocks rather than 512-byte sectors. Owned by
/// the driver, which sets it when a file outgrows what sector counting can say.
pub const FS_HUGE_FILE_FL: u32 = 0x0004_0000;

/// Secure deletion: the data is overwritten when the file is removed. Named so
/// that a caller asking for it is refused; nothing here overwrites anything.
pub const FS_SECRM_FL: u32 = 0x0000_0001;
/// Undelete: the data is kept after removal. Refused - nothing here keeps it.
pub const FS_UNRM_FL: u32 = 0x0000_0002;
/// Transparent compression, on the HFS+/btrfs model. Refused.
pub const FS_COMPR_FL: u32 = 0x0000_0004;
/// Written with the dirty bit set, for a filesystem that tracks a commit point.
/// Refused: this kernel's write-through filesystems have none.
pub const FS_DIRTY_FL: u32 = 0x0000_0100;
/// The head of a compressed cluster. Refused with the rest of compression.
pub const FS_COMPRBLK_FL: u32 = 0x0000_0200;
/// Do not compress this file. Refused with the rest of compression.
pub const FS_NOCOMP_FL: u32 = 0x0000_0400;
/// Encrypted inode. Refused: there is no keyring to encrypt against.
pub const FS_ENCRYPT_FL: u32 = 0x0000_0800;
/// Magic naming for the AFS/Solaris directory layout. Refused.
pub const FS_IMAGIC_FL: u32 = 0x0000_2000;
/// Journal the file's data rather than writing it through. Refused: there is no
/// journal.
pub const FS_JOURNAL_DATA_FL: u32 = 0x0000_4000;
/// Partially-written blocks are not merged into a neighbouring file's tail.
/// Refused: this kernel's allocator has no tail-merging to suppress.
pub const FS_NOTAIL_FL: u32 = 0x0000_8000;
/// The directory is the top of its own hierarchy. Refused: it is an allocation
/// hint for a directory tree this kernel does not build.
pub const FS_TOPDIR_FL: u32 = 0x0002_0000;
/// The file is protected by fs-verity. Refused: there is no Merkle tree here.
pub const FS_VERITY_FL: u32 = 0x0010_0000;
/// Set on a hidden inode that holds one oversized attribute value
/// (`EXT4_EA_INODE_FL`). Written and read by the ext4 store, which gives a
/// large value an inode of its own (item 375); a user cannot set this flag,
/// and no inode here shares attributes - one value, one inode, refcount 1.
pub const FS_EA_INODE_FL: u32 = 0x0020_0000;
/// The file's last block is known to be sparse. Refused: the driver tracks
/// holes its own way.
pub const FS_EOFBLOCKS_FL: u32 = 0x0040_0000;
/// Copy-on-write is off for this file. Refused: no btrfs-style CoW to switch.
pub const FS_NOCOW_FL: u32 = 0x0080_0000;
/// Direct access to the storage, bypassing the page cache. Refused: there is no
/// page cache to bypass, and no DAX device to map.
pub const FS_DAX_FL: u32 = 0x0200_0000;
/// The file's data is stored in its inode. Refused: no inode in this kernel has
/// room, and the driver would have to move the data to honour it.
pub const FS_INLINE_DATA_FL: u32 = 0x1000_0000;
/// New children inherit this directory's project id. Refused: there are no
/// project ids.
pub const FS_PROJINHERIT_FL: u32 = 0x2000_0000;
/// Names in this directory are compared case-insensitively. Refused: the
/// directory hashing here is byte-exact, and folding it afterwards would need a
/// second name index.
pub const FS_CASEFOLD_FL: u32 = 0x4000_0000;

/// Every flag an inode here can *report*.
///
/// `GETFLAGS` on a filesystem that stores flags answers with these and nothing
/// else, and `SETFLAGS` refuses any bit outside the set outright: a flag this
/// kernel does not know is one it cannot keep, and answering "yes" to it would
/// leave the caller believing something false.
pub const INODE_FL_VISIBLE: u32 = FS_IMMUTABLE_FL
    | FS_APPEND_FL
    | FS_NODUMP_FL
    | FS_NOATIME_FL
    | FS_SYNC_FL
    | FS_DIRSYNC_FL
    | FS_EXTENT_FL
    | FS_INDEX_FL
    | FS_HUGE_FILE_FL;

/// The subset of [`INODE_FL_VISIBLE`] a caller may change, and the whole of what
/// this kernel *enforces*.
///
/// The three the driver owns are visible and not modifiable, which is ext4's own
/// split (`EXT4_FL_USER_VISIBLE` against `EXT4_FL_USER_MODIFIABLE`) and for the
/// same reason: clearing `FS_EXTENT_FL` on a file whose blocks are an extent tree
/// does not turn the tree back into a block map, it makes the file unreadable.
/// A caller that changes one is refused rather than quietly obeyed, because a
/// silently-ignored `chattr` is a caller that stops checking.
pub const INODE_FL_MODIFIABLE: u32 =
    FS_IMMUTABLE_FL | FS_APPEND_FL | FS_NODUMP_FL | FS_NOATIME_FL | FS_SYNC_FL | FS_DIRSYNC_FL;

/// The inode's attribute flags, or zero for a filesystem that has none.
///
/// A filesystem with no `fileattr` half - procfs, sysfs, a pipe - refuses
/// `GETFLAGS`, which is the honest answer, and it also has no flags for the
/// checks below to police. This is the one place that difference is spelled.
pub fn flags_of(inode: &Arc<dyn Inode>) -> u32 {
    inode.flags().unwrap_or(0)
}

/// Whether `inode` is immutable.
pub fn is_immutable(inode: &Arc<dyn Inode>) -> bool {
    flags_of(inode) & FS_IMMUTABLE_FL != 0
}

/// Whether `inode` may only be written at its end.
pub fn is_append_only(inode: &Arc<dyn Inode>) -> bool {
    flags_of(inode) & FS_APPEND_FL != 0
}

/// Whether the running process may change `inode`'s contents or metadata at all.
///
/// One check for both, because Linux's `IMMUTABLE` covers both and a single
/// helper is how they stay in step: `chmod` on an immutable file is refused for
/// the same reason a write to it is, and a kernel that policed only the write
/// would let the file's *meaning* be changed out from under the flag that
/// protects it. There is no capability carve-out, either - `CAP_LINUX_IMMUTABLE`
/// is what *clears the flag*, and a process that holds it has the way out
/// anybody else would need to be given. `chattr(1)`'s own words are "most of the
/// metadata cannot be modified", and the way to unprotect a file is to unprotect
/// it.
pub fn may_modify(inode: &Arc<dyn Inode>) -> VfsResult<()> {
    if is_immutable(inode) {
        return Err(VfsError::NotPermitted);
    }
    Ok(())
}

/// Whether the running process may write `inode`'s *contents*: Linux's
/// `may_write` - the flag question first, then the triads' write bit. A
/// caller that means "replace what this name holds" (`bind(2)` retiring a
/// stale socket file, `truncate(2)` on an open descriptor) asks this and gets
/// Linux's own order of refusal: `EACCES` from the bits, `EPERM` from the
/// flags. The DAC half goes through [`may_as`], so root's override reads the
/// stored mode exactly as every other check does.
pub fn may_write(inode: &Arc<dyn Inode>) -> VfsResult<()> {
    may_modify(inode)?;
    may_as(current_caller(), inode, W_OK)
}

/// Whether the running process may change `inode`'s *extent*: cut it short or
/// lengthen it, remove it, or give it another name.
///
/// A stricter question than [`may_modify`], and the difference between the two
/// flags that this kernel honours. An append-only file may be added to and not
/// cut back, may not be removed and may not be hard-linked a second time - so
/// both flags refuse all four - while only `IMMUTABLE` reaches the metadata.
/// That is `chattr(1)`'s own split: it says of `a` that the file "can only be
/// opened in append mode for writing", and of `i` that "most of the metadata
/// cannot be modified". Linux spells the same two rules as `may_delete`,
/// `may_linkat` and the truncating half of `setattr_prepare`; this is all of
/// them because all of them are one question.
pub fn may_alter(inode: &Arc<dyn Inode>) -> VfsResult<()> {
    if is_immutable(inode) || is_append_only(inode) {
        return Err(VfsError::NotPermitted);
    }
    Ok(())
}

/// What a filesystem should store when a caller asks to move an inode's flags
/// from `old` to `new`, or the refusal that stands in its place.
///
/// One rule for every filesystem that keeps flags, because it is Linux's and not
/// any driver's: a bit outside what this kernel can hold is `EOPNOTSUPP` - "this
/// filesystem cannot do that", the answer `chattr` prints and the one that sends
/// the caller to its fallback - and a *change* to a bit the filesystem owns
/// (`owned`: the extent tree, the directory index, the block-counting unit) is
/// refused rather than quietly ignored, because a caller whose `chattr` appeared
/// to work and did nothing stops checking.
///
/// The returned word carries the owned bits over as they stand, so a filesystem
/// cannot lose its layout by trusting the caller's argument.
///
/// ```
/// use mpos::vfs::{FS_APPEND_FL, FS_EXTENT_FL, FS_IMMUTABLE_FL, apply_flag_change};
///
/// // Setting a modifiable bit is accepted, and comes back in the stored word.
/// assert_eq!(apply_flag_change(0, FS_IMMUTABLE_FL, 0), Ok(FS_IMMUTABLE_FL));
/// // Clearing it works the same way - old had it, new does not.
/// assert_eq!(apply_flag_change(FS_APPEND_FL, 0, 0), Ok(0));
/// // A bit this kernel cannot hold is refused - EOPNOTSUPP, the answer chattr
/// // prints and the one that sends the caller to its fallback.
/// assert!(apply_flag_change(0, 1 << 30, 0).is_err());
/// // A *change* to an owned bit is refused rather than quietly ignored: a
/// // caller trying to set or clear the extent tree gets the refusal. Note the
/// // rule's shape - it compares old against new, so a caller that merely
/// // repeats an owned bit it already had passes the gate (last line below).
/// assert!(apply_flag_change(0, FS_EXTENT_FL, FS_EXTENT_FL).is_err());
/// assert!(apply_flag_change(FS_EXTENT_FL, 0, FS_EXTENT_FL).is_err());
/// // The carry-over only shows when the new word simply omits what was never
/// // asked about: the old un-modifiable half survives into the stored word
/// // even though `new` did not name it.
/// assert_eq!(
///     apply_flag_change(FS_EXTENT_FL, FS_IMMUTABLE_FL, 0),
///     Ok(FS_EXTENT_FL | FS_IMMUTABLE_FL)
/// );
/// ```
pub fn apply_flag_change(old: u32, new: u32, owned: u32) -> VfsResult<u32> {
    if new & !(INODE_FL_MODIFIABLE | owned) != 0 {
        return Err(VfsError::Unsupported);
    }
    if (old ^ new) & owned != 0 {
        return Err(VfsError::Unsupported);
    }
    Ok((old & !INODE_FL_MODIFIABLE) | (new & INODE_FL_MODIFIABLE))
}

/// Whether `mode`, owned by `owner`, lets `me` do `want` - where `want` is the
/// same bit set `open(2)` uses: 4 read, 2 write, 1 execute.
///
/// The triad comparison alone: whether the filesystem keeps a mode at all is
/// [`Inode::keeps_modes`], which the callers below ask first. A `mode` of zero
/// here means every triad is empty and nothing is permitted, which is what
/// `chmod 000` means. `groups` is the caller's supplementary group list, so the
/// group triad applies when the node's gid is any of them - not just the
/// effective gid - the way Linux matches membership.
fn permitted(mode: u32, owner: (u32, u32), want: u32, me: (u32, u32), groups: &[u32]) -> bool {
    let bits = if me.0 == owner.0 {
        (mode >> 6) & 7
    } else if me.1 == owner.1 || groups.contains(&owner.1) {
        (mode >> 3) & 7
    } else {
        mode & 7
    };
    bits & want == want
}

/// The root override: uid 0 is checked by Linux's `CAP_DAC_OVERRIDE` shape
/// rather than passed outright.
///
/// Linux folds this into `capable(CAP_DAC_OVERRIDE)` in `fs/namei.c`: read or
/// write passes when *any* triad carries the bit, execute only when some
/// execute bit exists at all - so `access(X_OK)` on a `0644` file is `EACCES`
/// even for the superuser. mpos used to drop that exception, on the reasoning
/// that a single-user image whose root does the packaging has no use for a
/// check that can tell it "you may not run this". A distribution's tree
/// The capabilities a permission check consults, each asked of the user
/// namespace the **node's** filesystem belongs to.
///
/// Linux spells this `capable_wrt_inode_uidgid(idmap, inode, cap)`, and it is
/// the reason a check is not simply "is the caller root": the answer turns on
/// the *file's* filesystem's namespace, so a caller whose credentials are
/// scoped to a child user namespace is refused a node the machine's root owns -
/// measured, and the sharpest answer in the table below. Every filesystem here
/// was made by the machine's root, so that namespace is the initial one, which
/// is [`Credentials::capable`](crate::cred::Credentials::capable); a filesystem
/// made by another namespace's owner would need the scoped question §5.2 names.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Overrides {
    /// `CAP_CHOWN` (0), which a `chown` naming another owner asks.
    pub chown: bool,
    /// `CAP_DAC_OVERRIDE` (1).
    pub dac_override: bool,
    /// `CAP_DAC_READ_SEARCH` (2).
    pub dac_read_search: bool,
    /// `CAP_FOWNER` (3), which the sticky-bit rule and the owner-shaped calls
    /// ask.
    pub fowner: bool,
    /// `CAP_FSETID` (4), which decides whether a `chmod` keeps the
    /// set-group-id bit.
    pub fsetid: bool,
}

impl Overrides {
    /// A caller holding none of them - what a filesystem that keeps no modes is
    /// not policed by, and what a user-space test asks about the triads with.
    pub const NONE: Overrides = Overrides {
        chown: false,
        dac_override: false,
        dac_read_search: false,
        fowner: false,
        fsetid: false,
    };
    /// The machine's root's whole set: the state a fresh process starts in,
    /// where no capability has been lowered.
    pub const ALL: Overrides = Overrides {
        chown: true,
        dac_override: true,
        dac_read_search: true,
        fowner: true,
        fsetid: true,
    };

    /// The five a credential holds in the **initial** user namespace, which is
    /// the namespace every filesystem here belongs to.
    pub fn of(creds: &crate::cred::Credentials) -> Overrides {
        Overrides {
            chown: creds.capable(crate::cred::CAP_CHOWN),
            dac_override: creds.capable(crate::cred::CAP_DAC_OVERRIDE),
            dac_read_search: creds.capable(crate::cred::CAP_DAC_READ_SEARCH),
            fowner: creds.capable(crate::cred::CAP_FOWNER),
            fsetid: creds.capable(crate::cred::CAP_FSETID),
        }
    }
}

/// Who the caller is, as the permission checks see it.
///
/// The ids are a parameter rather than something read here because the `access`
/// calls disagree about which pair to use: `access(2)` asks about the **real**
/// ids - "would *this user* be able to" - while `faccessat2` with `AT_EACCESS`
/// asks about the effective ones. The overrides are one fact about the caller
/// either way, because Linux's `capable()` reads `current_cred()` whatever ids
/// the door chose.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Caller {
    pub uid: u32,
    pub gid: u32,
    pub overrides: Overrides,
}

impl Caller {
    /// A caller holding none of the overrides: the triads alone.
    pub const fn ids(uid: u32, gid: u32) -> Caller {
        Caller {
            uid,
            gid,
            overrides: Overrides::NONE,
        }
    }

    /// The machine's root: uid 0 and the whole set, which is what a fresh
    /// process starts in and what every payload test runs as.
    pub const fn root() -> Caller {
        Caller {
            uid: 0,
            gid: 0,
            overrides: Overrides::ALL,
        }
    }
}

/// The permission bits the checks may conclude from `inode`'s mode word.
///
/// A filesystem that keeps modes stores the low twelve bits and nothing
/// else - ext4 masks its on-disk word, devtmpfs' `NodePerms` holds a plain
/// number - so a zero there *is* `chmod 000`: every triad empty, which is a
/// statement about the triads and not about a capability. A filesystem that
/// keeps no modes answers zero for a different reason - it has no permissions
/// for a check to conclude anything about - and [`may_as`] passes those nodes
/// untouched; refusing them would invent permissions nobody set. The tell is
/// `keeps_modes()`, not the number: the same word means two things, and a check
/// cannot tell them apart by looking at it.
pub fn effective_mode(inode: &Arc<dyn Inode>) -> u32 {
    inode.mode()
}

/// Whether the caller's capabilities override the triads for `want` on `node`.
///
/// Linux's `generic_permission` after the triad comparison failed, measured
/// whole on a current host (the probe_capable_scope.sh dac probe, which
/// drops each capability from a root caller's effective set and makes the same
/// calls against mode `0000` and `0444` fixtures):
///
/// ```text
///                                   whole set   -OVERRIDE  -READ_SEARCH  -both
/// read   a 0000 file                    0        EACCES        0        EACCES
/// write  a 0444 file                    0        EACCES        0        EACCES
/// access(R_OK) on a 0000 file           0            0         0        EACCES
/// access(R_OK|W_OK) on a 0000 file      0            0         0        EACCES
/// access(X_OK) on a 0000 file        EACCES       EACCES    EACCES      EACCES
/// access(X_OK) on another's 0700 file   0        EACCES    EACCES      EACCES
/// access(X_OK) on a 0644 file        EACCES       EACCES    EACCES      EACCES
/// list   a 0000 directory               0            0         0        EACCES
/// ```
///
/// So three things are read off it, and the first is what the previous rule got
/// wrong: `CAP_DAC_OVERRIDE` grants **read and write on a non-directory
/// unconditionally** - the clause that required some triad to carry the bit is
/// gone from Linux, and a `chmod 000` file is readable and writable by a caller
/// that holds it (the row above is `0`, not `EACCES`) -
/// `CAP_DAC_READ_SEARCH` grants a **read on its own** and everything on a
/// directory but a write, and the two are separate capabilities, so a caller
/// that dropped one still has the other's answers. `X_OK` is the one kind with
/// a shape of its own: it needs an execute bit *somewhere* (`S_IXUGO`), which
/// is why the same two capabilities refuse it for a `0644` file and grant it
/// for a `0700` one, and why the compound `R_OK|W_OK|X_OK` is refused where
/// `R_OK|W_OK` is granted.
fn overrides_allow(overrides: Overrides, dir: bool, mode: u32, want: u32) -> bool {
    /// `S_IXUGO`: an execute bit in any triad.
    const ANY_EXECUTE: u32 = 0o111;
    if !(overrides.dac_override || overrides.dac_read_search) {
        return false;
    }
    if dir {
        // A directory: read and search are `READ_SEARCH`'s, a write is
        // `OVERRIDE`'s - which is Linux's split, and why an unreadable
        // directory is still passable by either capability.
        (want & W_OK == 0 && overrides.dac_read_search) || overrides.dac_override
    } else {
        // Everything else, with the execute clause: `OVERRIDE` grants read and
        // write whatever the bits are, and execute only where some execute bit
        // exists; `READ_SEARCH` then grants a read on its own.
        ((want & X_OK == 0 || mode & ANY_EXECUTE != 0) && overrides.dac_override)
            || (want == R_OK && overrides.dac_read_search)
    }
}

/// Whether `caller` may do `want` to `node`.
///
/// The tiers are Linux's, in Linux's order: a filesystem that keeps no modes is
/// not policed at all, the triads decide, and only what the triads refuse is
/// offered to the overrides ([`overrides_allow`], with the measured table).
pub fn may_as(caller: Caller, inode: &Arc<dyn Inode>, want: u32) -> VfsResult<()> {
    // A filesystem that keeps no modes is not policed: refusing would mean
    // inventing permissions for nodes nobody set any on.
    if !inode.keeps_modes() {
        return Ok(());
    }
    let mode = effective_mode(inode);
    let me = (caller.uid, caller.gid);
    let allowed = permitted(mode, inode.owner(), want, me, &current_groups())
        || overrides_allow(
            caller.overrides,
            inode.metadata().kind == NodeKind::Dir,
            mode,
            want,
        );
    if allowed {
        Ok(())
    } else {
        Err(VfsError::Access)
    }
}

/// Whether `caller` may do `want` to a node whose **word** says a mode it does
/// not keep.
///
/// [`may_as`] answers `Ok` for every node whose filesystem keeps no modes, and
/// that is right for a pipe or a procfs listing whose bits nobody set. It is
/// wrong for a node whose `0644` is a promise to the caller: procfs's
/// `/proc/sys` knobs report `0644` owned by root, and a mode that is reported
/// but not enforced would make the knob one nobody can move. Linux's own
/// answer is the `EACCES` its policed inode answers, so a handler that keeps
/// the word itself asks the triads here - the same tiers, the same overrides,
/// and the same errno - instead of asking a question the filesystem has
/// already answered "not policed".
pub fn may_by_mode(caller: Caller, mode: u32, owner: (u32, u32), want: u32) -> VfsResult<()> {
    let allowed = permitted(
        mode,
        owner,
        want,
        (caller.uid, caller.gid),
        &current_groups(),
    ) || overrides_allow(caller.overrides, false, mode, want);
    if allowed {
        Ok(())
    } else {
        Err(VfsError::Access)
    }
}

/// Whether `caller` may rewrite `node`'s **attributes**: its mode, its owner,
/// or one clock of its timestamps.
///
/// Linux's `inode_owner_or_capable`, and the question is not "is the caller
/// root". Measured whole on a current host (the probe_capable_scope.shown probe, which drops one bit at a time from a root caller against fixtures that
/// belong to uid 1000, so no row can pass on the id arm):
///
/// ```text
///                                whole set  -FOWNER  -CHOWN  -FSETID  -everything
/// chmod  0600 on another's file      0       EPERM   EPERM   EPERM     EPERM
/// chmod  0640 on my own file         0        0       0       0         0
/// chown to a uid (another's file)    0        0      EPERM    0        EPERM
/// chgrp  to a group (my own file)    0        0      EPERM    0        EPERM
/// utimensat, explicit times          0       EPERM    0       0        EPERM
/// utimensat, both clocks to *now*    0        0       0       0        EACCES
/// ```
///
/// Three things are read off it. The owner arm is the caller's **uid**, not a
/// capability - a stranger that owns the node passes every row with the whole
/// set gone. `CAP_FOWNER` stands in for that ownership, and *only* for it: a
/// root caller that dropped the bit is refused another user's file while a
/// caller that dropped `CAP_CHOWN` instead is refused the same owner change,
/// so the two are separate capabilities rather than two names for privilege.
/// And the refusal is `EPERM` - "the operation is refused for a reason the bits
/// cannot express" - where the triads' own answer is `EACCES`.
pub fn may_setattr(caller: Caller, inode: &Arc<dyn Inode>) -> VfsResult<()> {
    if caller.uid == inode.owner().0 || caller.overrides.fowner {
        Ok(())
    } else {
        Err(VfsError::NotPermitted)
    }
}

/// Whether `caller` may set a node's timestamps to **now**: the same ownership
/// question, with write permission standing in for it.
///
/// Linux splits the timestamps call in two, and this is the half that accepts
/// the triads: `utimes_common`'s null-pointer form sets `ATTR_TOUCH`, and
/// `setattr_prepare` answers it with `inode_owner_or_capable() ||
/// inode_permission(MAY_WRITE)`. So a caller may touch a file it may write even
/// when somebody else owns it - the everyday `touch` on a shared file - and the
/// refusal, when it comes, is `EACCES` (the bits' answer) rather than
/// `EPERM`. [`may_setattr`] is the other half, and the difference is visible in
/// the table there: an explicit pair of times is refused for a caller that may
/// write.
///
/// The write is asked through [`may_as`], so `CAP_DAC_OVERRIDE` reaches here as
/// it does everywhere - measured, the `-FOWNER` row above answers `0` on a
/// `0600` file for exactly that reason.
pub fn may_touch(caller: Caller, inode: &Arc<dyn Inode>) -> VfsResult<()> {
    if caller.uid == inode.owner().0 || caller.overrides.fowner {
        return Ok(());
    }
    // [`may_as`] answers "not policed" for a node that keeps no modes, which is
    // right for a read or a write - the node's handler decides those - but not
    // for the timestamps: Linux asks the *reported* word here (measured, an
    // ordinary user touching `/proc/uptime` at `0444` gets `EACCES`, not `0`),
    // so a node that reports a mode without keeping one answers this question
    // by the word it reports.
    if inode.keeps_modes() {
        may_as(caller, inode, W_OK)
    } else {
        may_by_mode(caller, inode.mode(), inode.owner(), W_OK)
    }
}

/// Whether `caller`'s groups cover `gid`, or `CAP_FSETID` stands in for them.
///
/// Linux's `in_group_or_capable`, which is what decides whether the
/// **set-group-id** bit survives a `chmod`: the bit says "run me as this
/// group", so a caller outside the group has no standing to keep it, and being
/// the file's owner does not help - measured, a root caller with this one bit
/// dropped stores `0755` where `chmod 2755` was asked for, and the same call
/// with the bit held stores `2755`. The bit is *cleared from the mode*, not
/// refused: the call succeeds and the group cannot be granted.
pub fn in_group_or_capable(caller: Caller, gid: u32) -> bool {
    caller.gid == gid || current_groups().contains(&gid) || caller.overrides.fsetid
}

/// What is left of `mode` once the two set-id bits that are an **authority**
/// have been taken away.
///
/// Both doors that take them away take them the same way - a `chown` (item
/// 40's `ATTR_KILL_SUID`/`ATTR_KILL_SGID`) and a change to the file's bytes
/// (Linux's `should_remove_suid`) - and the rule is two clauses rather than
/// one, measured on a current host (`docs/notes/probes/probe_chown_bits.c`,
/// `docs/notes/probes/probe_suid_write.c`): the set-uid bit **always** goes, even off
/// a file that carries no execute bit at all (`4644` stores `0644`), while the
/// set-group-id bit goes only where the group may execute (`6755` stores
/// `0755`, `6644` keeps its `2644`) - because a set-group-id with no group
/// execute is a mandatory locking mark and not an authority, so there is
/// nothing for anybody to take.
pub fn without_set_id(mode: u32) -> u32 {
    let mut next = mode & !S_ISUID;
    if mode & S_IXGRP != 0 {
        next &= !S_ISGID;
    }
    next
}

/// Take a node's set-id bits away, which is what changing its **bytes** costs
/// it: `CAP_FSETID` is the only thing that spares them.
///
/// Linux's `file_remove_privs`, and the reason it exists is the reason a
/// set-uid program cannot be handed to somebody by being edited in place: the
/// file's authority belongs to whoever owned it when the bytes were written,
/// and a caller that rewrites them has not been granted it. Measured whole on a
/// current host (`docs/notes/probes/probe_suid_write.c`, a root caller with one
/// capability dropped, fixtures carrying both bits):
///
/// ```text
///                                     whole set  -CAP_FSETID
/// write 1 byte to a 4755 file             4755        0755
/// write 1 byte to a 2755 file             2755        0755
/// write 0 bytes to a 4755 file            4755        4755
/// write 1 byte to another's 4666          4666        0666
/// truncate a 4755 file to 0               4755        0755
/// ftruncate a 4755 file up to 8           4755        0755
/// open a 4755 file with O_TRUNC           4755        0755
/// write 1 byte to a 2644 (no group-x)     2644        2644
/// ```
///
/// So three things beside the capability. A write that writes **nothing** costs
/// nothing - the strip is the bytes' and not the door's, which is why
/// [`File::write`](crate::vfs::file::File::write) asks it only once `n` is not
/// zero. Being the file's owner buys nothing and owning nothing costs nothing:
/// the only question is the capability, and a caller writing another user's
/// world-writable file loses the bits too. And the set-group-id-without-execute
/// shape is the same exception the other door honours.
///
/// The caller is asked *only* once the node is known to carry a bit, because
/// [`current_caller`] reads the task's whole group set and this runs on every
/// write to a file that has one.
pub fn remove_privs(inode: &Arc<dyn Inode>) {
    if !inode.keeps_modes() || inode.mode() & (S_ISUID | S_ISGID) == 0 {
        return;
    }
    remove_privs_as(inode, current_caller());
}

/// [`remove_privs`]'s rule, of a caller the caller names - which is what a
/// host unit test walks the measured table with, since a unit test has no task
/// to ask.
pub fn remove_privs_as(inode: &Arc<dyn Inode>, caller: Caller) {
    if !inode.keeps_modes() || caller.overrides.fsetid {
        return;
    }
    let mode = inode.mode();
    let next = without_set_id(mode);
    if next != mode {
        inode.set_mode(next);
        inotify::emit(inode, inotify::IN_ATTRIB, "");
        fanotify::notice_attrib(inode);
    }
}

/// The running task as the permission checks see it: the **filesystem** ids -
/// `setfsuid(2)` moves these without moving the effective pair, and Linux's
/// `inode_permission` reads them - and the overrides its credentials carry in
/// the namespace the node's filesystem belongs to ([`Overrides::of`]).
pub fn current_caller() -> Caller {
    let (uid, gid) = crate::sched::current_fs_owner();
    Caller {
        uid,
        gid,
        overrides: Overrides::of(&crate::sched::current_credentials()),
    }
}

/// The same caller, judged by a *different* id pair - what `access(2)` needs,
/// whose ids are the real ones while the capabilities it is judged by are the
/// current ones either way.
pub fn caller_as(uid: u32, gid: u32) -> Caller {
    Caller {
        uid,
        gid,
        overrides: Overrides::of(&crate::sched::current_credentials()),
    }
}

/// The group list permission checks consult: the running task's three saved
/// gids, straight from `sched` - whose host build answers the empty list a
/// kernel caller that runs as no task would. The overrides make it moot for a
/// caller that holds them either way.
fn current_groups() -> [u32; 3] {
    crate::sched::current_groups()
}

/// Whether the running process may do `want` to `node`, asked for its
/// effective ids - the check every syscall that touches a path makes.
pub fn may_access(inode: &Arc<dyn Inode>, want: u32) -> VfsResult<()> {
    let caller = current_caller();
    // A node that describes a process is read only by a caller that may
    // inspect it: Linux runs `ptrace_may_access` on `maps`/`smaps`, which are
    // `0444` and still refuse another user (`Inode::describes_task`).
    if let Some(pid) = inode.describes_task()
        && crate::sched::may_inspect(crate::sched::TaskId(pid)) == Some(false)
    {
        return Err(VfsError::Access);
    }
    if !inode.keeps_modes() && inode.mode_polices_access() {
        // A node that reports a word and keeps none, where the word is the
        // verdict (`Inode::mode_polices_access`): Linux's procfs.
        return may_by_mode(caller, inode.mode(), inode.owner(), want);
    }
    may_as(caller, inode, want)
}

/// Whether the running process may **search** `dir`: look a name up in it.
/// Execute on a directory is the permission to walk through it, and it is
/// what every path component is checked against.
pub fn may_search(dir: &Arc<dyn Inode>) -> VfsResult<()> {
    may_access(dir, X_OK)
}

/// Whether the running process may **create or remove a name** in `dir`: an
/// entry is a write to the directory, and finding where to put it is a search.
pub fn may_create_in(dir: &Arc<dyn Inode>) -> VfsResult<()> {
    // No flag check here, and that is Linux's shape rather than an omission:
    // `may_create` asks for `MAY_WRITE | MAY_EXEC` and nothing else, so a name
    // *may* be added to an append-only directory. What the flag forbids is
    // giving a name up, which is [`may_remove`]'s half - an append-only
    // directory is one that may only be added to, and both halves of that
    // sentence are load-bearing.
    may_access(dir, W_OK | X_OK)
}

/// Whether the running process may remove the name that `target` is, out of
/// the directory `parent`.
///
/// Two rules, and the second is the one that makes a shared directory
/// shareable. The caller needs **write permission on the directory**: a name
/// is an entry in it, and the file's own mode says nothing about whether its
/// entry may go - which is why `rm` on a read-only file inside a writable
/// directory succeeds, and why the check belongs here rather than on the file.
/// And when the directory is **sticky** (`/tmp`, `1777`), only the file's
/// owner, the directory's owner or root may remove it: without that half, any
/// user can delete any other user's work out of a directory everyone can
/// write, which is precisely what the bit exists to prevent.
///
/// The caller is the running process, asked for its effective ids: a filesystem
/// cannot know who is calling, and a permission check is a fact about the
/// caller, not about the node.
pub fn may_remove(parent: &Arc<dyn Inode>, target: &Arc<dyn Inode>) -> VfsResult<()> {
    // The inode's own flags first, and before the directory's: Linux's
    // `may_delete` refuses an immutable or append-only *target* whatever the
    // directory says, which is the whole of what the `i` someone set on a file
    // is supposed to mean. It is the same question [`may_alter`] answers, asked
    // here rather than at each of the callers - `unlink`, `rmdir`, and the
    // copy-and-unlink that `rename` is emulated with - so that all three refuse
    // together.
    may_alter(target)?;
    // Then the directory's own flag, and *before* the permission bits because
    // that is the order Linux's `may_delete` asks them in - an append-only
    // directory refuses the removal whether or not the caller could otherwise
    // write there, so the refusal is `EPERM` rather than `EACCES`.
    if is_append_only(parent) {
        return Err(VfsError::NotPermitted);
    }
    let caller = current_caller();
    // Write permission on the directory, through the same core every other
    // check uses - so a caller holding `CAP_DAC_OVERRIDE` passes here as
    // everywhere, and the kernel's own paths, which run as the machine's root,
    // are not refused the mount table's writes.
    may_as(caller, parent, W_OK)?;
    // The sticky half reads the directory's own mode rather than its triads,
    // so it is asked directly: the file's owner, the directory's owner, or a
    // caller holding `CAP_FOWNER` - Linux's `check_sticky`, whose last clause
    // is `capable_wrt_inode_uidgid(dir, CAP_FOWNER)` and not "is this root".
    let mode = parent.mode();
    if mode & S_ISVTX != 0
        && caller.uid != target.owner().0
        && caller.uid != parent.owner().0
        && !caller.overrides.fowner
    {
        return Err(VfsError::NotPermitted);
    }
    // And last, the one refusal that is about the *name* rather than about the
    // caller: a name a mount sits on cannot be taken away, whatever the
    // directory's bits say, because the filesystem mounted there is not the
    // entry's to give up. Linux answers `EBUSY` (`d_mountpoint`), and it is
    // Linux's *order* that puts it here rather than first: measured on a
    // current host, an unprivileged caller in a `0555` directory holding a
    // mount point reads `EACCES` for `rmdir`, `unlink` and `rename` alike, and
    // `EBUSY` only once the permission half has passed
    // (`docs/notes/probes/probe_mountpoint_doors.c` §9). Without this the name goes and
    // the mount table keeps an entry whose mount point no longer has one - the
    // ghost a `rename` onto a mount point used to leave.
    if crate::vfs::is_mount_point(target) {
        return Err(VfsError::Busy);
    }
    Ok(())
}

/// [`unlink_path`](fn.unlink_path.html) with a caller-supplied start.
///
/// The parent is resolved *without* walking through the name's own last
/// component: `unlink("/etc/hostname/x")` must answer ENOTDIR from the lookup
/// of `x`, not EACCES from searching the plain file it walked through. Linux's
/// `user_path_parent` resolves the directory and hands the final name to the
/// operation - `unlink` is an operation on the *name*, and a name is not a
/// step - so the walk stops at the directory and [`may_remove`] asks about
/// that directory alone.
pub fn unlink_opt(path: &str, start: Option<Arc<dyn Inode>>) -> VfsResult<()> {
    let (dir, name) = resolve_parent_opt(path, start)?;
    may_remove(&dir, &dir.lookup(&name)?)?;
    dir.unlink(&name)
}

/// Remove the empty directory named by `path`.
pub fn rmdir_path(path: &str) -> VfsResult<()> {
    let (parent, name) = split_parent(path)?;
    let dir = resolve(parent)?;
    may_remove(&dir, &dir.lookup(name)?)?;
    dir.rmdir(name)
}

/// [`rmdir_path`](fn.rmdir_path.html) with a caller-supplied start. See
/// [`unlink_opt`]: the name is what is being removed, so it is looked up in
/// its parent rather than walked through.
pub fn rmdir_opt(path: &str, start: Option<Arc<dyn Inode>>) -> VfsResult<()> {
    let (dir, name) = resolve_parent_opt(path, start)?;
    may_remove(&dir, &dir.lookup(&name)?)?;
    dir.rmdir(&name)
}

/// The directory `path` names its last component in, and that component's
/// name - [`Vfs::resolve_parent`] with a caller-supplied start, which is what
/// every syscall that takes a `dirfd` needs. See [`unlink_opt`] for why the
/// last component is a name and not a step.
pub fn resolve_parent_opt(
    path: &str,
    start: Option<Arc<dyn Inode>>,
) -> VfsResult<(Arc<dyn Inode>, String)> {
    match start {
        Some(dir) => mount::resolve_parent_at(path, dir),
        None => {
            let (parent, name) = split_parent(path)?;
            let parent = resolve(parent)?;
            require_directory(&parent)?;
            Ok((parent, String::from(name)))
        }
    }
}

/// A name lives *in* a directory, so the directory a make-or-remove is about
/// to act in has to be one.
///
/// Linux's walk refuses a component that cannot hold children with `ENOTDIR`
/// (`walk_component`'s `d_can_lookup`), and it asks that *before* any
/// permission - which is the whole point of the order. Without this check,
/// `bind("/etc/hostname/x")` reached `may_create_in` first and answered the
/// `EACCES` of a search through a plain file carrying no execute bit, where
/// Linux answers `ENOTDIR`: a non-directory has no children to make a name
/// among, and that is a fact about the tree rather than about the caller.
///
/// The resolver already gives `NotDir` for a non-directory in the *middle* of
/// a path; this is the same fact for the component that ends it. It is one
/// function rather than a check at each door so that every make-or-remove -
/// `unlink`, `rmdir`, `bind`, `mkdirat`, `symlink` - refuses together, the
/// way [`may_remove`] does for the permission half.
pub(crate) fn require_directory(dir: &Arc<dyn Inode>) -> VfsResult<()> {
    if dir.metadata().kind != NodeKind::Dir {
        return Err(VfsError::NotDir);
    }
    Ok(())
}

/// The next inode number for a node with no filesystem behind it.
///
/// One counter for every unnamed node the kernel makes - an eventfd, a memfd,
/// the object behind a `MAP_SHARED|MAP_ANONYMOUS` mapping, and a pipe - because
/// the number's only job is to be distinct from every other anonymous node's:
/// `fstat` reports it, the DRM identity table keys on it, and
/// `/proc/<pid>/fd` names the descriptor by it.
pub fn next_anon_ino() -> Ino {
    use core::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;

    /// A mapping's `identity` answers the device captured when the mapping was
    /// made, not the mount table: the trait method is called from `Vma::abuts`
    /// under the VMA lock, and a mount lookup there takes the task table in
    /// the opposite order to procfs and faults - the ABBA that hung the machine
    /// while alacritty mapped its GL buffers (the same cache is `FilePages`'s).
    #[test]
    fn a_mapped_inodes_identity_uses_the_device_captured_at_creation() {
        let inode = crate::vfs::ramfs::RamFs::new()
            .root()
            .create("map", NodeKind::File, None)
            .unwrap();
        let ino = inode.metadata().ino;
        let dev = crate::uevent::makedev(254, 9);
        let object = MappedInode::new(inode, Some(dev));
        assert_eq!(
            crate::mm::vma::MappedObject::identity(&*object),
            ((254, 9), ino)
        );
    }

    /// The one rule every filesystem with flags shares, and the three answers
    /// it can give.
    ///
    /// It is worth a test of its own because it is where a *silent* no-op would
    /// live: a `set_flags` that stored the word it was handed would pass every
    /// round-trip test in the tree while quietly dropping the extent bit on a
    /// file whose blocks are an extent tree - the exact shape of bug the
    /// conventions call the worst thing this codebase can do.
    #[test]
    fn a_flag_change_is_kept_refused_or_ignored_by_rule() {
        // A change within the modifiable set is kept, whole.
        assert_eq!(
            apply_flag_change(0, FS_NODUMP_FL | FS_NOATIME_FL, 0),
            Ok(FS_NODUMP_FL | FS_NOATIME_FL)
        );
        // One that clears a flag clears it.
        assert_eq!(apply_flag_change(FS_IMMUTABLE_FL, 0, 0), Ok(0));
        // A bit this kernel cannot keep is refused, and the caller is told
        // rather than obeyed.
        assert_eq!(
            apply_flag_change(0, FS_COMPR_FL, 0),
            Err(VfsError::Unsupported)
        );
        // A change to a bit the filesystem owns is refused too - `owned` here
        // standing in for ext4's extent, index and huge-file bits.
        const OWNED: u32 = FS_EXTENT_FL | FS_INDEX_FL | FS_HUGE_FILE_FL;
        assert_eq!(
            apply_flag_change(FS_EXTENT_FL, 0, OWNED),
            Err(VfsError::Unsupported),
            "clearing the extent bit would not make the file a block map"
        );
        // Passing an owned bit back unchanged is not a change, and is what
        // every `chattr` does - it reads the word, edits one bit, writes the
        // whole word back - so it has to be allowed.
        assert_eq!(
            apply_flag_change(FS_EXTENT_FL, FS_EXTENT_FL | FS_NODUMP_FL, OWNED),
            Ok(FS_EXTENT_FL | FS_NODUMP_FL),
            "the owned bit is carried over, not dropped"
        );
    }

    use alloc::sync::Arc;

    use super::mount::MountTable;
    use super::{NodeKind, R_OK, VfsError, W_OK, X_OK, may_as, permitted, split_parent};

    #[test]
    fn a_bare_name_is_a_name_beside_the_caller() {
        // The shape `mkdir a` uses, and the one that must not answer EINVAL:
        // with no slash there is nothing to split off, so the parent is the
        // caller's own directory and resolving `.` against its cwd finds it.
        assert_eq!(split_parent("a").ok(), Some((".", "a")));
        assert_eq!(split_parent("a/b").ok(), Some(("a", "b")));
        assert_eq!(split_parent("/a").ok(), Some(("/", "a")));
        assert_eq!(split_parent("/a/b/").ok(), Some(("/a", "b")));
        assert_eq!(split_parent("./a").ok(), Some((".", "a")));
    }

    #[test]
    fn the_last_name_cannot_be_a_directory_that_already_exists() {
        // `.` and `..` name directories, not entries to make or remove. A path
        // that ends in one is asking to create or delete a directory by
        // accident, so it is refused rather than resolved to something.
        assert_eq!(split_parent(".").err(), Some(VfsError::Invalid));
        assert_eq!(split_parent("..").err(), Some(VfsError::Invalid));
        assert_eq!(split_parent("/a/.").err(), Some(VfsError::Invalid));
        assert_eq!(split_parent("/").err(), Some(VfsError::Invalid));
        // An empty path is the different case: it names nothing at all, and
        // "nothing there" is what ENOENT means. Linux answers ENOENT for it -
        // and a tracer's startup probe rests on that, checking `chdir("")` for
        // -ENOENT to decide whether this kernel reports syscall results honestly.
        assert_eq!(split_parent("").err(), Some(VfsError::NoEntry));
    }

    #[test]
    fn a_relative_path_resolves_from_the_directory_it_is_given() {
        // The two birth modes asserted below are the process-global mask's
        // answer, so this takes its turn with the test that sets one.
        let _lock = crate::sched::test_lock::take();
        let vfs = MountTable::new();
        let fs = crate::vfs::ramfs::RamFs::new();
        vfs.mount_root(fs.clone());
        let root = vfs.resolve("/").unwrap();
        let here = root.create("here", NodeKind::Dir, None).unwrap();
        let sub = here.create("sub", NodeKind::Dir, None).unwrap();
        let inside = here.create("f", NodeKind::File, None).unwrap();
        // The fixture's own root is a filesystem built before any create ran,
        // so it keeps no mode and stands outside the check. This test walks
        // *out* of directories - `..` asks their search bit on the way, and a
        // trailing one climbs to the parent by searching the tree from that
        // root - so give the tree the traversable bits a real one arrives
        // with; without them every climb below reads Access from the birth
        // mode this fixture never set.
        here.set_mode(0o755);
        sub.set_mode(0o755);
        root.set_mode(0o755);
        // And say what the birth mode is, counterfactually: a created node
        // now carries its kind's default minus the mask, so a directory made
        // through `create` needs nothing said about it to be walked through.
        assert_eq!(here.mode(), 0o755);
        assert_eq!(inside.mode(), 0o644);

        // The same name means the same node, whether it is spelled from the
        // root or from the directory it is in.
        assert!(Arc::ptr_eq(
            &vfs.resolve_from("f", here.clone()).unwrap(),
            &inside
        ));
        assert!(Arc::ptr_eq(
            &vfs.resolve_from("./f", here.clone()).unwrap(),
            &inside
        ));
        // An absolute path ignores the start entirely, as `/` must.
        assert!(Arc::ptr_eq(
            &vfs.resolve_from("/here/f", root.clone()).unwrap(),
            &inside
        ));
        // `..` has to actually go up. This is the part an inode cannot do on
        // its own - nothing points from a directory back to its parent - so it
        // is the case that makes the resolver search rather than pop.
        assert!(Arc::ptr_eq(
            &vfs.resolve_from("../f", sub.clone()).unwrap(),
            &inside
        ));
        assert!(Arc::ptr_eq(
            &vfs.resolve_from("../..", sub.clone()).unwrap(),
            &root
        ));
        // `..` at the root stays at the root, as POSIX says.
        assert!(Arc::ptr_eq(
            &vfs.resolve_from("..", root.clone()).unwrap(),
            &root
        ));
        // A file has no `..`: an ordinary walk would have to look a name up in
        // it first, and that is ENOTDIR. Asked as the *last* component, though,
        // Linux's `link_path_walk` never looks the final name up - it hands it
        // to the operation, which is why `open("/etc/hostname/../x")` reads
        // ENOTDIR while `stat("/etc/hostname/..")` answers the parent. The
        // chain here holds only `inside`, so the pop leaves it standing; the
        // parent above a start the walk never descended from is what the
        // bounded search supplies, and the answer is the root it began at.
        //
        // The start node itself is not searched: on the machine a relative
        // path begins at a process's cwd, which is a directory by the time
        // `fchdir` put it there, and this fixture's start is a plain file with
        // no execute bit for anyone. Pinning the shape rather than the policy
        // keeps Linux's contract - the last component is never looked up -
        // without asserting anything about walking *through* a file.
        let popped = vfs.resolve_from("../elsewhere", inside.clone());
        match popped {
            Ok(node) => assert!(
                Arc::ptr_eq(&node, &root),
                "a trailing `..` from a directory cwd climbs to the parent"
            ),
            Err(VfsError::Access) => {}
            Err(e) => panic!(
                "a trailing `..` never answers {e:?}: that would be a lookup \
                 of the last component, which Linux does not perform"
            ),
        }
        // With a name after it, the walk leaves the file and reaches its
        // parent - `here`, which this fixture made traversable - and only then
        // looks the trailing name up. The climb is through two nodes: the
        // search of the plain start (Access, because a file carries no
        // execute bit for anyone), and with real bits on it, the ENOTDIR that
        // says a non-directory has no children to look a name in.
        assert_eq!(
            vfs.resolve_from("../elsewhere/f", inside.clone()).err(),
            Some(VfsError::Access)
        );
        inside.set_mode(0o755);
        assert_eq!(
            vfs.resolve_from("../elsewhere/f", inside).err(),
            Some(VfsError::NotDir)
        );
    }

    #[test]
    fn resolving_a_name_without_following_it_still_handles_dot() {
        // `lstat(".")` is what a directory-listing tool asks first, and it is
        // the case a parent/name split cannot express. It must answer the
        // directory itself rather than refuse.
        let vfs = MountTable::new();
        let fs = crate::vfs::ramfs::RamFs::new();
        vfs.mount_root(fs.clone());
        let root = vfs.resolve("/").unwrap();
        let here = root.create("here", NodeKind::Dir, None).unwrap();
        here.create("f", NodeKind::File, None).unwrap();

        assert!(Arc::ptr_eq(
            &vfs.resolve_no_follow(".", here.clone()).unwrap(),
            &here
        ));
        assert!(Arc::ptr_eq(
            &vfs.resolve_no_follow("..", here.clone()).unwrap(),
            &root
        ));
        // And the no-follow walk still does not follow, which is the whole
        // reason it exists.
        let link = here.symlink("link", "f").unwrap();
        assert!(Arc::ptr_eq(
            &vfs.resolve_no_follow("link", here.clone()).unwrap(),
            &link
        ));
        assert!(Arc::ptr_eq(
            &vfs.resolve_from("link", here.clone()).unwrap(),
            &here.lookup("f").unwrap()
        ));
        // A *dangling* link is the case that decides whether the no-follow walk
        // is honest: `lstat` of it answers the link, not `ENOENT` for its missing
        // target, and `open(..., O_NOFOLLOW)` answers `ELOOP` rather than
        // following into a target that is not there. Both hang on this walk
        // looking the last name up without ever reading its target - measured on
        // Linux, where `stat(symlink, AT_SYMLINK_NOFOLLOW)` on
        // `slink -> /does-not-exist` succeeds and reports `S_IFLNK`.
        let dangling = here.symlink("gone", "/nowhere").unwrap();
        assert_eq!(
            dangling.metadata().kind,
            NodeKind::Symlink,
            "the no-follow walk must reach the link, not its absent target"
        );
        assert!(Arc::ptr_eq(
            &vfs.resolve_no_follow("gone", here.clone()).unwrap(),
            &dangling
        ));
        // The following walk is the one that refuses, exactly as `stat(2)` does.
        assert_eq!(
            vfs.resolve_from("gone", here.clone()).err(),
            Some(VfsError::NoEntry)
        );
        assert_eq!(
            vfs.resolve_no_follow("missing", root).err(),
            Some(VfsError::NoEntry)
        );
    }

    /// A *relative* symlink reached through an absolute path, in a
    /// subdirectory - the shape a distribution's `libfoo.so.2 -> libfoo.so.2.78`
    /// has, and the one the resolver used to get wrong.
    ///
    /// The existing test above only resolves a relative link as the *first*
    /// component of its path (`resolve_from("link", here)`), where the link's
    /// directory is the start the walk was handed. Here the link sits two
    /// directories down an absolute path, and a relative target has to be
    /// spliced in front of the names still to walk **without** disturbing the
    /// directory the walk has already established - which is exactly the case
    /// that was unpinned.
    #[test]
    fn a_relative_link_deep_in_an_absolute_path_resolves_to_its_target() {
        let vfs = MountTable::new();
        let fs = crate::vfs::ramfs::RamFs::new();
        vfs.mount_root(fs.clone());
        let root = vfs.resolve("/").unwrap();
        let usr = root.create("usr", NodeKind::Dir, None).unwrap();
        let lib = usr.create("lib", NodeKind::Dir, None).unwrap();
        let real = lib.create("libcap.so.2.78", NodeKind::File, None).unwrap();
        lib.symlink("libcap.so.2", "libcap.so.2.78").unwrap();

        assert!(
            Arc::ptr_eq(&vfs.resolve("/usr/lib/libcap.so.2").unwrap(), &real),
            "a relative target is relative to the link's own directory"
        );
    }

    #[test]
    fn a_triad_decides_who_may_do_what() {
        // Owner (uid 7, gid 7), mode 0640: the owner reads and writes, the
        // group reads, and a stranger gets nothing.
        assert!(permitted(0o640, (7, 7), R_OK, (7, 7), &[]));
        assert!(permitted(0o640, (7, 7), W_OK, (7, 7), &[]));
        assert!(!permitted(0o640, (7, 7), X_OK, (7, 7), &[]));
        assert!(permitted(0o640, (7, 7), R_OK, (9, 7), &[]));
        assert!(!permitted(0o640, (7, 7), W_OK, (9, 7), &[]));
        assert!(!permitted(0o640, (7, 7), R_OK, (9, 9), &[]));
        // The requested set has to be covered whole: read *and* write needs
        // both bits, which is what `open(O_RDWR)` asks for.
        assert!(!permitted(0o440, (7, 7), R_OK | W_OK, (7, 7), &[]));
        assert!(permitted(0o660, (7, 7), R_OK | W_OK, (7, 7), &[]));
        // An empty mode is `chmod 000`: every triad is empty, so nothing is
        // permitted. That is a different thing from a filesystem that keeps
        // no modes at all, which is what `keeps_modes` tells apart - and why
        // the check cannot be made by looking at the number.
        assert!(!permitted(0, (7, 7), R_OK, (7, 7), &[]));
        assert!(!permitted(0, (7, 7), R_OK, (9, 9), &[]));
        // Linux matches the group triad against the supplementary groups too:
        // uid 9 is no group member by `egid` (9), but a member via the list, so
        // the group's read bit applies to it.
        assert!(permitted(0o640, (7, 7), R_OK, (9, 9), &[7]));
        assert!(!permitted(0o640, (7, 7), W_OK, (9, 9), &[7]));
    }

    #[test]
    fn may_as_answers_for_the_node_and_the_identity_it_is_given() {
        let vfs = MountTable::new();
        let fs = crate::vfs::ramfs::RamFs::new();
        vfs.mount_root(fs.clone());
        let root = vfs.resolve("/").unwrap();
        let file = root.create("f", NodeKind::File, None).unwrap();
        file.set_mode(0o600);
        file.set_owner(10, 10);

        // The owner may read it, a stranger may not. The machine's root here
        // passes because it holds the overrides, and *not* because uid 0 is an
        // exception: the same ids without them are refused (see
        // `the_dac_overrides_are_linuxs_two_capabilities_and_not_a_uid`).
        assert_eq!(may_as(Caller::ids(10, 10), &file, R_OK).ok(), Some(()));
        assert_eq!(
            may_as(Caller::ids(11, 11), &file, R_OK).err(),
            Some(VfsError::Access)
        );
        assert_eq!(may_as(Caller::root(), &file, R_OK).ok(), Some(()));
        // A node the filesystem kept no mode for is not policed. A created
        // node now *has* a birth mode, so the shape has to be said: an
        // explicit zero word means `chmod 000`, and only a filesystem that
        // answers `keeps_modes()` false stands outside the check. The test's
        // own root directory is exactly one - `RamFs::new` builds it before
        // any create runs, and its word stays unset.
        assert!(!root.keeps_modes());
        assert_eq!(
            may_as(Caller::ids(11, 11), &root, R_OK | W_OK | X_OK).ok(),
            Some(())
        );
    }

    /// The DAC override is **two capabilities** asked of the node's
    /// filesystem's namespace, and never "is the caller root".
    ///
    /// Measured on a current host with the probe_capable_scope.sh dac probe
    /// (root, each capability dropped from the effective set in turn, against
    /// mode `0000` and `0444` fixtures): `CAP_DAC_OVERRIDE` grants a read and a
    /// write on a non-directory **whatever the bits are** - the clause that
    /// required some triad to carry the bit is gone from Linux - and grants
    /// execute only where some execute bit exists; `CAP_DAC_READ_SEARCH` grants
    /// a read on its own, and everything on a directory but a write; and
    /// neither reaches a caller whose credentials are not in the file's
    /// namespace, which for every filesystem here is `Caller::ids(0, 0)` with
    /// no overrides - uid 0 and refused.
    #[test]
    fn the_dac_overrides_are_linuxs_two_capabilities_and_not_a_uid() {
        let vfs = MountTable::new();
        let fs = crate::vfs::ramfs::RamFs::new();
        vfs.mount_root(fs.clone());
        let root = vfs.resolve("/").unwrap();

        let none = Caller::ids(0, 0); // uid 0, no overrides: a caller in a child namespace
        let override_only = Caller {
            uid: 0,
            gid: 0,
            overrides: Overrides {
                dac_override: true,
                ..Overrides::NONE
            },
        };
        let search_only = Caller {
            uid: 0,
            gid: 0,
            overrides: Overrides {
                dac_read_search: true,
                ..Overrides::NONE
            },
        };

        let file = root.create("f", NodeKind::File, None).unwrap();
        file.set_mode(0o000);
        // The row that the previous rule got wrong, both ways round: a `chmod
        // 000` file is readable *and* writable to a caller holding the
        // override, and not readable to the same ids without it.
        for (want, what) in [(R_OK, "read"), (W_OK, "write"), (R_OK | W_OK, "read+write")] {
            assert_eq!(
                may_as(Caller::root(), &file, want).ok(),
                Some(()),
                "the machine's root {what}s a 0000 file"
            );
            assert_eq!(
                may_as(override_only, &file, want).ok(),
                Some(()),
                "CAP_DAC_OVERRIDE alone {what}s it"
            );
            assert_eq!(
                may_as(none, &file, want).err(),
                Some(VfsError::Access),
                "uid 0 without it does not"
            );
        }
        // And the execute clause is the one kind with a shape of its own: no
        // execute bit anywhere, so neither capability reaches it - which is
        // what `access(X_OK)` on a 0644 file gets as root too.
        assert_eq!(
            may_as(Caller::root(), &file, X_OK).err(),
            Some(VfsError::Access)
        );
        assert_eq!(
            may_as(Caller::root(), &file, R_OK | W_OK | X_OK).err(),
            Some(VfsError::Access),
            "and the compound mask that includes it"
        );
        file.set_mode(0o100); // another user's --x
        assert_eq!(
            may_as(Caller::root(), &file, X_OK).ok(),
            Some(()),
            "one execute bit anywhere is enough for the override"
        );

        // `CAP_DAC_READ_SEARCH` is the read half: a read on its own, and on a
        // directory everything but a write.
        let unreadable = root.create("u", NodeKind::File, None).unwrap();
        unreadable.set_mode(0o000);
        assert_eq!(may_as(search_only, &unreadable, R_OK).ok(), Some(()));
        assert_eq!(
            may_as(search_only, &unreadable, R_OK | W_OK).err(),
            Some(VfsError::Access)
        );
        assert_eq!(
            may_as(search_only, &unreadable, W_OK).err(),
            Some(VfsError::Access)
        );
        let dir = root.create("d", NodeKind::Dir, None).unwrap();
        dir.set_mode(0o000);
        assert_eq!(
            may_as(search_only, &dir, X_OK).ok(),
            Some(()),
            "a directory is searchable by READ_SEARCH alone"
        );
        assert_eq!(may_as(search_only, &dir, R_OK).ok(), Some(()));
        assert_eq!(
            may_as(search_only, &dir, W_OK).err(),
            Some(VfsError::Access)
        );
        assert_eq!(
            may_as(override_only, &dir, W_OK | X_OK).ok(),
            Some(()),
            "and a write on one is the override's"
        );
        assert_eq!(may_as(none, &dir, X_OK).err(), Some(VfsError::Access));

        // The triads still have the first word, and they are what answers when
        // the overrides are not held at all: a stranger's read of a file its
        // owner may read.
        let owned = root.create("o", NodeKind::File, None).unwrap();
        owned.set_mode(0o600);
        owned.set_owner(10, 10);
        assert_eq!(may_as(Caller::ids(10, 10), &owned, R_OK).ok(), Some(()));
        assert_eq!(
            may_as(Caller::ids(11, 11), &owned, R_OK).err(),
            Some(VfsError::Access)
        );
        assert_eq!(
            may_as(none, &owned, R_OK).err(),
            Some(VfsError::Access),
            "and uid 0 with no overrides is a stranger to it too"
        );
    }

    /// The owner-shaped questions are a capability and the node's own uid, and
    /// the two timestamps forms are two different questions.
    ///
    /// Measured on a current host with the probe_capable_scope.sh own probe
    /// (root, each capability dropped in turn, against fixtures owned by uid
    /// 1000): `CAP_FOWNER` - not the uid `0` - is what stands in for owning a
    /// node, `CAP_FSETID` - not the uid `0` - is what stands in for being in
    /// its group, an explicit pair of times is refused `EPERM` where write
    /// permission buys nothing, and the `now` form is refused `EACCES` where
    /// write permission does buy the call.
    #[test]
    fn the_owner_shaped_questions_are_a_capability_and_not_the_uid() {
        let vfs = MountTable::new();
        let fs = crate::vfs::ramfs::RamFs::new();
        vfs.mount_root(fs.clone());
        let root = vfs.resolve("/").unwrap();

        let fowner = Caller {
            uid: 0,
            gid: 0,
            overrides: Overrides {
                fowner: true,
                ..Overrides::NONE
            },
        };
        let fsetid = Caller {
            uid: 0,
            gid: 0,
            overrides: Overrides {
                fsetid: true,
                ..Overrides::NONE
            },
        };

        let owned = root.create("o", NodeKind::File, None).unwrap();
        owned.set_mode(0o600);
        owned.set_owner(10, 10);
        // The owner's arm is the uid, and it holds with the whole set gone.
        assert_eq!(may_setattr(Caller::ids(10, 10), &owned).ok(), Some(()));
        // A stranger's refusal is `EPERM` - "the operation is refused for a
        // reason the bits cannot express" - and not the triads' `EACCES`.
        assert_eq!(
            may_setattr(Caller::ids(11, 11), &owned).err(),
            Some(VfsError::NotPermitted)
        );
        // The capability stands in for the ownership, and *only* for it: uid 0
        // without the bit is exactly as refused as uid 11.
        assert_eq!(may_setattr(fowner, &owned).ok(), Some(()));
        assert_eq!(
            may_setattr(Caller::ids(0, 0), &owned).err(),
            Some(VfsError::NotPermitted),
            "uid 0 without CAP_FOWNER is a stranger to this file"
        );

        // The `now` form of the same question accepts the triads, so its
        // refusal is the bits' `EACCES` rather than the standing's `EPERM`.
        let writable = root.create("w", NodeKind::File, None).unwrap();
        writable.set_mode(0o666);
        writable.set_owner(10, 10);
        assert_eq!(may_touch(Caller::ids(11, 11), &writable).ok(), Some(()));
        assert_eq!(may_touch(fowner, &owned).ok(), Some(()));
        assert_eq!(
            may_touch(Caller::ids(11, 11), &owned).err(),
            Some(VfsError::Access),
            "no write bit and no CAP_FOWNER: EACCES, where may_setattr says EPERM"
        );
        assert_eq!(
            may_setattr(Caller::ids(11, 11), &writable).err(),
            Some(VfsError::NotPermitted),
            "and write permission buys nothing for the explicit form"
        );
        // A read bit is not a write bit: the touch form asks for W_OK.
        writable.set_mode(0o644);
        assert_eq!(
            may_touch(Caller::ids(11, 11), &writable).err(),
            Some(VfsError::Access)
        );

        // The group half: the caller's own group, or the capability. The node's
        // group is not consulted here - that is the mode word's business - so
        // what is asked is whether *this* gid is one the caller holds.
        assert!(in_group_or_capable(Caller::ids(11, 10), 10));
        assert!(!in_group_or_capable(Caller::ids(11, 11), 10));
        assert!(in_group_or_capable(fsetid, 10));
        assert!(!in_group_or_capable(Caller::ids(0, 0), 10));
    }

    /// A change to a file's **bytes** costs it the set-id bits, and `CAP_FSETID`
    /// is the only thing that spares them.
    ///
    /// Measured on a current host with `docs/notes/probes/probe_suid_write.c` (root,
    /// the one capability dropped, fixtures carrying both bits): a one-byte
    /// write to `04755` stores `0755` and the same write with the bit held
    /// stores `04755`; a write that wrote *nothing* costs nothing; and the
    /// set-group-id that carries no group execute is a locking mark rather than
    /// an authority, so no caller's write takes it.
    #[test]
    fn a_change_to_the_bytes_costs_the_set_id_bits_and_only_fsetid_spares_them() {
        let vfs = MountTable::new();
        let fs = crate::vfs::ramfs::RamFs::new();
        vfs.mount_root(fs.clone());
        let root = vfs.resolve("/").unwrap();
        let fsetid = Caller {
            uid: 0,
            gid: 0,
            overrides: Overrides {
                fsetid: true,
                ..Overrides::NONE
            },
        };
        let nobody = Caller::ids(0, 0);

        // Both bits, with group execute: the ordinary case, and the one the
        // whole rule exists for.
        let both = root.create("b", NodeKind::File, None).unwrap();
        both.set_owner(0, 3000);
        both.set_mode(0o6755);
        remove_privs_as(&both, nobody);
        assert_eq!(
            both.mode(),
            0o0755,
            "writing a set-uid file without CAP_FSETID takes both bits"
        );
        both.set_mode(0o6755);
        remove_privs_as(&both, fsetid);
        assert_eq!(both.mode(), 0o6755, "and the capability spares them");

        // A set-uid with no execute bit at all: still an authority, still gone.
        let suid = root.create("s", NodeKind::File, None).unwrap();
        suid.set_mode(0o4644);
        remove_privs_as(&suid, nobody);
        assert_eq!(suid.mode(), 0o0644);

        // A set-group-id with no group execute: a locking mark, and nobody's
        // to take.
        let mark = root.create("m", NodeKind::File, None).unwrap();
        mark.set_owner(0, 3000);
        mark.set_mode(0o2644);
        remove_privs_as(&mark, nobody);
        assert_eq!(mark.mode(), 0o2644, "a locking mark is not an authority");

        // A filesystem that keeps no modes is not asked, as everywhere else:
        // `RamFs::new`'s own root is one, and nothing is taken from a node that
        // had nothing to take.
        assert!(!root.keeps_modes());
        remove_privs_as(&root, nobody);
        assert_eq!(root.mode(), 0);
    }
}

// The one caller is the machine's `renameat2`; the host build has the tests and
// no syscall layer, so the three are dead there by construction - hence the
// same-line allow on each.
#[cfg_attr(not(target_os = "none"), allow(dead_code))] // only the machine's renameat2 calls this
pub(crate) fn subtree_contains(ancestor: &Arc<dyn Inode>, node: &Arc<dyn Inode>) -> bool {
    // Linux's `is_subdir` walks **up** from the destination: the answer is a
    // property of the destination's ancestor chain, not of the source's
    // contents, so a large source costs nothing. `..` is the parent on a format
    // that keeps the edge (ext4 writes it), and the inode cache hands back one
    // handle per incarnation, so `Arc::ptr_eq` is the dentry comparison.
    //
    // A format that does not keep `..` (ramfs's entries are just its children)
    // falls back to walking the source downward. That is the shape the first fix
    // replaced - it is O(tree), and its visit bound used to answer "contains"
    // for a tree bigger than the bound, which is what refused renaming rustup's
    // documentation (§3.35) - so the bound is now far past any tree a sweep or
    // an install builds (65536 directories) and only exhaustion, a cycle or a
    // pathological tree reaches it.
    if let Some(answer) = subtree_reached_upward(ancestor, node) {
        return answer;
    }
    subtree_contains_downward(ancestor, node)
}

#[cfg_attr(not(target_os = "none"), allow(dead_code))] // reached only through subtree_contains
/// Whether `ancestor` is on `node`'s `..` chain: `Some(true)` reached it,
/// `Some(false)` reached the root without it, `None` when the format has no
/// `..` name to follow.
fn subtree_reached_upward(ancestor: &Arc<dyn Inode>, node: &Arc<dyn Inode>) -> Option<bool> {
    let mut current = node.clone();
    for _ in 0..4096 {
        if Arc::ptr_eq(&current, ancestor) {
            return Some(true);
        }
        let parent = current.lookup("..").ok()?;
        if Arc::ptr_eq(&parent, &current) {
            // The root names itself as its own parent: the chain is exhausted.
            return Some(false);
        }
        current = parent;
    }
    // Deeper than any path this kernel can serve: refuse rather than allow a
    // move that might detach a subtree.
    Some(true)
}

#[cfg_attr(not(target_os = "none"), allow(dead_code))] // reached only through subtree_contains
/// [`subtree_reached_upward`] for a format without `..`: visit the source's
/// directories. Bounded, and the bound answers "contains" so a tree too large to
/// check is refused rather than allowed.
fn subtree_contains_downward(ancestor: &Arc<dyn Inode>, node: &Arc<dyn Inode>) -> bool {
    const VISITS_MAX: usize = 65536;
    let mut queue: alloc::collections::VecDeque<Arc<dyn Inode>> =
        alloc::collections::VecDeque::from([ancestor.clone()]);
    let mut visits = 0usize;
    while let Some(dir) = queue.pop_front() {
        if Arc::ptr_eq(&dir, node) {
            return true;
        }
        visits += 1;
        if visits > VISITS_MAX {
            return true;
        }
        let Ok(entries) = dir.read_dir() else {
            continue;
        };
        for (name, kind) in entries {
            if name == "." || name == ".." || kind != NodeKind::Dir {
                continue;
            }
            if let Ok(child) = dir.lookup(&name) {
                queue.push_back(child);
            }
        }
    }
    false
}
