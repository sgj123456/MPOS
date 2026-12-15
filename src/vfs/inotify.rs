//! `inotify(7)`: the filesystem's news, delivered through a descriptor.
//!
//! A daemon that must notice a file appearing in `/dev`, a config file
//! being rewritten, or a unit directory changing has one tool for the
//! question: an inotify descriptor carrying watches, each naming one inode
//! and the events on it worth reporting. `mdev`/`udev` build their entire
//! existence on it, `dbus` watches its socket directories, and anything
//! that "re-reads config on change" reaches for nothing else. Without it
//! those programs fall back to polling the tree with `stat` - which is
//! exactly what `inotify` replaced.
//!
//! The shape is one queue per descriptor and one global registry from
//! `(dev, ino)` to the watches interested in it. A VFS mutation calls
//! [`emit`] after it has succeeded; the registry fans the event out to
//! every matching watch, each instance appends one wire-encoded record and
//! wakes its readers. Watches hold their instance weakly and the watched
//! inode not at all - `(dev, ino)` is the whole identity, the same key the
//! lock table uses (`src/vfs/locks.rs`), so a deleted file pins nothing.
//!
//! [`IN_ACCESS`] is emitted now, by the read doors rather than by the VFS
//! itself: an `IN_ACCESS` is one per successful read-family or copy call
//! that moved bytes - `read`/`pread`/`readv`/`preadv`/`preadv2`, and the
//! three copy doors `sendfile`/`copy_file_range`/`splice` - which is
//! Linux's `fsnotify_access`. The reason it sits at those doors and not
//! inside `File::read` is that the kernel's own readers (`read_file`, the
//! `execve` ELF load) reach `File::read` too and Linux's `kernel_read` does
//! not report, so the syscall boundary is the honest one. (The entry this
//! replaces said the read path did not bump atime, so the event would be
//! half a lie; the ext4 read path has since grown the `relatime` bump, and
//! a read *is* an access whatever the inode's stored time then says.)
//!
//! [`IN_MODIFY`] rides the same rule on the write side. The scalar
//! `write`/`pwrite` doors reach `File::write`, which reports; the vectored
//! and copy doors write their call in pieces and report the one event from
//! the syscall layer instead, so a two-iovec `writev` or a three-chunk
//! `copy_file_range` is one record and not two or three - Linux's
//! `fsnotify_modify`, once per call (measured,
//! `docs/notes/probes/probe_inotify_modify.c`).
//!
//! The deliberate departures from Linux that remain, each visible from
//! userland: `IN_UNMOUNT` is not emitted (unmount does not track watches; a
//! stale one simply stops matching); a watched directory's `IN_MOVE_SELF`
//! is unreachable while `renameat2` refuses directory renames; and a
//! watched *regular file* does not survive a rename here - this kernel's
//! rename copies the body into a fresh inode, so the old watch is retired
//! with `IN_DELETE_SELF` then `IN_IGNORED` where Linux hands the travelling
//! watch `IN_MOVE_SELF` and keeps it live on the same inode. A rename that
//! replaces a name reports what Linux reports - one `IN_MOVED_FROM` +
//! `IN_MOVED_TO` pair on one cookie, and *no* `IN_DELETE` for the name that
//! went, because a replace is one move and not a delete plus a create - and
//! the replaced inode's own watch is retired the same way a delete retires
//! it (measured against Linux 7.2.14: `docs/notes/probes/probe_inotify_rename.c`).
//! `IN_EXCL_UNLINK` is honoured at the unlink boundary itself - the one
//! moment the question has an answer without hunting the tree for names.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use crate::sync::spin::RefLock;

use super::{Ino, Inode, Metadata, NodeKind, Ready, VfsError, VfsResult};

// ---------------------------------------------------------------------------
// The ABI: event bits, watch flags, and the record layout
// ---------------------------------------------------------------------------

/// The event bits, `linux/inotify.h`. Values, not just names: a caller may
/// hard-code them, and `IN_ALL_EVENTS` is the sum Linux spells.
pub const IN_ACCESS: u32 = 0x0000_0001;
pub const IN_MODIFY: u32 = 0x0000_0002;
pub const IN_ATTRIB: u32 = 0x0000_0004;
pub const IN_CLOSE_WRITE: u32 = 0x0000_0008;
pub const IN_CLOSE_NOWRITE: u32 = 0x0000_0010;
pub const IN_OPEN: u32 = 0x0000_0020;
pub const IN_MOVED_FROM: u32 = 0x0000_0040;
pub const IN_MOVED_TO: u32 = 0x0000_0080;
pub const IN_CREATE: u32 = 0x0000_0100;
pub const IN_DELETE: u32 = 0x0000_0200;
pub const IN_DELETE_SELF: u32 = 0x0000_0400;
pub const IN_MOVE_SELF: u32 = 0x0000_0800;
/// The synthetic reports: a queue that dropped events, a watch that died.
pub const IN_Q_OVERFLOW: u32 = 0x0000_4000;
pub const IN_IGNORED: u32 = 0x0000_8000;

/// `IN_CLOSE` and `IN_MOVE`, the aggregate spellings a caller masks with.
pub const IN_CLOSE: u32 = IN_CLOSE_WRITE | IN_CLOSE_NOWRITE;
pub const IN_MOVE: u32 = IN_MOVED_FROM | IN_MOVED_TO;
/// Every event bit Linux names as watchable - `0xfff`, the ACCESS..MOVE_SELF
/// span including the gaps, exactly as the header spells it.
pub const IN_ALL_EVENTS: u32 = 0x0000_0fff;

/// Watch flags accepted in `inotify_add_watch`'s mask. `IN_ISDIR` is the
/// odd one: an input meaning "only directory events", and an output bit
/// meaning "this event is about a directory".
pub const IN_ONLYDIR: u32 = 0x0100_0000;
pub const IN_DONT_FOLLOW: u32 = 0x0200_0000;
pub const IN_EXCL_UNLINK: u32 = 0x0400_0000;
pub const IN_MASK_CREATE: u32 = 0x1000_0000;
pub const IN_MASK_ADD: u32 = 0x2000_0000;
pub const IN_ISDIR: u32 = 0x4000_0000;
pub const IN_ONESHOT: u32 = 0x8000_0000;

/// Everything `inotify_add_watch`'s mask may hold.
pub const IN_ON_ALL_EVENTS: u32 = IN_ALL_EVENTS
    | IN_ONESHOT
    | IN_ONLYDIR
    | IN_DONT_FOLLOW
    | IN_EXCL_UNLINK
    | IN_MASK_ADD
    | IN_MASK_CREATE;

/// `inotify_init1`'s flags - the `O_` flags under other names, as the
/// headers spell them.
pub const IN_CLOEXEC: usize = 0o200_0000;
pub const IN_NONBLOCK: usize = 0x800;

/// One `struct inotify_event`: a 16-byte header (`wd`, `mask`, `cookie`,
/// `len`, little-endian) and then `len` bytes of name. `len` counts the
/// name, its NUL and the padding that carries the whole record to a
/// multiple of 8 - the alignment that lets a caller walk the buffer with
/// word loads.
pub const EVENT_HEADER_SIZE: usize = 16;
pub const EVENT_ALIGN: usize = 8;

/// Linux's `fs.inotify.max_queued_events` default, per descriptor.
pub const DEFAULT_MAX_QUEUED_EVENTS: usize = 16384;
/// Linux's `fs.inotify.max_user_instances` default, whole-system here: one
/// root, so the per-user and the per-system figure are the same number.
pub const DEFAULT_MAX_INSTANCES: usize = 128;
/// Linux's `fs.inotify.max_user_watches` default, whole-system for the
/// same reason as above.
pub const DEFAULT_MAX_WATCHES: usize = 8192;

/// The three ceilings are **policy**, not constants: `/proc/sys/fs/inotify`
/// reports them and a write moves them, which is how a program that needs
/// more watches than the default raises its own allowance (`chromium` writes
/// them on start-up, and `systemd`'s own defaults are 524288/1024).
///
/// Their defaults are Linux's, and each is enforced where the code below
/// reads it - the queue's cap in `push`, the instance cap in `try_new`, the
/// watch cap in `add`. A `set` to zero is Linux's own "none at all": the
/// next allocation is refused (measured on a current host,
/// the r.c probe: `max_user_watches` set to 3 makes the first
/// `inotify_add_watch` answer `ENOSPC`, and `max_user_instances` set to 1
/// makes the next `inotify_init1` answer `EMFILE`). Linux counts these per
/// **user**; this kernel counts them whole-system, which is the same figure
/// on a machine with one user - and the registry the watch cap reads is
/// system-wide (`REGISTRY`), so a program that raises the ceiling raises it
/// for every descriptor.
static MAX_QUEUED_EVENTS: AtomicUsize = AtomicUsize::new(DEFAULT_MAX_QUEUED_EVENTS);
static MAX_INSTANCES: AtomicUsize = AtomicUsize::new(DEFAULT_MAX_INSTANCES);
static MAX_WATCHES: AtomicUsize = AtomicUsize::new(DEFAULT_MAX_WATCHES);

/// The live per-descriptor queue ceiling: `fs.inotify.max_queued_events`.
pub fn max_queued_events() -> usize {
    MAX_QUEUED_EVENTS.load(Ordering::Relaxed)
}

/// Move the per-descriptor queue ceiling, from a write to the sysctl.
pub fn set_max_queued_events(count: usize) {
    MAX_QUEUED_EVENTS.store(count, Ordering::Relaxed);
}

/// The live whole-system instance ceiling: `fs.inotify.max_user_instances`.
pub fn max_instances() -> usize {
    MAX_INSTANCES.load(Ordering::Relaxed)
}

/// Move the instance ceiling, from a write to the sysctl.
pub fn set_max_instances(count: usize) {
    MAX_INSTANCES.store(count, Ordering::Relaxed);
}

/// The live watch ceiling: `fs.inotify.max_user_watches`.
pub fn max_watches() -> usize {
    MAX_WATCHES.load(Ordering::Relaxed)
}

/// Move the watch ceiling, from a write to the sysctl.
pub fn set_max_watches(count: usize) {
    MAX_WATCHES.store(count, Ordering::Relaxed);
}

/// The `wd` of a record no watch produced - the queue-overflow report.
pub const NO_WD: i32 = -1;

/// The name field a record will carry: the name, its NUL, and padding to
/// land the total record on the alignment. An empty name pads to nothing -
/// a nameless record is header-only, `len = 0`, as Linux sends it.
pub fn pad_name(name: &[u8]) -> Vec<u8> {
    if name.is_empty() {
        return Vec::new();
    }
    let with_nul = name.len() + 1;
    let padded = with_nul.next_multiple_of(EVENT_ALIGN);
    let mut out = Vec::with_capacity(padded);
    out.extend_from_slice(name);
    out.resize(padded, 0);
    out
}

/// The whole length of a record carrying `name_len` padded name bytes.
pub fn record_len(name: &[u8]) -> usize {
    EVENT_HEADER_SIZE + pad_name(name).len()
}

/// One queued event. `name` is the padded field as it goes on the wire
/// (bytes + NUL + padding), empty for a nameless record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InotifyEvent {
    pub wd: i32,
    pub mask: u32,
    pub cookie: u32,
    pub name: Vec<u8>,
}

impl InotifyEvent {
    /// The record's size on the wire.
    pub fn len(&self) -> usize {
        EVENT_HEADER_SIZE + self.name.len()
    }

    /// Whether the record is empty of a name. Kept because `len` alone
    /// answers the same question; clippy wants the pair stated.
    pub fn is_empty(&self) -> bool {
        self.name.is_empty()
    }

    /// Serialize to the wire layout the caller's buffer receives.
    pub fn write_to(&self, buf: &mut [u8]) {
        let total = self.len();
        buf[..4].copy_from_slice(&self.wd.to_ne_bytes());
        buf[4..8].copy_from_slice(&self.mask.to_ne_bytes());
        buf[8..12].copy_from_slice(&self.cookie.to_ne_bytes());
        buf[12..16].copy_from_slice(&(self.name.len() as u32).to_ne_bytes());
        buf[EVENT_HEADER_SIZE..total].copy_from_slice(&self.name);
    }
}

/// The event-matching rule, one Linux line and its whole subtlety: a watch
/// fires when its mask names one of the event's bits - or, for a directory
/// event, when the watch carries `IN_ISDIR` ("only directory events").
/// `IN_ISDIR` in a stored mask is a filter, never an event bit, so it is
/// stripped from the first test.
pub fn event_matches(watch_mask: u32, ev_mask: u32, ev_is_dir: bool) -> bool {
    (watch_mask & !IN_ISDIR & ev_mask) != 0 || (ev_is_dir && (watch_mask & IN_ISDIR) != 0)
}

// ---------------------------------------------------------------------------
// One inotify file descriptor: its queue, its watches, its readers
// ---------------------------------------------------------------------------

struct InstanceState {
    /// The queue, oldest first. A `Vec` drained from the front rather than
    /// a ring: the cap is small, the shift is memmove-cheap, and the whole
    /// queue never holds more than `MAX_QUEUED_EVENTS` records.
    queue: Vec<InotifyEvent>,
    /// Set when an event was dropped for a full queue; the single
    /// `IN_Q_OVERFLOW` record goes with it, and both clear when the record
    /// is pushed - a flood gets one report, not a flood of reports.
    dropped: bool,
    /// Tasks parked in `read_at`, plus `poll` subscribers. Woken outside
    /// the borrow, the way every producer here does it.
    waiters: Vec<crate::sched::TaskId>,
    /// This instance's live watches as `(wd, dev, ino)`, so
    /// `inotify_rm_watch` resolves a descriptor number without scanning
    /// the global registry, and a wd maps back to its key for the IGNORED
    /// bookkeeping.
    watches: Vec<(i32, u64, u64)>,
}

/// One inotify descriptor: a watch list's worth of news, queued.
pub struct InotifyInstance {
    ino: Ino,
    /// `IN_NONBLOCK` as recorded at creation; the descriptor's status word
    /// is set to match, and `fcntl` keeps the pair in step.
    nonblock: AtomicBool,
    /// The next watch descriptor to hand out. Linux's first is 1 - tools
    /// print wds and people diff them - so the counter starts there.
    next_wd: AtomicU32,
    state: RefLock<InstanceState>,
}

/// Instances that exist, for the system-wide cap. Dropped in [`Drop`], so
/// closing the last descriptor frees the slot.
static LIVE_INSTANCES: AtomicUsize = AtomicUsize::new(0);

impl InotifyInstance {
    /// A fresh instance, unbudgeted by the caller's check. `Err` when the
    /// system-wide instance cap is full - the syscall answers `EMFILE`,
    /// Linux's own refusal.
    pub fn try_new(ino: Ino, nonblock: bool) -> Option<Arc<InotifyInstance>> {
        let held = LIVE_INSTANCES.fetch_add(1, Ordering::Relaxed);
        if held >= max_instances() {
            LIVE_INSTANCES.fetch_sub(1, Ordering::Relaxed);
            return None;
        }
        Some(Arc::new(InotifyInstance {
            ino,
            nonblock: AtomicBool::new(nonblock),
            next_wd: AtomicU32::new(1),
            state: RefLock::new(InstanceState {
                queue: Vec::new(),
                dropped: false,
                waiters: Vec::new(),
                watches: Vec::new(),
            }),
        }))
    }

    pub fn nonblocking(&self) -> bool {
        self.nonblock.load(Ordering::Relaxed)
    }

    pub fn set_nonblocking(&self, on: bool) {
        self.nonblock.store(on, Ordering::Relaxed);
    }

    /// Hand out the next watch descriptor.
    fn alloc_wd(&self) -> i32 {
        self.next_wd.fetch_add(1, Ordering::Relaxed) as i32
    }

    /// The live watch count of this instance - the input to the
    /// per-instance half of the caps.
    pub fn watch_count(&self) -> usize {
        crate::sync::irq::with(|cs| self.state.borrow(cs).borrow().watches.len())
    }

    /// Append one record to the queue, minding the cap. Returns the tasks
    /// to wake (empty on the host, where the list is never filled anyway);
    /// a drop for a full queue raises the sticky overflow flag and, once,
    /// the `IN_Q_OVERFLOW` record in its place.
    fn push(&self, ev: InotifyEvent) -> Vec<crate::sched::TaskId> {
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if st.queue.len() >= max_queued_events() {
                st.dropped = true;
                // One overflow report per episode: `dropped` is raised,
                // and the record goes in only as the flag goes up. The
                // oldest unread record pays for it - the queue is capped,
                // and news that something was dropped outranks one piece
                // of news that was.
                if !st.queue.iter().any(|e| e.mask == IN_Q_OVERFLOW) {
                    st.queue.remove(0);
                    st.queue.push(InotifyEvent {
                        wd: NO_WD,
                        mask: IN_Q_OVERFLOW,
                        cookie: 0,
                        name: Vec::new(),
                    });
                }
            } else {
                if ev.mask != IN_Q_OVERFLOW {
                    st.dropped = false;
                }
                st.queue.push(ev);
            }
            st.waiters.clone()
        })
    }

    /// Take as many whole records as the buffer holds. A record that does
    /// not fit stays queued for the next read - a partially delivered
    /// record is undeliverable to a caller's parser.
    fn drain_records(&self, buf: &mut [u8]) -> usize {
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            let mut written = 0;
            while let Some(front) = st.queue.first() {
                let len = front.len();
                if written + len > buf.len() {
                    break;
                }
                front.write_to(&mut buf[written..written + len]);
                written += len;
                st.queue.remove(0);
            }
            written
        })
    }

    /// Whether a read would answer something right now.
    fn pending(&self) -> bool {
        crate::sync::irq::with(|cs| !self.state.borrow(cs).borrow().queue.is_empty())
    }

    /// `inotify_add_watch`'s per-instance bookkeeping: the wd to return
    /// for a key this instance already watches, if any.
    pub fn existing_wd(&self, key: (u64, u64)) -> Option<i32> {
        crate::sync::irq::with(|cs| {
            self.state
                .borrow(cs)
                .borrow()
                .watches
                .iter()
                .find(|(_, dev, ino)| (*dev, *ino) == key)
                .map(|(wd, _, _)| *wd)
        })
    }

    /// Record a new watch's wd for this instance.
    pub fn record_wd(&self, wd: i32, key: (u64, u64)) {
        crate::sync::irq::with(|cs| {
            self.state
                .borrow(cs)
                .borrow_mut()
                .watches
                .push((wd, key.0, key.1));
        });
    }

    /// Forget a watch by wd, answering its key. Used by `inotify_rm_watch`
    /// and by the registry's death sweep.
    pub fn forget_wd(&self, wd: i32) -> Option<(u64, u64)> {
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            let at = st.watches.iter().position(|(w, _, _)| *w == wd)?;
            let (_, dev, ino) = st.watches.remove(at);
            Some((dev, ino))
        })
    }

    /// Push a record and wake whoever was waiting for news. The wake loop
    /// is outside every borrow, the pipe/eventfd way: waking may retake
    /// locks a producer could be holding.
    pub fn deliver(&self, ev: InotifyEvent) {
        #[cfg(target_os = "none")]
        for id in self.push(ev) {
            crate::sched::wake(id);
        }
        #[cfg(not(target_os = "none"))]
        {
            self.push(ev);
        }
    }
}

impl Drop for InotifyInstance {
    fn drop(&mut self) {
        LIVE_INSTANCES.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Inode for InotifyInstance {
    /// A queue has no position: `lseek(2)` on an inotify fd is `ESPIPE`.
    fn seekable(&self) -> bool {
        false
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: 0x9000_0000 + self.ino,
            kind: NodeKind::Anon { mode: 0o600 },
            size: 0,
        }
    }

    /// Linux's name for the descriptor in `/proc/<pid>/fd` (measured,
    /// `docs/notes/probes/probe_anon_fd_stat.c`). Unlike the rest of the family this
    /// one has **no** brackets around its name.
    fn fd_name(&self) -> Option<alloc::string::String> {
        Some(alloc::string::String::from("anon_inode:inotify"))
    }

    /// The `inotify` block is **refused**: an instance with live watches adds
    /// nothing after the generic four lines.
    ///
    /// Linux prints one line per watch (`fs/notify/fdinfo.c`'s
    /// `inotify_fdinfo`), measured whole on Linux 7.2.14
    /// (the pertype.c probe, a watch on the host's tmpfs `/tmp` -
    /// inode 1, a filesystem root):
    ///
    /// ```text
    /// inotify wd:1 ino:1 sdev:50 mask:fff ignored_mask:0 fhandle-bytes:c fhandle-type:1 f_handle:0d607a9c0100000000000000
    /// ```
    ///
    /// The `fhandle-bytes`/`fhandle-type`/`f_handle` tail is built from the
    /// filesystem's **export operations**: `show_mark_fhandle` encodes a file
    /// handle with `exportfs_encode_fid` and prints nothing when the filesystem
    /// refuses the encode (`FILEID_INVALID`, the same answer
    /// `name_to_handle_at(2)` gives as `EOPNOTSUPP`). This kernel's filesystems
    /// have no export operations at all - that is the measurement behind commit
    /// 22e51e1: `EOPNOTSUPP` for every one of them, where the host's tmpfs
    /// answers 0 with a twelve-byte handle - the `c` that the tail of the
    /// measured line above counts. So the tail cannot be built, and it is not
    /// faked. On such a filesystem Linux omits *only* the tail: its format
    /// string is `"inotify wd:%x ino:%lx sdev:%x mask:%x ignored_mask:0 "`, so a
    /// head with no handle after it is the head plus that literal's own
    /// trailing space and then the newline. That is the shape this hook would
    /// take - and the next two paragraphs are why the head cannot be spelled.
    ///
    /// Everything in the head but one column is answerable here. `wd` is the
    /// instance's own number, `ino` the watched inode's number, and `mask` the
    /// stored user mask (the watch list keeps the first two, the registry the
    /// third); `ignored_mask` is answerable too, because Linux prints a
    /// hardcoded `0` there - a watch's ignored mask is not part of this output
    /// at all. The column this kernel cannot fill is **`sdev`**. The instance
    /// records a watch as the `(wd, dev, ino)` triple [`key_of`] hands in, and
    /// that pair's first element is not a device number: `key_of` asks
    /// `mount::fs_id_of_inode`, the filesystem **instance id** the lock table
    /// and `EXDEV` are decided by - `Mount::id` says in as many words that it
    /// "is *not* what `stat`'s `st_dev` reports" - and it is `0` for every
    /// inode that is not some mount's own root. Linux's column is
    /// `inode->i_sb->s_dev`, the superblock's device. Printing the instance id
    /// under `sdev:` would answer `0` for almost every watch and a mount
    /// ordinal for the rest: a number with another meaning under Linux's field
    /// name, which is a private dialect and worse than absent (`AGENTS.md` §3
    /// rules 2 and 3).
    ///
    /// So the whole block is refused rather than the one column approximated.
    /// What a reader sees is the four generic lines only - Linux's shape for an
    /// inotify descriptor with **no** watches rather than for one with them.
    /// That is the cost of the refusal, named here instead of hidden: a line
    /// whose `sdev` is a filesystem identity would send a tool comparing it
    /// against `stat` to a filesystem that does not exist.
    ///
    /// Named gaps, each with its missing prerequisite:
    ///
    /// * the watch table would have to keep the watched inode's `st_dev` (or
    ///   the inode itself), which is `key_of`'s second question rather than its
    ///   first - and it is the only thing standing between this hook and a
    ///   head-only line of Linux's exact bytes; and
    /// * the filesystems would need export operations (22e51e1's missing half)
    ///   before a `f_handle` could exist at all.
    ///
    /// The pin is the unit test
    /// `an_inotify_block_is_refused_rather_than_borrowing_an_sdev` below, which
    /// goes red the moment somebody renders the head without the device.
    fn fdinfo_lines(&self) -> Option<alloc::string::String> {
        None
    }

    /// The read: whole records, oldest first. Fewer bytes than one header
    /// is `EINVAL`, the man page's refusal; nothing queued is a park, or
    /// `EAGAIN` when nonblocking.
    fn read_at(&self, _offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        // A zero-length read is the queue's question first and the count's
        // second, which is the order Linux answers it in (measured,
        // the probe_inotify0*.c probe): with nothing queued a non-blocking
        // call is `EAGAIN` and a blocking one waits; with a record queued the
        // zero count is `EINVAL`. The header check below is the same refusal
        // for a small non-zero buffer.
        if buf.is_empty() {
            if self.pending() {
                return Err(VfsError::Invalid);
            }
            if self.nonblocking() {
                return Err(VfsError::Again);
            }
            self.wait_for_news()?;
            return Err(VfsError::Invalid);
        }
        if buf.len() < EVENT_HEADER_SIZE {
            return Err(VfsError::Invalid);
        }
        loop {
            let n = self.drain_records(buf);
            if n > 0 {
                return Ok(n);
            }
            if self.pending() {
                // Records are queued and none fits this buffer: a short
                // read of nothing, which is Linux's answer - a caller
                // big enough to hold a record will get it from the same
                // queue.
                return Ok(0);
            }
            if self.nonblocking() {
                return Err(VfsError::Again);
            }
            // The wait a catchable signal ends: a watcher's `SIGALRM`, or the
            // `SIGCHLD` of the very child whose config change it was watching
            // for, has to bring it back to its own loop. Nothing is consumed by
            // the ending, so the event is still there for the retry.
            self.wait_for_news()?;
        }
    }

    /// Nothing is written to a queue: the Linux refusal is `EBADF`, the fd
    /// being read-only.
    fn write_at(&self, _offset: u64, _buf: &[u8]) -> VfsResult<usize> {
        Err(VfsError::BadFd)
    }

    fn poll_ready(&self) -> Ready {
        Ready {
            read: self.pending(),
            write: false,
        }
    }

    fn poll_subscribe(&self, id: crate::sched::TaskId) {
        crate::sync::irq::with(|cs| {
            let mut st = self.state.borrow(cs).borrow_mut();
            if !st.waiters.contains(&id) {
                st.waiters.push(id);
            }
        });
    }

    fn poll_unsubscribe(&self, id: crate::sched::TaskId) {
        crate::sync::irq::with(|cs| {
            self.state
                .borrow(cs)
                .borrow_mut()
                .waiters
                .retain(|&w| w != id);
        });
    }

    fn as_inotify(&self) -> Option<&InotifyInstance> {
        Some(self)
    }
}

impl InotifyInstance {
    /// Park until a record lands in the queue. The producer's wake is the
    /// wakeup; `poll`'s subscribers ride the same list.
    ///
    /// Interruptible, like every other wait a syscall parks in - `inotify` is
    /// read by the daemons that also live on signals (`mdev`, `dbus`), and a
    /// signal slept through here is a daemon that stopped answering its own
    /// timers.
    #[cfg(target_os = "none")]
    fn wait_for_news(&self) -> VfsResult<()> {
        self.poll_subscribe(crate::sched::current());
        let end = crate::sched::block_until_interruptible(|| self.pending());
        self.poll_unsubscribe(crate::sched::current());
        match end {
            crate::sched::WaitEnd::Interrupted => Err(VfsError::Interrupted),
            _ => Ok(()),
        }
    }

    #[cfg(not(target_os = "none"))]
    fn wait_for_news(&self) -> VfsResult<()> {
        panic!("blocking on an inotify fd needs the kernel scheduler; push() in tests");
    }
}

/// A nameless self-event constructor, shared by every hook that reports
/// news about an inode itself rather than about a name inside a directory.
pub fn self_event(wd: i32, mask: u32) -> InotifyEvent {
    InotifyEvent {
        wd,
        mask,
        cookie: 0,
        name: Vec::new(),
    }
}

/// A directory-child event: the name rides along, padded.
pub fn child_event(wd: i32, mask: u32, cookie: u32, name: &str) -> InotifyEvent {
    InotifyEvent {
        wd,
        mask,
        cookie,
        name: pad_name(name.as_bytes()),
    }
}

/// The instance's own string-agnostic helper for rm_watch's IGNORED.
pub fn ignored(wd: i32) -> InotifyEvent {
    self_event(wd, IN_IGNORED)
}

// ---------------------------------------------------------------------------
// The registry: from a watched inode to every instance that wants to know
// ---------------------------------------------------------------------------

/// One live watch: the `(dev, ino)` key of the watched inode, the inotify
/// descriptor that asked - weakly, through the inode node it is, so a closed
/// descriptor's row can never be delivered to and is retired by the next
/// add-path sweep (`sweep_dead`) instead of keeping a cap slot - the
/// descriptor number to report, and the stored mask.
///
/// The stored mask keeps the event bits plus the filters that mean
/// something long-term (`IN_ISDIR`, `IN_ONESHOT`, `IN_EXCL_UNLINK`); the
/// input-only flags (`IN_ONLYDIR`, `IN_DONT_FOLLOW`, `IN_MASK_ADD`,
/// `IN_MASK_CREATE`) are answered at the call and never stored, exactly as
/// Linux's `inotify_new_watch` clears them.
#[derive(Clone)]
pub struct Watch {
    pub key: (u64, u64),
    /// The instance as its own anonymous inode, weakly. The syscall layer
    /// reaches an instance through a descriptor - `&dyn Inode`, from which
    /// a `Weak<InotifyInstance>` cannot be made but a `Weak<dyn Inode>`
    /// can - and delivery upgrades back through [`Inode::as_inotify`].
    instance: Weak<dyn Inode>,
    /// The instance's anonymous inode number: the identity test that does
    /// not need the weak reference to be alive, so an update from one
    /// descriptor never lands on another's watch.
    owner: Ino,
    pub wd: i32,
    pub mask: u32,
    /// Whether the watched node is a directory, recorded when the watch was
    /// added.
    ///
    /// It is stored rather than read at each event because a **self-event**'s
    /// subject is the watched node itself: recording the kind once lets
    /// [`emit`] and the close path answer `IN_ISDIR` without an inode read, and
    /// the close path runs where a device read would park a task that is never
    /// scheduled again (`docs/notes/` §7 R.9).
    pub is_dir: bool,
}

struct RegistryState {
    watches: Vec<Watch>,
    /// The next move cookie: one number per rename, shared by the
    /// `IN_MOVED_FROM` and `IN_MOVED_TO` pair so a reader can join them.
    cookie: u32,
}

impl RegistryState {
    const fn new() -> Self {
        RegistryState {
            watches: Vec::new(),
            cookie: 0,
        }
    }
}

static REGISTRY: RefLock<RegistryState> = RefLock::new(RegistryState::new());

/// The watch key of an inode: its mount's id and its own number - the same
/// pair the lock table keys on, because it answers the same question
/// ("which file is this, really") across mounts that reuse inode numbers.
///
/// `inode.number()` and not `inode.metadata().ino`: the process-exit path asks
/// this too ([`emit`], from [`close_at_exit`]), and a filesystem whose metadata
/// read is a device transfer must not be made to do one there - a task whose
/// `exited` flag is set is never scheduled again, so a park on that path stops
/// the machine (`docs/notes/` §7 R.9).
pub fn key_of(inode: &Arc<dyn Inode>) -> (u64, u64) {
    (crate::vfs::mount::fs_id_of_inode(inode), inode.number())
}

/// The mask bits `inotify_add_watch` stores for later matching.
pub fn stored_mask(in_mask: u32) -> u32 {
    in_mask & (IN_ALL_EVENTS | IN_ISDIR | IN_ONESHOT | IN_EXCL_UNLINK)
}

/// name the errno and the caller can read back the wd either way.
#[derive(Debug, PartialEq, Eq)]
pub enum AddOutcome {
    New(i32),
    /// Re-added by the same instance: the mask was replaced, the wd kept.
    Replaced(i32),
    /// `IN_MASK_CREATE` and a watch was already there: EEXIST.
    Exists(i32),
    /// The system-wide watch cap: ENOSPC.
    NoSpace,
    /// The descriptor is not an inotify instance: EINVAL.
    NotAnInstance,
}

/// Add (or update) one watch. `inode` must be an inotify instance - the
/// caller checked - and `owner` is its anonymous inode number. Same
/// instance + same key is the dedup pair Linux defines: it updates in
/// place and keeps the descriptor number.
pub fn add_watch(
    inode: &Arc<dyn Inode>,
    owner: Ino,
    key: (u64, u64),
    in_mask: u32,
    is_dir: bool,
) -> AddOutcome {
    let Some(instance) = inode.as_inotify() else {
        return AddOutcome::NotAnInstance;
    };
    // Retire the rows closed instances left behind *before* the cap is read.
    // The registry is lazy by design - a dead row costs memory alone until a
    // watch is wanted again - but the cap is a system-wide allowance, so a
    // row that outlives its descriptor must not keep refusing other programs.
    sweep_dead();
    let mask = stored_mask(in_mask);
    let wants_create = in_mask & IN_MASK_CREATE != 0;
    let wants_merge = in_mask & IN_MASK_ADD != 0;
    crate::sync::irq::with(|cs| {
        let mut reg = REGISTRY.borrow(cs).borrow_mut();
        if let Some(existing) = reg
            .watches
            .iter()
            .position(|w| w.key == key && w.owner == owner)
        {
            let wd = reg.watches[existing].wd;
            if wants_create {
                return AddOutcome::Exists(wd);
            }
            if wants_merge {
                reg.watches[existing].mask |= mask;
            } else {
                reg.watches[existing].mask = mask;
            }
            return AddOutcome::Replaced(wd);
        }
        if reg.watches.len() >= max_watches() {
            // The cap refuses rather than prunes: a machine at eight
            // thousand watches is doing something the caller knows about,
            // and silently dropping their news would be the worse answer.
            return AddOutcome::NoSpace;
        }
        let wd = instance.alloc_wd();
        instance.record_wd(wd, key);
        reg.watches.push(Watch {
            key,
            instance: Arc::downgrade(inode),
            owner,
            wd,
            mask,
            is_dir,
        });
        AddOutcome::New(wd)
    })
}

/// `inotify_rm_watch`: forget one watch and report its death to the queue
/// that owned it, Linux's `IN_IGNORED`. Answers false for a wd this
/// instance never held.
pub fn remove_watch(instance: &InotifyInstance, owner: Ino, wd: i32) -> bool {
    let Some(key) = instance.forget_wd(wd) else {
        return false;
    };
    crate::sync::irq::with(|cs| {
        let mut reg = REGISTRY.borrow(cs).borrow_mut();
        reg.watches
            .retain(|w| !(w.key == key && w.owner == owner && w.wd == wd));
    });
    instance.deliver(ignored(wd));
    true
}

/// The fan-out core: every watch whose key and mask admit this event gets
/// one record, `IN_ONESHOT` watches are spent and retired (with their
/// `IN_IGNORED`), and the woken tasks are collected for the caller to wake
/// outside every borrow.
fn emit_rec(key: (u64, u64), mask: u32, name: &str, cookie: u32, is_dir: Option<bool>) {
    let mut wake: Vec<crate::sched::TaskId> = Vec::new();
    let mut spent: Vec<(Arc<dyn Inode>, i32)> = Vec::new();
    crate::sync::irq::with(|cs| {
        let mut reg = REGISTRY.borrow(cs).borrow_mut();
        // Spent oneshots are named by (owner, wd) - the identity the
        // retain below can test without holding a second borrow of the
        // table it is editing.
        let mut spent_ids: Vec<(Ino, i32)> = Vec::new();
        for w in reg.watches.iter() {
            if w.key != key {
                continue;
            }
            let Some(node) = w.instance.upgrade() else {
                continue; // dead: the next add or sweep retires it
            };
            let Some(instance) = node.as_inotify() else {
                continue;
            };
            // The subject's kind: a caller reporting news about a *name* knows
            // it (the child, not the watched directory), and `None` means the
            // subject **is** the watched node - whose kind the watch recorded
            // when it was added, so a self-event needs no inode read.
            let is_dir = is_dir.unwrap_or(w.is_dir);
            if !event_matches(w.mask, mask, is_dir) {
                continue;
            }
            let out_mask = mask | if is_dir { IN_ISDIR } else { 0 };
            // `IN_EXCL_UNLINK` honoured at the unlink boundary: a watch
            // that asked not to hear about removals by name does not get
            // the removal of the name itself reported.
            if w.mask & IN_EXCL_UNLINK != 0 && (mask & (IN_DELETE | IN_MOVED_FROM) != 0) {
                continue;
            }
            let ev = if name.is_empty() {
                self_event(w.wd, out_mask)
            } else {
                InotifyEvent {
                    wd: w.wd,
                    mask: out_mask,
                    cookie,
                    name: pad_name(name.as_bytes()),
                }
            };
            wake.extend(instance.push(ev));
            if w.mask & IN_ONESHOT != 0 {
                spent_ids.push((w.owner, w.wd));
                spent.push((node.clone(), w.wd));
            }
        }
        if !spent_ids.is_empty() {
            reg.watches
                .retain(|w| !spent_ids.contains(&(w.owner, w.wd)));
        }
    });
    for (node, wd) in &spent {
        if let Some(instance) = node.as_inotify() {
            instance.forget_wd(*wd);
        }
    }
    for (node, wd) in spent {
        if let Some(instance) = node.as_inotify() {
            wake.extend(instance.push(ignored(wd)));
        }
    }
    #[cfg(target_os = "none")]
    for id in wake {
        crate::sched::wake(id);
    }
    #[cfg(not(target_os = "none"))]
    let _ = wake;
}

/// Report news about an inode, or about a name inside a watched directory.
/// The mutation hook calls this after its own operation has succeeded;
/// `name` is empty for events about the inode itself.
///
/// The subject's kind is not read here: an event whose subject **is** the
/// watched node (`name` empty) takes the kind the watch recorded at
/// `inotify_add_watch` time, so this door - the one [`close_at_exit`] comes
/// through, on the process-exit path where a device read is fatal - never
/// reads inode metadata at all (`key_of` says why).
pub fn emit(inode: &Arc<dyn Inode>, mask: u32, name: &str) {
    emit_rec(key_of(inode), mask, name, 0, None);
}

/// Report news about a *name inside* a watched directory: `IN_CREATE` and
/// `IN_DELETE`, whose subject is the child rather than the directory holding
/// the watch.
///
/// `child_is_dir` is the *child's* kind, and that is what `IN_ISDIR` means:
/// the bit describes the subject of the event, so a file's `IN_DELETE` is a
/// bare `IN_DELETE` even though the inode carrying the watch is a directory.
/// Taking the kind from the watched directory instead - which is what
/// [`emit`] does with the inode it is handed - makes every create and every
/// delete inside a directory watch an `IN_ISDIR` event, and a reader that
/// matches records on their mask (`inotifywait`, `t-inotify`'s six-event
/// life) then loses the record without ever seeing the wrong bit.
pub fn emit_child(dir: &Arc<dyn Inode>, mask: u32, name: &str, child_is_dir: bool) {
    emit_rec(key_of(dir), mask, name, 0, Some(child_is_dir));
}

/// Report a data change, `IN_MODIFY`. The scalar `write`/`pwrite` doors reach
/// it from `File::write`, which has the inode in hand; the vectored and copy
/// doors call it once per *call* from the syscall layer's `notice_modify`,
/// because Linux reports one `fsnotify_modify` per call and not per iovec or
/// chunk (measured, `docs/notes/probes/probe_inotify_modify.c`).
pub fn emit_write(inode: &Arc<dyn Inode>) {
    emit(inode, IN_MODIFY, "");
}

/// Report a read that moved bytes - the record a daemon watching a file
/// hears when somebody reads it, Linux's `fsnotify_access`. The same shape
/// as [`emit_write`]; what differs is only where the calls sit, which is the
/// syscall layer: a read is news to a watcher once per *call*, however many
/// chunks a vectored or copy door cuts it into (measured,
/// `docs/notes/probes/probe_inotify_access.c`, scenario L: a two-iovec `readv` is
/// one `IN_ACCESS`), and a read the kernel makes for itself is no news at
/// all.
pub fn emit_access(inode: &Arc<dyn Inode>) {
    emit(inode, IN_ACCESS, "");
}

/// Report one rename: the pair of directory events share the cookie the
/// reader joins them by, and the moved inode itself reports
/// `IN_MOVE_SELF`. `moved` is the inode that travelled - and on this
/// kernel's copy-based rename that is the *fresh* inode for a regular
/// file, so the watchers of the name that moved hear no `IN_MOVE_SELF` at
/// all: they are retired by [`notify_deleted`] instead, which is the
/// honest report for an inode that no longer has a name.
pub fn emit_move(
    old_dir: &Arc<dyn Inode>,
    old_name: &str,
    new_dir: &Arc<dyn Inode>,
    new_name: &str,
    moved: &Arc<dyn Inode>,
) {
    let is_dir = moved.metadata().kind == NodeKind::Dir;
    let cookie = crate::sync::irq::with(|cs| {
        let mut reg = REGISTRY.borrow(cs).borrow_mut();
        reg.cookie = reg.cookie.wrapping_add(1).max(1);
        reg.cookie
    });
    emit_rec(
        key_of(old_dir),
        IN_MOVED_FROM,
        old_name,
        cookie,
        Some(is_dir),
    );
    emit_rec(key_of(new_dir), IN_MOVED_TO, new_name, cookie, Some(is_dir));
    emit_rec(key_of(moved), IN_MOVE_SELF, "", cookie, Some(is_dir));
}

/// Report the death of an inode: `IN_DELETE_SELF` to watches on it, then
/// every such watch is torn down and told `IN_IGNORED` - the pair Linux
/// sends a tool that watched a file being removed (its `inotifywait -m`
/// "WATCH DELETE" line is exactly these two records).
pub fn notify_deleted(child: &Arc<dyn Inode>) {
    let key = key_of(child);
    emit_rec(key, IN_DELETE_SELF, "", 0, None);
    let victims: Vec<(Arc<dyn Inode>, i32)> = crate::sync::irq::with(|cs| {
        let mut reg = REGISTRY.borrow(cs).borrow_mut();
        let found = reg
            .watches
            .iter()
            .filter(|w| w.key == key)
            .filter_map(|w| w.instance.upgrade().map(|n| (n, w.wd)))
            .collect();
        reg.watches.retain(|w| w.key != key);
        found
    });
    for (node, wd) in victims {
        if let Some(instance) = node.as_inotify() {
            instance.forget_wd(wd);
            instance.deliver(ignored(wd));
        }
    }
}

/// The close-time report for one descriptor: the last reference to an
/// open file description says `IN_CLOSE_WRITE` if the description was
/// opened for writing and `IN_CLOSE_NOWRITE` otherwise, Linux's pair.
/// The "last reference" test is the same `Arc::strong_count` question the
/// socket table asks at close; the batch form below covers process exit,
/// where several descriptors of the dying process may name one
/// description and none of them is individually last.
pub fn close_last(file: &Arc<crate::vfs::file::File>) {
    if Arc::strong_count(file) != 1 {
        return;
    }
    let mask = if file.opened_for_write() {
        IN_CLOSE_WRITE
    } else {
        IN_CLOSE_NOWRITE
    };
    emit(&file.inode(), mask, "");
}

/// Batch form of [`close_last`] for process exit, registered as a hook with
/// `sched::exit` rather than called by name from the teardown (`NOTES.md`
/// §11.1.3).
///
/// The `owner` is the exiting thread group, and a watch is not owned by one, so
/// it is ignored - the parameter is there because every hook in the list is
/// handed the same two things.
pub fn close_at_exit(files: &[Arc<crate::vfs::file::File>], _owner: u32) {
    let mut seen: Vec<*const crate::vfs::file::File> = Vec::new();
    for file in files {
        let ptr = Arc::as_ptr(file);
        if seen.contains(&ptr) {
            continue;
        }
        let total = Arc::strong_count(file);
        let in_batch = files
            .iter()
            .filter(|other| core::ptr::eq(Arc::as_ptr(other), ptr))
            .count();
        if total == in_batch {
            seen.push(ptr);
            let mask = if file.opened_for_write() {
                IN_CLOSE_WRITE
            } else {
                IN_CLOSE_NOWRITE
            };
            emit(&file.inode(), mask, "");
        }
    }
}

/// Sweep watches whose instance has died: the row a closed descriptor left
/// behind is a tombstone, not a live watch, and it must not keep holding a
/// slot against `fs.inotify.max_user_watches` (a system-wide allowance). The
/// add path calls this before it reads the cap - lazily, because a tombstone
/// costs memory alone until the next watch is wanted - and the host test
/// `the_add_path_retires_a_closed_instances_watch` pins the row the missing
/// call left behind.
pub fn sweep_dead() {
    crate::sync::irq::with(|cs| {
        REGISTRY.borrow(cs).borrow_mut().watches.retain(|w| {
            // A dead instance cannot upgrade; its tombstone goes.
            w.instance.upgrade().is_some()
        });
    });
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;
    use crate::vfs::FileSystem;

    /// The registry and the instance budget are one machine-wide pair of
    /// statics - every test that touches either takes this lock, so the
    /// parallel harness cannot make one test's watch be another's, or
    /// empty another's share of the cap. A crate-internal spin guard: the
    /// lib is `no_std` even under the host test build.
    static TESTS: AtomicBool = AtomicBool::new(false);
    struct Guard;
    /// Held for the length of one test's creation, and the token [`instance`]
    /// asks for.
    struct TestLock(#[allow(dead_code)] Guard);

    fn lock_tests() -> TestLock {
        while TESTS.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        TestLock(Guard)
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            TESTS.store(false, Ordering::Release);
        }
    }

    /// One instance node (the fd-table's shape) plus its concrete handle,
    /// serialized against the other inventory tests.
    fn instance_node() -> (Arc<dyn Inode>, Arc<InotifyInstance>) {
        let _g = lock_tests();
        let instance = InotifyInstance::try_new(next_test_ino(), true).expect("under the cap");
        let node: Arc<dyn Inode> = instance.clone();
        (node, instance)
    }

    /// One instance for a test that needs its own, serialized against the
    /// inventory tests: the cap is system-wide, so a test that fills it
    /// (`the_instance_cap_answers_and_frees`) must not run beside one that
    /// needs a slot - which is exactly what it did, and what made this test
    /// fail on the days the parallel harness scheduled them together. The
    /// guard is held only for the creation; the slot, once taken, is the
    /// test's own. `lock` is the token that says so, so a test that forgets to
    /// take it does not compile.
    fn instance(lock: &TestLock, ino: Ino, nonblock: bool) -> Arc<InotifyInstance> {
        let _ = lock;
        InotifyInstance::try_new(ino, nonblock).expect("under the cap")
    }

    /// The ABI, pinned against the headers: the event bits in order, the
    /// aggregates as Linux sums them, the init flags as the `O_` values.
    #[test]
    fn the_abi_constants_match_the_headers() {
        assert_eq!(IN_ACCESS, 0x1);
        assert_eq!(IN_MODIFY, 0x2);
        assert_eq!(IN_ATTRIB, 0x4);
        assert_eq!(IN_CLOSE_WRITE, 0x8);
        assert_eq!(IN_CLOSE_NOWRITE, 0x10);
        assert_eq!(IN_OPEN, 0x20);
        assert_eq!(IN_MOVED_FROM, 0x40);
        assert_eq!(IN_MOVED_TO, 0x80);
        assert_eq!(IN_CREATE, 0x100);
        assert_eq!(IN_DELETE, 0x200);
        assert_eq!(IN_DELETE_SELF, 0x400);
        assert_eq!(IN_MOVE_SELF, 0x800);
        assert_eq!(IN_Q_OVERFLOW, 0x4000);
        assert_eq!(IN_IGNORED, 0x8000);
        assert_eq!(IN_ALL_EVENTS, 0xfff);
        assert_eq!(IN_CLOSE, 0x18);
        assert_eq!(IN_MOVE, 0xc0);
        assert_eq!(IN_ONLYDIR, 0x0100_0000);
        assert_eq!(IN_DONT_FOLLOW, 0x0200_0000);
        assert_eq!(IN_EXCL_UNLINK, 0x0400_0000);
        assert_eq!(IN_MASK_CREATE, 0x1000_0000);
        assert_eq!(IN_MASK_ADD, 0x2000_0000);
        assert_eq!(IN_ISDIR, 0x4000_0000);
        assert_eq!(IN_ONESHOT, 0x8000_0000);
        assert_eq!(IN_NONBLOCK, 0x800);
        assert_eq!(IN_CLOEXEC, 0o200_0000);
        assert_eq!(EVENT_HEADER_SIZE, 16);
    }

    /// The padding rule, record by record: empty name pads to nothing,
    /// every other name gets its NUL and then zeros until the whole
    /// record lands on a multiple of 8.
    #[test]
    fn names_pad_to_a_multiple_of_eight() {
        assert_eq!(pad_name(b"").len(), 0);
        assert_eq!(record_len(b""), 16);
        // "a" + NUL = 2, next multiple of 8 from the header's 16 is 24:
        // the name field carries 8 bytes.
        assert_eq!(record_len(b"a"), 24);
        // 7 chars + NUL = 8 -> record 24, no extra padding needed.
        assert_eq!(record_len(b"abcdefg"), 24);
        // 8 chars + NUL = 9 -> the field goes to 16.
        assert_eq!(record_len(b"abcdefgh"), 32);
        let padded = pad_name(b"abc");
        assert_eq!(padded.len(), 8);
        assert_eq!(&padded[..3], b"abc");
        assert!(padded[3..].iter().all(|&b| b == 0));
    }

    /// One record's wire layout: the four header words little-endian and
    /// the padded name after, and `len` counting name+NUL+pad.
    #[test]
    fn a_record_is_header_then_padded_name() {
        let ev = child_event(7, IN_CREATE, 0, "ab");
        let mut buf = [0u8; 32];
        ev.write_to(&mut buf);
        assert_eq!(&buf[..4], &7i32.to_ne_bytes());
        assert_eq!(&buf[4..8], &IN_CREATE.to_ne_bytes());
        assert_eq!(&buf[8..12], &0u32.to_ne_bytes());
        assert_eq!(&buf[12..16], &8u32.to_ne_bytes(), "name field is 8 bytes");
        assert_eq!(&buf[16..18], b"ab");
        assert!(buf[18..24].iter().all(|&b| b == 0));
        assert_eq!(ev.len(), 24);

        // A nameless self-event is header-only.
        let ev = self_event(9, IN_DELETE_SELF);
        assert_eq!(ev.len(), 16);
    }

    /// The matching rule's four quadrants: mask bits match what they name
    /// and nothing else; a directory event also matches an `IN_ISDIR`
    /// filter watch; `IN_ISDIR` in a stored mask never matches a
    /// non-directory event of the same bit.
    #[test]
    fn a_watch_matches_by_event_bits_and_the_isdir_filter() {
        assert!(event_matches(IN_CREATE, IN_CREATE, false));
        assert!(!event_matches(IN_CREATE, IN_DELETE, false));
        // IN_ISDIR as filter: directory events only.
        assert!(event_matches(IN_CREATE | IN_ISDIR, IN_CREATE, true));
        assert!(event_matches(IN_ISDIR, IN_DELETE, true));
        assert!(!event_matches(IN_ISDIR, IN_DELETE, false));
        // The stored ISDIR bit never satisfies the event-bits test itself.
        assert!(!event_matches(IN_ISDIR, IN_ISDIR, false));
    }

    /// The host-side instance: reads of less than a header are EINVAL, an
    /// empty nonblocking read is EAGAIN, a pushed record comes back whole,
    /// and a record too long for the buffer stays queued rather than
    /// arriving cut.
    #[test]
    fn the_read_takes_whole_records_and_leaves_the_unfit_one() {
        let lock = lock_tests();
        let fd = instance(&lock, 1, true);
        assert_eq!(
            fd.read_at(0, &mut [0u8; 8]).err(),
            Some(VfsError::Invalid),
            "shorter than a header is EINVAL"
        );
        assert_eq!(fd.read_at(0, &mut [0u8; 16]).err(), Some(VfsError::Again));

        fd.push(child_event(1, IN_CREATE, 0, "x"));
        fd.push(child_event(2, IN_MODIFY, 0, "a much longer name"));
        // A buffer that holds the first record only: the second is not
        // started, so it survives for the next read.
        let mut buf = [0u8; 32];
        assert_eq!(fd.read_at(0, &mut buf).unwrap(), 24);
        assert_eq!(&buf[..4], &1i32.to_ne_bytes());
        let mut buf = [0u8; 16];
        assert_eq!(
            fd.read_at(0, &mut buf).unwrap(),
            0,
            "32-byte record does not fit 16 - a short read of nothing"
        );
        // The record is still there for a bigger buffer.
        assert!(fd.pending());
        let mut buf = [0u8; 48];
        assert_eq!(fd.read_at(0, &mut buf).unwrap(), 40);
        assert!(!fd.pending());

        // Writes are refused EBADF, the read-only descriptor's answer.
        assert_eq!(fd.write_at(0, b"x").err(), Some(VfsError::BadFd));
    }

    /// Poll vocabulary: readable exactly when the queue is not empty,
    /// never writable.
    #[test]
    fn poll_reports_readability_and_never_writability() {
        let lock = lock_tests();
        let fd = instance(&lock, 2, false);
        assert!(!fd.poll_ready().read);
        assert!(!fd.poll_ready().write);
        fd.push(self_event(1, IN_ATTRIB));
        assert!(fd.poll_ready().read);
        assert!(!fd.poll_ready().write);
    }

    /// The wd bookkeeping: the first watch descriptor is 1, the side map
    /// resolves both ways, and a forgotten wd answers none.
    #[test]
    fn wds_start_at_one_and_map_back_to_their_key() {
        let lock = lock_tests();
        let fd = instance(&lock, 3, false);
        let wd = fd.alloc_wd();
        assert_eq!(wd, 1);
        fd.record_wd(wd, (0, 55));
        assert_eq!(fd.existing_wd((0, 55)), Some(1));
        assert_eq!(fd.existing_wd((0, 56)), None);
        assert_eq!(fd.forget_wd(wd), Some((0, 55)));
        assert_eq!(fd.forget_wd(wd), None);
        assert_eq!(fd.watch_count(), 0);
    }

    /// The three ceilings start where Linux's do - a program that reads
    /// `/proc/sys/fs/inotify/*` before raising them reads the defaults.
    #[test]
    fn the_ceilings_start_at_linuxs_defaults() {
        assert_eq!(super::max_queued_events(), DEFAULT_MAX_QUEUED_EVENTS);
        assert_eq!(super::max_instances(), DEFAULT_MAX_INSTANCES);
        assert_eq!(super::max_watches(), DEFAULT_MAX_WATCHES);
        assert_eq!(DEFAULT_MAX_QUEUED_EVENTS, 16_384);
        assert_eq!(DEFAULT_MAX_INSTANCES, 128);
        assert_eq!(DEFAULT_MAX_WATCHES, 8_192);
    }

    /// Overflow: a full queue drops new events, raises exactly one
    /// `IN_Q_OVERFLOW` report with wd -1, and does not raise a second one
    /// while the episode lasts.
    #[test]
    fn a_full_queue_reports_overflow_once() {
        let lock = lock_tests();
        // Miri cannot afford the default 16384-event fill; the ceiling itself
        // is the promise and is read back through the same accessor.
        #[cfg(miri)]
        set_max_queued_events(16);
        let fd = instance(&lock, 4, false);
        for i in 0..max_queued_events() as u32 {
            fd.push(self_event(i as i32, IN_MODIFY));
        }
        assert_eq!(
            crate::sync::irq::with(|cs| fd.state.borrow(cs).borrow().queue.len()),
            max_queued_events()
        );
        fd.push(self_event(1, IN_MODIFY));
        fd.push(self_event(1, IN_MODIFY));
        let q = crate::sync::irq::with(|cs| fd.state.borrow(cs).borrow().queue.clone());
        assert_eq!(q.len(), max_queued_events(), "dropped, never grown");
        assert_eq!(
            q.iter().filter(|e| e.mask == IN_Q_OVERFLOW).count(),
            1,
            "one overflow report per episode"
        );
        assert_eq!(
            q.iter().find(|e| e.mask == IN_Q_OVERFLOW).unwrap().wd,
            NO_WD
        );
        #[cfg(miri)]
        set_max_queued_events(DEFAULT_MAX_QUEUED_EVENTS);
    }

    /// The instance cap: descriptors cannot be conjured past it, and
    /// closing one frees its slot. Measured, not asserted to the exact
    /// number - other tests run beside this one and hold a few of their
    /// own, and the cap is a system-wide promise, not a per-test one.
    #[test]
    fn the_instance_cap_answers_and_frees() {
        let _g = lock_tests();
        let mut held: Vec<Arc<InotifyInstance>> = Vec::new();
        while let Some(fd) = InotifyInstance::try_new(5000 + held.len() as u64, false) {
            held.push(fd);
            assert!(held.len() <= max_instances(), "the cap is the promise");
        }
        assert!(
            held.len() + 8 >= max_instances(),
            "the refusals came from the cap, not from something else"
        );
        drop(held.pop());
        assert!(
            InotifyInstance::try_new(6001, false).is_some(),
            "a closed slot is free again"
        );
    }

    /// The add path retires a closed instance's rows before it consults the
    /// registry, not after somebody else has already filled it.
    ///
    /// The failure this pins has a visible shape: a program that adds watches
    /// and closes its descriptor leaves `Watch` rows behind (`Weak<dyn Inode>`
    /// keeps nothing alive), and the add path used to read
    /// `max_user_watches` without sweeping them. One program could therefore
    /// fill the machine's whole allowance and every later
    /// `inotify_add_watch` in the boot answered `ENOSPC`. The key here is
    /// unique to this test and the second add reuses it: with the sweep in
    /// place exactly one row for it survives, without the sweep the dead row
    /// and the new one are both there. The test holds the module's test lock
    /// for its whole body, and `closed_instances_leave_no_tombstones_after_a_sweep`
    /// does the same, so the one other caller of `sweep_dead` in a
    /// counterfactual build cannot clear the row between the two adds.
    #[test]
    fn the_add_path_retires_a_closed_instances_watch() {
        let _g = lock_tests();
        let key = (0xfeed_0000_0000_0000, next_test_ino());

        let first =
            InotifyInstance::try_new(next_test_ino(), true).expect("under the instance cap");
        let first_node: Arc<dyn Inode> = first.clone();
        assert_eq!(
            add_watch(&first_node, first_node.metadata().ino, key, IN_CREATE, true),
            AddOutcome::New(1),
        );
        // The descriptor goes; the row it made is now a tombstone.
        drop(first_node);
        drop(first);

        let second =
            InotifyInstance::try_new(next_test_ino(), true).expect("under the instance cap");
        let second_node: Arc<dyn Inode> = second.clone();
        assert_eq!(
            add_watch(
                &second_node,
                second_node.metadata().ino,
                key,
                IN_CREATE,
                true
            ),
            AddOutcome::New(1),
        );
        let rows = crate::sync::irq::with(|cs| {
            REGISTRY
                .borrow(cs)
                .borrow()
                .watches
                .iter()
                .filter(|w| w.key == key)
                .count()
        });
        assert_eq!(
            rows, 1,
            "the closed instance's row survived the add that read the registry"
        );
        // Leave the registry as this test found it.
        assert!(remove_watch(&second, second_node.metadata().ino, 1));
        drop(second_node);
        drop(second);
    }

    static TEST_INO: AtomicU32 = AtomicU32::new(1);
    fn next_test_ino() -> Ino {
        TEST_INO.fetch_add(1, Ordering::Relaxed) as Ino
    }

    /// A watched directory: a ramfs file, since watch keys come from real
    /// nodes and the emit tests ask the registry exactly what the syscall
    /// handlers would.
    fn watched_dir() -> Arc<dyn Inode> {
        crate::vfs::ramfs::RamFs::new()
            .root()
            .create("watched", NodeKind::Dir, None)
            .unwrap()
    }

    /// A node whose metadata read is a panic: the pin for the exit path's rule.
    ///
    /// [`close_at_exit`] runs on the process-exit path, where a device transfer
    /// is not slow but *fatal* - the picker never schedules a task whose
    /// `exited` flag is set, so a park there stops the machine. `ext4`'s
    /// metadata read is such a transfer, so the close-event path must take the
    /// node's number and kind from [`Inode::number`]/[`Inode::is_dir`] instead.
    /// With the old metadata-reading `key_of`/`emit`, the first line of the test
    /// below panics - that is the counterfactual.
    struct MetadataPanics {
        inner: Arc<dyn Inode>,
    }
    impl Inode for MetadataPanics {
        fn metadata(&self) -> crate::vfs::Metadata {
            panic!("the close-event path read inode metadata");
        }
        fn number(&self) -> u64 {
            self.inner.number()
        }
    }

    /// The close-event path never reads inode metadata.
    #[test]
    fn the_close_event_path_reads_no_metadata() {
        let _g = lock_tests();
        let inner = watched_dir();
        let node: Arc<dyn Inode> = Arc::new(MetadataPanics {
            inner: inner.clone(),
        });
        assert_eq!(
            key_of(&node),
            key_of(&inner),
            "the watch key comes from number(), not a metadata read"
        );
        assert_eq!(node.number(), inner.number());
        emit(&node, IN_CLOSE_WRITE, "");
    }

    /// The wd lifecycle: new watches allocate from 1, the same instance
    /// re-adding the same key updates in place and keeps the number,
    /// `IN_MASK_CREATE` says EEXIST (as an outcome, which is where it
    /// becomes that errno), and `IN_MASK_ADD` merges.
    #[test]
    fn watches_dedup_per_instance_and_update_in_place() {
        let (node, _) = instance_node();
        let other = instance_node().0;
        let dir = watched_dir();
        let key = key_of(&dir);
        let owner = node.metadata().ino;

        assert_eq!(
            add_watch(&node, owner, key, IN_CREATE, true),
            AddOutcome::New(1)
        );
        assert_eq!(
            add_watch(&node, owner, key, IN_DELETE, true),
            AddOutcome::Replaced(1)
        );
        assert_eq!(
            add_watch(&node, owner, key, IN_CREATE | IN_MASK_CREATE, true),
            AddOutcome::Exists(1)
        );
        assert_eq!(
            add_watch(&node, owner, key, IN_CREATE | IN_MASK_ADD, true),
            AddOutcome::Replaced(1)
        );
        // A second instance watching the same inode gets its own number.
        assert_eq!(
            add_watch(&other, other.metadata().ino, key, IN_CREATE, true),
            AddOutcome::New(1)
        );
        // And the stored mask after the merge carries both bits the first
        // two adds asked for, and not the replaced-only one: replace means
        // "IN_DELETE alone", merge added CREATE back.
        let seen = crate::sync::irq::with(|cs| {
            REGISTRY
                .borrow(cs)
                .borrow()
                .watches
                .iter()
                .find(|w| w.key == key && w.owner == owner)
                .map(|w| w.mask)
        });
        assert_eq!(seen, Some(IN_DELETE | IN_CREATE));
    }

    /// Emit fan-out: matching watches get the record (with `IN_ISDIR` on a
    /// directory event), non-matching masks and non-matching keys stay
    /// quiet, and `poll_ready` flips on the receiver.
    #[test]
    fn emit_delivers_to_matching_watches_only() {
        let (node, instance) = instance_node();
        let dir = watched_dir();
        let key = key_of(&dir);
        add_watch(&node, node.metadata().ino, key, IN_CREATE, true);

        emit(&dir, IN_DELETE, "gone"); // mask mismatch
        assert!(
            !instance.pending(),
            "a watched mask that does not match stays silent"
        );
        emit(&watched_dir(), IN_CREATE, "elsewhere"); // key mismatch
        assert!(
            !instance.pending(),
            "another inode's news is not this watch's"
        );

        emit(&dir, IN_CREATE, "new");
        assert!(instance.pending(), "the match lands");
        let mut buf = [0u8; 64];
        let n = instance.read_at(0, &mut buf).unwrap();
        assert!(n >= 24);
        assert_eq!(i32::from_ne_bytes(buf[..4].try_into().unwrap()), 1, "wd");
        let mask = u32::from_ne_bytes(buf[4..8].try_into().unwrap());
        assert_eq!(mask, IN_CREATE | IN_ISDIR, "directory events say so");
    }

    /// `emit_access` reports exactly a read: one `IN_ACCESS` with an empty
    /// name and no `IN_ISDIR`, delivered only to a watch that asked for it.
    /// The door that calls it is the syscall layer's (`notice_access`), so
    /// what is pinned here is the record the read produces.
    #[test]
    fn emit_access_reports_a_read_only_to_a_watch_that_asked() {
        let (node, instance) = instance_node();
        let file = crate::vfs::ramfs::RamFs::new()
            .root()
            .create("read-me", NodeKind::File, None)
            .unwrap();
        add_watch(&node, node.metadata().ino, key_of(&file), IN_ACCESS, false);
        // A second watch on the same file that did *not* ask for access.
        let (other_node, other) = instance_node();
        add_watch(
            &other_node,
            other_node.metadata().ino,
            key_of(&file),
            IN_OPEN,
            false,
        );

        emit_access(&file);
        assert!(instance.pending(), "the watch that asked hears the read");
        let mut buf = [0u8; 32];
        let n = instance.read_at(0, &mut buf).unwrap();
        assert_eq!(n, 16, "an empty-name record is the header alone");
        assert_eq!(i32::from_ne_bytes(buf[..4].try_into().unwrap()), 1, "wd");
        assert_eq!(
            u32::from_ne_bytes(buf[4..8].try_into().unwrap()),
            IN_ACCESS,
            "a file's access carries no IN_ISDIR"
        );
        assert!(
            !other.pending(),
            "a watch that did not ask for IN_ACCESS stays silent"
        );
    }

    /// `write_quiet` moves the bytes and advances the cursor exactly as `write`
    /// does, and differs only in the report: `write` queues the one `IN_MODIFY`
    /// a watcher hears, `write_quiet` leaves the queue empty. The vectored and
    /// copy doors write their call through it and report the one event
    /// themselves (`notice_modify`), so what is pinned here is that the pieces
    /// of a single call do not each report.
    #[test]
    fn write_quiet_moves_bytes_without_reporting_modify() {
        let (node, instance) = instance_node();
        let file_inode = crate::vfs::ramfs::RamFs::new()
            .root()
            .create("writable", NodeKind::File, None)
            .unwrap();
        add_watch(
            &node,
            node.metadata().ino,
            key_of(&file_inode),
            IN_MODIFY,
            false,
        );
        let file = crate::vfs::File::new(file_inode.clone());

        assert_eq!(file.write(b"one").unwrap(), 3);
        assert!(instance.pending(), "a plain write reports IN_MODIFY");
        let mut buf = [0u8; 16];
        assert_eq!(instance.read_at(0, &mut buf).unwrap(), 16);
        assert_eq!(
            u32::from_ne_bytes(buf[4..8].try_into().unwrap()),
            IN_MODIFY,
            "the record is the modify the watcher asked for"
        );

        assert_eq!(file.write_quiet(b"two").unwrap(), 3);
        assert_eq!(file_inode.metadata().size, 6, "the quiet write still wrote");
        assert!(
            !instance.pending(),
            "a quiet write reports nothing; its door says the one event"
        );
    }

    /// `IN_ONESHOT`: a delivered event spends the watch, and the spending
    /// is reported as the `IN_IGNORED` record right behind the event.
    #[test]
    fn a_oneshot_watch_is_spent_by_the_event_it_matches() {
        let (node, instance) = instance_node();
        let dir = watched_dir();
        let key = key_of(&dir);
        add_watch(
            &node,
            node.metadata().ino,
            key,
            IN_CREATE | IN_ONESHOT,
            true,
        );

        emit(&dir, IN_CREATE, "x");
        // One read carries both halves of a spent watch's news: the
        // matched record and the IGNORED that retires it arrive together.
        let mut buf = [0u8; 64];
        let n = instance.read_at(0, &mut buf).unwrap();
        assert_eq!(n, 40, "24-byte event + 16-byte IGNORED");
        assert_eq!(
            u32::from_ne_bytes(buf[4..8].try_into().unwrap()),
            IN_CREATE | IN_ISDIR
        );
        assert_eq!(
            u32::from_ne_bytes(buf[28..32].try_into().unwrap()),
            IN_IGNORED
        );
        assert!(
            !crate::sync::irq::with(|cs| REGISTRY
                .borrow(cs)
                .borrow()
                .watches
                .iter()
                .any(|w| w.key == key && w.owner == node.metadata().ino)),
            "the spent watch is gone from the registry"
        );
    }

    /// The death pair for a watched inode: `IN_DELETE_SELF` then
    /// `IN_IGNORED`, and no watch left behind to catch a reused number.
    #[test]
    fn a_deleted_watch_target_reports_its_death_and_is_torn_down() {
        let (node, instance) = instance_node();
        let dir = watched_dir();
        let key = key_of(&dir);
        add_watch(&node, node.metadata().ino, key, IN_DELETE_SELF, true);

        notify_deleted(&dir);
        let mut buf = [0u8; 64];
        let n = instance.read_at(0, &mut buf).unwrap();
        assert_eq!(n, 32, "two nameless records");
        // The watched inode is a directory, and directory events say so -
        // `IN_ISDIR` rides along on the self-event too, as Linux sends it.
        assert_eq!(
            u32::from_ne_bytes(buf[4..8].try_into().unwrap()),
            IN_DELETE_SELF | IN_ISDIR
        );
        assert_eq!(
            u32::from_ne_bytes(buf[20..24].try_into().unwrap()),
            IN_IGNORED,
            "IGNORED at the second record's mask offset"
        );
        assert_eq!(instance.watch_count(), 0);
        assert!(!crate::sync::irq::with(|cs| REGISTRY
            .borrow(cs)
            .borrow()
            .watches
            .iter()
            .any(|w| w.key == key)));
    }

    /// `remove_watch` for an unknown wd answers false (the errno is the
    /// handler's EINVAL), and for a live one answers true with its IGNORED
    /// delivered and its registry entry gone.
    #[test]
    fn remove_watch_answers_by_whether_the_wd_was_live() {
        let (node, instance) = instance_node();
        let dir = watched_dir();
        let key = key_of(&dir);
        add_watch(&node, node.metadata().ino, key, IN_ATTRIB, true);

        assert!(!remove_watch(&instance, node.metadata().ino, 404));
        assert!(remove_watch(&instance, node.metadata().ino, 1));
        let mut buf = [0u8; 16];
        instance.read_at(0, &mut buf).unwrap();
        assert_eq!(
            u32::from_ne_bytes(buf[4..8].try_into().unwrap()),
            IN_IGNORED
        );
        assert!(!crate::sync::irq::with(|cs| REGISTRY
            .borrow(cs)
            .borrow()
            .watches
            .iter()
            .any(|w| w.key == key)));
    }

    /// Dead instances are swept: closing every reference to a node leaves
    /// tombstones the sweep removes.
    ///
    /// Holds the test lock for its whole body rather than only the creation:
    /// the row it inspects is one `the_add_path_retires_a_closed_instances_watch`
    /// creates and drops, and that test's counterfactual needs this sweep not
    /// to run between its two adds.
    #[test]
    fn closed_instances_leave_no_tombstones_after_a_sweep() {
        let _g = lock_tests();
        let instance =
            InotifyInstance::try_new(next_test_ino(), true).expect("under the instance cap");
        let node: Arc<dyn Inode> = instance.clone();
        let dir = watched_dir();
        let key = key_of(&dir);
        let owner = node.metadata().ino;
        add_watch(&node, owner, key, IN_CREATE, true);
        drop(instance);
        drop(node);
        sweep_dead();
        assert!(!crate::sync::irq::with(|cs| REGISTRY
            .borrow(cs)
            .borrow()
            .watches
            .iter()
            .any(|w| w.key == key && w.owner == owner)));
    }

    /// `/proc/<pid>/fdinfo/<inotify fd>` adds **nothing** after the generic
    /// four lines, and this pins that refusal.
    ///
    /// The measured line is the ground truth (the pertype.c probe,
    /// a watch on the host's tmpfs `/tmp`, Linux 7.2.14):
    ///
    /// ```text
    /// inotify wd:1 ino:1 sdev:50 mask:fff ignored_mask:0 fhandle-bytes:c fhandle-type:1 f_handle:0d607a9c0100000000000000
    /// ```
    ///
    /// Two things stand between this kernel and that line, and the second one
    /// is why the *head* cannot be printed either (see
    /// [`InotifyInstance`]'s `fdinfo_lines` doc): the filesystems have no
    /// export operations for the `f_handle` tail, and the watch table keeps the
    /// watched inode's *filesystem identity* rather than its `st_dev`, a number
    /// that is `0` for every inode that is not a mount's own root. The pin is
    /// this none: a renderer that printed the head - borrowing the identity
    /// number for `sdev`, as the measured column would look - turns this red,
    /// and whoever does it has to give the watch the device in the same commit.
    #[test]
    fn an_inotify_block_is_refused_rather_than_borrowing_an_sdev() {
        let lock = lock_tests();
        let fd = instance(&lock, 9, false);
        assert_eq!(fd.fdinfo_lines(), None, "no watches, and no line to add");

        // A live watch, keyed exactly as the syscall layer keys one: the
        // watched inode's `(filesystem instance id, number)` pair. The pair's
        // first half is the identity `EXDEV` and the lock table are decided by,
        // not the superblock device the `sdev` column asks for - which is the
        // whole reason the line is refused even though the `f_handle` tail
        // would be absent on Linux too.
        let dir = watched_dir();
        let key = key_of(&dir);
        let wd = fd.alloc_wd();
        fd.record_wd(wd, key);
        assert_eq!(fd.watch_count(), 1);
        assert_eq!(fd.existing_wd(key), Some(1), "the watch is live");
        assert_eq!(fd.fdinfo_lines(), None);
    }
}
