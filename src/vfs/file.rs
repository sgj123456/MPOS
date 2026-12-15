//! Open file descriptions and the fd tables that name them.
//!
//! A [`File`] pairs an inode with a cursor. It is the thing fds name; several
//! fds can share one `File` (fork semantics, at M9), and several `File`s can
//! share one inode (independent cursors over the same bytes).
//!
//! An fd number only means something next to the table it indexes, and that
//! table belongs to a task: [`FdTable`] is one process's descriptors. A user
//! process is born with a table of its own holding the standard three, so what
//! it closes is its business alone; kernel tasks share one table, because they
//! are all the same caller and hand fds to each other freely.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

use crate::sync::spin::RefLock;

use super::{Inode, Metadata, NodeKind, VfsError, VfsResult, resolve};

/// What an fd number is.
pub type RawFd = i32;

/// The `FD_CLOEXEC` flag bit: close this descriptor on `execve`.
pub const FD_CLOEXEC: u32 = 1;

/// The `O_NONBLOCK` open flag, as `fcntl(F_SETFL)` stores it: an operation
/// that would block answers `EAGAIN` instead. The only flag with teeth here -
/// a datagram socket that refuses to wait is exactly what a DNS resolver's
/// timeout loop is built on.
pub const O_NONBLOCK: u32 = 0o4000;

/// The `O_CLOEXEC` **open** flag - not [`FD_CLOEXEC`], which is the
/// per-*descriptor* bit `fcntl(F_SETFD)` keeps.
///
/// The two are different numbers and different questions, and the one place
/// they meet is `/proc/<pid>/fdinfo`'s `flags:` line: Linux prints
/// `f_flags`, and `f_flags` carries `O_CLOEXEC` when the open asked for it or
/// a later `F_SETFD` set `FD_CLOEXEC` - measured on Linux 7.2.14
/// (the cloexec.c probe): `open(O_RDONLY|O_CLOEXEC)` reports
/// `02100000` where `F_GETFL` answers `0100000`, and `F_SETFD(0)` takes the
/// bit back out. So the line is `F_GETFL | (FD_CLOEXEC ? O_CLOEXEC : 0)` and
/// neither half alone answers it.
///
/// It lives here rather than in the syscall layer because the number is the
/// same on both machines (`asm-generic`'s) and because `File` is what a
/// renderer of that line has in its hand.
pub const O_CLOEXEC: u32 = 0o200_0000;

/// The `O_NOATIME` open flag: a read through this description does not move
/// the file's access clock. Measured on a current host
/// (`docs/notes/probes/probe_atime.c`, Linux 7.2.11): a description opened with it
/// leaves `st_atime` where the last read left the *plain* description's, and a
/// caller that is neither the file's owner nor holds `CAP_FOWNER` may not ask
/// for it (`EPERM` at the open, before any read).
///
/// It is a member of [`SETFL_MASK`], so `fcntl(F_SETFL)` may set and clear it on
/// a description that did not open with it. The same guard applies at that door
/// (the r.c probe, `t.c`, `u.c`, Linux 7.2.14): a *fresh* 0->1 set
/// by a stranger is `EPERM`, while re-affirming an already-set bit (1->1) and
/// clearing it (1->0) are both served, and a refusal stores none of the word.
/// What governs a read's access clock is therefore the *effective* word
/// [`File::open_flags`] reports, not the flags the open carried - see
/// [`File::read`].
///
/// It is the same number on both machines (`asm-generic`'s), unlike the
/// directory and no-follow bits.
pub const O_NOATIME: u32 = 0o1000000;

/// The `O_APPEND` open flag: every write lands at the end of the file,
/// whatever the description's cursor says.
///
/// It is the flag a log file is written with, and the reason it has to live on
/// the *description* rather than be folded into the open: the point is that
/// the position is re-read on every write, so a writer that has been running
/// since before somebody else appended to the file does not clobber their
/// bytes. `busybox syslogd` opens `/var/log/messages` with it, and a kernel
/// that ignores the flag writes the new line over the start of the old one -
/// which is what made the guest's log file a single line long for ever.
pub const O_APPEND: u32 = 0o2000;

/// The bits `fcntl(F_SETFL)` may replace. Linux's own `SETFL_MASK` has five
/// members (`O_APPEND`, `O_NONBLOCK`, `O_ASYNC`, `O_DIRECT`, `O_NOATIME`,
/// measured the q.c probe on Linux 7.2.14); this one carries the
/// three this kernel can serve honestly: [`O_APPEND`], [`O_NONBLOCK`] and
/// [`O_NOATIME`].
///
/// The two it does not carry are named residuals, not oversights. `O_ASYNC` is
/// *reported* in `F_GETFL` by Linux only when the inode has an `fasync` method
/// (a pipe or a socket) - `F_SETFL(O_ASYNC)` on a regular file returns 0 and the
/// bit never appears - and there is no SIGIO/fasync plumbing here, so reporting
/// it would be a success for a mechanism this kernel does not have. `O_DIRECT`
/// has no direct-I/O path here, and its number is *machine-specific* (x86
/// `0o40000`, aarch64 `0o200000`), so a shared mask cannot name one bit for both
/// machines. Both are recorded in `docs/uapi/05b-small-measured.md` §5.2.
///
/// The access mode is deliberately not a member. It is [`File::access`], the
/// one owner of that fact, and [`File::open_flags`] reports it *beside* this
/// word rather than inside it - which is what makes a caller's `F_SETFL` unable
/// to move it, as Linux's mask makes it unable to move `filp->f_flags`' mode.
/// The creation flags (`O_CREAT`, `O_EXCL`, `O_TRUNC`, `O_NOCTTY`) are not
/// members either: they are spent by the open itself, and Linux's `F_GETFL`
/// does not report them. Neither is `O_LARGEFILE`, which that kernel adds to
/// every path open and this one does not carry at all (`docs/uapi/` §5.2).
pub const SETFL_MASK: u32 = O_APPEND | O_NONBLOCK | O_NOATIME;

/// Whether a `fcntl(F_SETFL)` argument would *freshly* set `O_NOATIME` - the
/// 0->1 edge Linux's `setfl` guards with the owner/`CAP_FOWNER` check, and the
/// only edge it guards at all.
///
/// Pure so the syscall layer, which is `#[cfg(target_os = "none")]` and has no
/// host tests, can ask the same question the host pins. Measured on Linux 7.2.14
/// (the r.c/t.c/u.c probes): a stranger's fresh set is `EPERM` and
/// stores none of the word; re-affirming an already-set bit (1->1) and clearing
/// it (1->0, or `O_APPEND` without it) are both served. Linux's own shape is
/// `arg & O_NOATIME && !(old_flags & O_NOATIME)`, and `old_flags` here is the
/// word [`File::open_flags`] reports, not the flags the open carried.
pub fn setfl_fresh_noatime(arg: u32, old_flags: u32) -> bool {
    arg & O_NOATIME != 0 && old_flags & O_NOATIME == 0
}

/// The access-mode field: the two low bits of every open's flag word, which say
/// which way the description opens. [`File::access`] is their one owner, and
/// [`File::open_flags`] puts them back into the word it reports.
pub const O_ACCMODE: u32 = 0o3;

/// The bits an open's flag word spends on the *call* rather than on the
/// description, and which `fcntl(F_GETFL)` therefore does not report back: the
/// access mode (kept in [`File::access`]), the creation flags `O_CREAT`,
/// `O_EXCL`, `O_NOCTTY` and `O_TRUNC` (answered by the open itself, then
/// meaningless), and `O_CLOEXEC` - a *descriptor* flag, which is why `F_GETFD`
/// is the door that reports it.
///
/// What is *not* here is the measured half of the rule, and it is the reason
/// this constant exists at all. On a current host (`docs/notes/probes/probe_getfl.c`,
/// every call through `syscall(2)`) every one of these is absent from the word
/// an open reports, while everything else the caller asked for comes back:
/// `O_DIRECTORY` (`0x18000` for a directory opened `O_RDONLY|O_DIRECTORY`),
/// `O_NOFOLLOW` (`0x28000`), `O_PATH` (`0x200000`), `O_SYNC`
/// (`O_SYNC|O_DSYNC` both, `0x109001`), `O_ASYNC` (`0xa000`), `O_DIRECT`
/// (`0xc002`) and `O_NOATIME` (`0x48000`). The `0x8000` beside them is
/// `O_LARGEFILE`, which that kernel *adds* to every path open and this one
/// does not carry at all - so it is not in the word here, and `docs/uapi/` §5.2
/// says so.
pub const SPENT_AT_OPEN: u32 = O_ACCMODE
    // O_CREAT, O_EXCL, O_NOCTTY, O_TRUNC: the creation flags, which are the
    // same four numbers on both machines (the machine-specific ones are
    // O_DIRECTORY/O_NOFOLLOW/O_DIRECT/O_LARGEFILE, and none of those is spent).
    | 0o100 | 0o200 | 0o400 | 0o1000
    // O_CLOEXEC.
    | 0o200_0000;

/// `O_PATH`: the descriptor **names** its subject and does not open it, so
/// `read(2)`/`write(2)` answer `EBADF` while `fstat`, `fcntl(F_GETFL)` and the
/// `*at` family (as a dirfd) all work.
///
/// Measured on Linux 7.3.4 (the t.c probe): a regular file opened
/// `O_PATH` answers `EBADF` from both `read` and `write`, `fstat` reports the
/// real size, `F_GETFL` carries the bit, `F_DUPFD` works, an `O_PATH` open does
/// not move `atime`, and `O_PATH|O_NOFOLLOW` on a symlink gives the **link**.
///
/// This kernel recorded the flag for `F_GETFL` (via [`File::set_born`]) and never
/// acted on it, so `read` on an `O_PATH` descriptor **succeeded** - the one thing
/// such a descriptor exists to prevent.
pub const O_PATH: u32 = 0x20_0000;

/// The access mode a description was made under, as the low two bits of
/// `O_ACCMODE`. `File::read`/`File::write` refuse a mismatch with `EBADF`, which
/// is Linux's answer for `write()` on an `O_RDONLY` descriptor and the reverse,
/// and it is half of the word `fcntl(F_GETFL)` reports - so this is the *one*
/// owner of the fact, and nothing keeps a second copy of it in the status word.
///
/// The default is [`ACC_RDWR`] - permissive - because only the doors that know
/// a direction record one: a path `open`, `pipe2`'s two ends, and a door that
/// mints a readable-only description (`inotify_init1`). Everything else Linux
/// itself mints read-write (a socket, an `eventfd`, a `timerfd`, a `signalfd`,
/// an `epoll`, a `memfd`) inherits the default, which is the answer the host
/// gives those descriptors too. A forgotten `set_access` therefore leaves the
/// description permissive rather than wrongly refusing.
pub const ACC_RDONLY: u32 = 0;
pub const ACC_WRONLY: u32 = 1;
pub const ACC_RDWR: u32 = 2;

/// The machine-wide ceiling on live open file descriptions - Linux's
/// `fs.file-max`, whose own default is no ceiling here where the allocator
/// stops rather than reclaims. 65 536 is the number a machine with this heap
/// can hold several times over, and it is what bounds *all* descriptor tables
/// together: a process cannot open its way past it, and the standard three of
/// a new process are charged against it too.
pub const DEFAULT_FILE_MAX: usize = 65_536;

/// The live count and its ceiling. A value rather than two loose statics so
/// the host suite can exercise the count of a budget it owns, beside the
/// machine's one.
struct FileBudget {
    active: AtomicUsize,
    max: AtomicUsize,
}

impl FileBudget {
    const fn new(max: usize) -> FileBudget {
        FileBudget {
            active: AtomicUsize::new(0),
            max: AtomicUsize::new(max),
        }
    }

    /// One more description exists. Always counted, even past the ceiling:
    /// the refusal is the *install*'s (a description not in a table is a
    /// kernel-internal one, and the standard three of a new process must not
    /// fail because a user filled the budget), and a refused install drops the
    /// description through `File::drop`.
    fn acquire(&self) {
        self.active.fetch_add(1, Ordering::Relaxed);
    }

    fn release(&self) {
        self.active.fetch_sub(1, Ordering::Relaxed);
    }

    fn active(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }

    fn max(&self) -> usize {
        self.max.load(Ordering::Relaxed)
    }

    fn set_max(&self, max: usize) {
        self.max.store(max, Ordering::Relaxed);
    }

    fn over(&self) -> bool {
        self.active() > self.max()
    }
}

static FILE_BUDGET: FileBudget = FileBudget::new(DEFAULT_FILE_MAX);

/// The machine's live open file descriptions and their ceiling.
pub fn open_file_count() -> usize {
    FILE_BUDGET.active()
}

pub fn file_max() -> usize {
    FILE_BUDGET.max()
}

/// Set the machine's `fs.file-max`; the next install is judged against it.
pub fn set_file_max(max: usize) {
    FILE_BUDGET.set_max(max);
}

/// An open file description: an inode plus where the next read/write lands.
pub struct File {
    inode: Arc<dyn Inode>,
    pos: AtomicU64,
    /// The open flags `fcntl(F_GETFL/F_SETFL)` report. [`O_NONBLOCK`] and
    /// [`O_NOATIME`] change behavior; the rest are stored so a caller reads back
    /// what it wrote. A `F_SETFL` that sets `O_NOATIME` here is what makes a
    /// later read leave the inode's access clock alone - [`File::read`] consults
    /// the effective word, not the flags the open carried.
    status: core::sync::atomic::AtomicU32,
    /// The flags the open itself was asked for, minus [`SPENT_AT_OPEN`] - the
    /// half of `F_GETFL`'s word that no later call can change.
    ///
    /// Linux reports `filp->f_flags`, and `F_SETFL` rewrites it as
    /// `(arg & SETFL_MASK) | (old & ~SETFL_MASK)`: the flags an open recorded
    /// and `F_SETFL` has no member for are exactly the ones that stay. Keeping
    /// them here rather than in [`Self::status`] is what makes that split a
    /// fact of the structure rather than a mask applied on every read - and
    /// what makes a caller that compares `F_GETFL` against the word it opened
    /// with (rustix's `Dir`, a reopened `/proc/self/fd` entry) see its own
    /// flags instead of two of them. Measured on a current host first: see
    /// [`SPENT_AT_OPEN`].
    born: core::sync::atomic::AtomicU32,
    /// Whether this description was opened for writing - the question
    /// `close(2)` answers with `IN_CLOSE_WRITE` rather than
    /// `IN_CLOSE_NOWRITE`, recorded once at open because the flags word a
    /// description keeps is the changeable `F_SETFL` half, not the access
    /// mode it was opened under.
    opened_for_write: core::sync::atomic::AtomicBool,
    /// The `O_ACCMODE` this description was opened under, for the read/write
    /// `EBADF` refusal and for the half of `fcntl(F_GETFL)` it answers.
    /// [`ACC_RDWR`] unless a path `open`, a pipe end or a readable-only door
    /// recorded a narrower mode; see the `ACC_*` constants.
    access: AtomicU8,
    /// The path this description was opened by, when the caller that made it
    /// knew one.
    ///
    /// A directory needs this: `fchdir` has to hand the new cwd a name that
    /// `getcwd` can read back, and a name is not something an inode carries -
    /// one directory answers to as many names as there are edges to it.
    /// Recording the name at open time is exact and costs one string;
    /// recovering it later means searching the whole tree for the inode, which
    /// is both slow and, on a path that cannot be reached from the root, has
    /// no answer at all.
    label: RefLock<Option<alloc::string::String>>,
    /// The device number this description lives on, recorded at open from the
    /// same path the label keeps. `DEV_UNSET` until then.
    ///
    /// `st_dev` is a property of the *file*, and the two doors that report it
    /// have to agree. `stat(path)` looks the answer up by path; a descriptor
    /// cannot, and an inode does not name its own filesystem, so the fallback
    /// ([`crate::vfs::mount::dev_of_inode`]) can only match a mount by its
    /// *root* inode - a plain file inside a mount therefore answered the root
    /// filesystem's number while `stat` on the same path answered the mount's.
    /// A caller that locks a file and then verifies the name still names the
    /// inode it locked (the standard way to close the lock-file race, and what
    /// `wayland-backend` does on `wayland-N.lock`) compares exactly these two
    /// answers, so a disagreement is not a wrong number but a retry that never
    /// converges. Recording the number where the path *is* known fixes it at
    /// the source. See `NOTES.md` §7.4.
    dev: core::sync::atomic::AtomicU64,
    /// The `SIGIO` recipient this description carries: `F_SETOWN` writes it,
    /// `F_GETOWN` reads it, and it is what makes `O_ASYNC` mean something.
    ///
    /// It belongs to the **description** and not to the file or the process:
    /// Linux keeps it in `file->f_owner` (a `struct fown_struct`), so a `dup`
    /// shares it while a second `open` of the same file has its own - measured
    /// on Linux 7.3.4 (the gaps2.c probe): `F_SETOWN(fd,
    /// getpid())` then `F_GETOWN` on a `dup` reads the pid, and on a fresh
    /// `open` reads 0.
    ///
    /// The value is stored **as `F_GETOWN` reports it**, which is not the
    /// number `F_SETOWN` was given. Measured in the same run: a negative
    /// argument (a process *group*) reads back **0**, not its absolute value;
    /// `0` and `-1` both read 0; a positive pid reads back itself. So the field
    /// holds the answer and no second question is asked of it, and a group
    /// target is recorded as the 0 that says "this kernel has no signal
    /// delivery to a group here" rather than as a number a reader would have to
    /// re-sign.
    f_owner: core::sync::atomic::AtomicI32,
}

/// `File::dev` before an open has recorded one. `u64::MAX` is not a device
/// number this mount table ever issues, so it is a safe "nobody said".
const DEV_UNSET: u64 = u64::MAX;

impl Drop for File {
    /// Give the number back when the last description of this file goes.
    ///
    /// This is the other half of the claim [`File::new`] takes, and the reason
    /// it lives on `Drop` rather than on a `close` door: a description has as
    /// many descriptors as `dup` and `fork` care to make, and none of them is
    /// the owner - `i_count` reaches zero when the *last* reference goes,
    /// whatever released it. A `close(2)` that released the claim while a
    /// `dup` still stood would free a number a live descriptor reads, which is
    /// the very defect the claim exists to prevent.
    ///
    /// # This must not block
    ///
    /// It can run inside the task table's critical section (a process exit
    /// dropping its fd table, §6.181), so `release_number` is contracted to
    /// touch memory only and the block I/O waits for the next task-context
    /// allocator call - see [`crate::vfs::Inode::release_number`].
    fn drop(&mut self) {
        FILE_BUDGET.release();
        self.inode.release_number();
    }
}

impl File {
    /// A fresh description positioned at the start.
    pub fn new(inode: Arc<dyn Inode>) -> File {
        FILE_BUDGET.acquire();
        // Linux's orphan list, seen from the descriptor's side: while any
        // description of this inode is open, `unlink` may take the name but
        // not the number, so a caller that keeps writing through a descriptor
        // whose name went - which is what a compiler's incremental writer and
        // every `rename`-into-place do - still writes its own file. Without
        // this the number goes back to the allocator at `unlink`, the next
        // `create` takes it, the incarnation moves, and the next `write` on
        // the still-open descriptor answers `ESTALE` (`docs/notes/` §3.48).
        //
        // A node that does not recycle numbers answers the trait's empty
        // default here and in `Drop`, so the flag is what keeps the pairing
        // exact rather than the two calls being assumed to meet.
        inode.hold_number();
        File {
            inode,
            pos: AtomicU64::new(0),
            opened_for_write: core::sync::atomic::AtomicBool::new(false),
            access: AtomicU8::new(ACC_RDWR as u8),
            status: core::sync::atomic::AtomicU32::new(0),
            born: core::sync::atomic::AtomicU32::new(0),
            label: RefLock::new(None),
            dev: core::sync::atomic::AtomicU64::new(DEV_UNSET),
            f_owner: core::sync::atomic::AtomicI32::new(0),
        }
    }

    /// The `SIGIO` recipient this description carries - `F_GETOWN`'s answer.
    /// See the field's note for why a process *group* target reads back 0.
    pub fn f_owner(&self) -> i32 {
        self.f_owner.load(Ordering::Relaxed)
    }

    /// Record the recipient `F_SETOWN` was given, in the shape `F_GETOWN`
    /// reports. A negative `arg` names a process group; this kernel has no
    /// group-directed `SIGIO` delivery to store one for, so it records the 0
    /// `F_GETOWN` answers - which is what Linux answers for the same shape on
    /// this machine (measured, the gaps2.c probe).
    pub fn set_f_owner(&self, arg: i32) {
        self.f_owner
            .store(if arg > 0 { arg } else { 0 }, Ordering::Relaxed);
    }

    /// Record the filesystem this description was opened on.
    pub fn set_dev(&self, dev: u64) {
        self.dev.store(dev, core::sync::atomic::Ordering::Relaxed);
    }

    /// The filesystem id this description was opened on, if an open recorded
    /// one. `None` for a descriptor that no path made.
    pub fn dev(&self) -> Option<u64> {
        let dev = self.dev.load(core::sync::atomic::Ordering::Relaxed);
        (dev != DEV_UNSET).then_some(dev)
    }

    /// Record the path this description was opened by.
    pub fn set_label(&self, path: alloc::string::String) {
        crate::sync::irq::with(|cs| *self.label.borrow(cs).borrow_mut() = Some(path));
    }

    /// The path this description was opened by, if it was ever told.
    pub fn label(&self) -> Option<alloc::string::String> {
        crate::sync::irq::with(|cs| self.label.borrow(cs).borrow().clone())
    }

    /// The name `/proc/<pid>/fd` reports this descriptor by, which is also
    /// what `readlink` on one of those entries answers.
    ///
    /// The recorded label comes first: it is the path this very description
    /// was opened by, and the exact answer. Without one the tree is searched
    /// for the inode - a descriptor opened by another name, or made by `dup`
    /// over one that was - and failing that, Linux's spelling of the kind is
    /// the honest remainder: `pipe:[ino]` for a pipe, `socket:[ino]` for a
    /// socket, `anon:[ino]` for whatever else has no name anywhere.
    pub fn display_name(&self) -> alloc::string::String {
        if let Some(path) = self.label() {
            return if self.inode.name_is_gone() {
                alloc::format!("{path} (deleted)")
            } else {
                path
            };
        }
        // An anonymous inode has a name but no path: `anon_inode:[pidfd]` is
        // the inode's own spelling, and a tree search could only ever miss it.
        if let Some(name) = self.inode.fd_name() {
            return name;
        }
        if let Some(path) = super::global().path_of(&self.inode) {
            return if self.inode.name_is_gone() {
                alloc::format!("{path} (deleted)")
            } else {
                path
            };
        }
        let meta = self.inode.metadata();
        if self.inode.as_duplex().is_some() {
            alloc::format!("pipe:[{}]", meta.ino)
        } else if self.inode.socket_handle() != 0 {
            alloc::format!("socket:[{}]", meta.ino)
        } else {
            alloc::format!("anon:[{}]", meta.ino)
        }
    }

    pub fn metadata(&self) -> Metadata {
        self.inode.metadata()
    }

    pub fn inode(&self) -> Arc<dyn Inode> {
        self.inode.clone()
    }

    /// The identity of this open file description, as everything that
    /// arbitrates *per description* spells it.
    ///
    /// `flock` owns a whole-file lock by it, `EVIOCGRAB` claims a seat by it,
    /// and an evdev read has to know its own client by it, because those three
    /// questions have the same answer: one description is one reader, however
    /// many descriptors name it (`dup`, or an inherited fd - one address, one
    /// identity) and however few processes are involved (two `open`s are two
    /// addresses, two identities).
    ///
    /// It is the address of the `File` itself. Nothing dereferences it: it is
    /// a key, meaningful for exactly as long as the description is alive,
    /// which is what makes the address the right value to use.
    pub fn ofd(&self) -> u64 {
        self as *const File as u64
    }

    /// The open flag word, as `fcntl(F_GETFL)` reports it: the access mode the
    /// description was made under, OR'd with the flags it carries.
    ///
    /// Linux reports `filp->f_flags`, and the access mode is the half a caller
    /// most often reads the word for - glibc's streams ask
    /// `fcntl(F_GETFL) & O_ACCMODE` to learn which way a stream is open. The
    /// rest of its word is *the caller's own*: `O_DIRECTORY`, `O_NOFOLLOW`,
    /// `O_PATH`, `O_SYNC` and the others come back because the open recorded
    /// them, which is why a caller that compares the word against what it
    /// opened with agrees on Linux. Here the word is composed of three owners
    /// rather than one - the access mode, the [`SETFL_MASK`] half a later
    /// `F_SETFL` may replace, and the [`File::born`] half it may not - and the
    /// only thing Linux's word carries that this one does not is
    /// `O_LARGEFILE`, which this kernel neither defines nor invents
    /// (`docs/uapi/` §5.2).
    pub fn open_flags(&self) -> u32 {
        self.access() | (self.status() & SETFL_MASK) | self.born()
    }

    /// The flags the open recorded that no later call can change - the half of
    /// [`Self::open_flags`] that survives an `F_SETFL`.
    pub fn born(&self) -> u32 {
        self.born.load(Ordering::Relaxed) & !SETFL_MASK
    }

    /// Whether the descriptor is an **`O_PATH`** one: it names its subject and
    /// does not open it, so every door that would touch the file's *contents*
    /// answers `EBADF`.
    ///
    /// One predicate because several doors owe the same answer and a second
    /// spelling of it is how a door gets forgotten - this kernel enforced
    /// `O_PATH` on `read`/`write` only, so `fchmod(O_PATH_fd)` **changed the
    /// file's mode** and `getdents64(O_PATH_fd)` **listed the directory** where
    /// Linux answers `EBADF` from both (measured, the t.c probe,
    /// `docs/notes/` §6.178).
    pub fn is_path_only(&self) -> bool {
        self.born.load(Ordering::Relaxed) & O_PATH != 0
    }

    /// Record the flag word the open was asked for. [`SPENT_AT_OPEN`]'s bits
    /// are dropped, because Linux's `F_GETFL` does not report them: the
    /// creation flags are answered by the open itself, `O_CLOEXEC` lives on the
    /// *descriptor* (`FD_CLOEXEC`), and the access mode is already the field
    /// [`Self::access`] owns.
    ///
    /// The caller passes the word it means to report: for an `O_PATH` open that
    /// is the **folded** word, which needs the machine's `O_DIRECTORY` and
    /// `O_NOFOLLOW` numbers and so is the syscall layer's to compute
    /// (`open_linux`'s `recorded`). The reason it must be folded rather than
    /// masked here is measured and stated there: Linux's `build_open_flags`
    /// answers `F_GETFL = O_PATH|O_NOFOLLOW` for an open asked for with seven
    /// flags.
    ///
    /// A door that mints a description without knowing a flag word - a socket,
    /// an `eventfd`, a pipe end - leaves this at zero, which is what Linux
    /// reports for all of them (measured: `pipe()`'s ends answer `0` and `1`,
    /// a socket and an `eventfd` `2`, an `inotify` `0`).
    pub fn set_born(&self, flags: u32) {
        self.born.store(flags & !SPENT_AT_OPEN, Ordering::Relaxed);
    }

    /// The changeable open flags the description carries - what
    /// `fcntl(F_SETFL)` and `ioctl(FIONBIO)` write, and the half of
    /// [`Self::open_flags`] that is theirs to change.
    pub fn status(&self) -> u32 {
        self.status.load(Ordering::Relaxed)
    }

    /// Replace the flags `fcntl(F_SETFL)` may change.
    ///
    /// Only [`SETFL_MASK`] is replaced, which is Linux's rule rather than a
    /// simplification of it: `filp->f_flags` is rewritten as
    /// `(arg & SETFL_MASK) | (old & ~SETFL_MASK)`, so a caller can neither
    /// change the access mode (the mask has no member for it) nor clear it.
    /// Measured on a current host: an `O_WRONLY` descriptor asked for
    /// `O_NONBLOCK` alone still reports `O_WRONLY|O_NONBLOCK` from `F_GETFL`,
    /// and one asked for `O_RDWR` or `O_RDONLY` reports `O_WRONLY` unchanged.
    /// A word-wide store instead reopens the description's direction to
    /// `O_RDONLY` for the reading, and `F_SETFL(O_RDWR)` reports a write the
    /// description is not allowed to do.
    pub fn set_status(&self, flags: u32) {
        self.status.store(flags & SETFL_MASK, Ordering::Relaxed);
    }

    pub fn pos(&self) -> u64 {
        self.pos.load(Ordering::Relaxed)
    }

    pub fn set_pos(&self, new_pos: u64) {
        self.pos.store(new_pos, Ordering::Relaxed);
    }

    pub fn read(&self, buf: &mut [u8]) -> VfsResult<usize> {
        // The whole prefix, in Linux's order and through the one place that
        // spells it: wrong mode, then the descriptor-with-no-file case, then
        // the node's kind.
        self.pre_read()?;
        // Then the kind, and still before the buffer: a directory is not a byte
        // stream, and Linux asks *which kind* before it asks how many bytes -
        // measured on a current host (`docs/notes/probes/probe_dir_io.c`, Linux 7.2.9),
        // `read(dir, buf, 0)` answers `EISDIR` (21) exactly as `read(dir, buf,
        // 16)` does, where the same zero count on a file is `0`. The rule is
        // Linux's directory `f_op`'s own reader (`read = generic_read_dir`,
        // which returns `-EISDIR`) rather than a decision any door makes, and
        // this is the one door `read`, `pread64`, `readv` and `preadv` all come
        // through - which is why it is asked here instead of in four callers.
        // The write half needs no twin, and that is measured rather than
        // assumed: a directory cannot be *opened* for writing at all
        // (`open(dir, O_RDWR)` and `open(dir, O_WRONLY)` are both `EISDIR`,
        // refused where the description is made), so `EBADF` from
        // [`Self::check_writable`] is the whole of what a caller meets there.
        // A descriptor that is not a file at all answers `EBADF` before the
        // kind is asked: a mount descriptor reports the root directory, and
        // Linux's `read(2)` on one is `EBADF` rather than `EISDIR` - the object
        // is a descriptor with no file behind it, not a directory being read.
        // A zero-length read is `vfs_read`'s own short-circuit: the file is not
        // touched at all, and here that is a rule with a consequence rather
        // than a courtesy. A *message* - what a datagram socket holds - is
        // consumed by a receive, so passing an empty buffer down to the node
        // would eat a datagram and answer 0 for it. The `recv(2)` family is the
        // other half of that pair and *does* consume a message with no data
        // room (a zero-byte message is a message: eudev's worker channel is
        // nothing but zero-byte messages), which is why the short-circuit
        // belongs to this door and not to the socket.
        //
        // The anonymous-inode family is the exception, and it is measured
        // rather than reasoned: Linux's pidfd has no read method at all, so
        // `read(pidfd, buf, 0)` is `EINVAL` where the same call on a regular
        // file is 0 (the probe_zero.c probe). Answering 0 here would tell a
        // caller its zero-length read was fine on a descriptor that cannot
        // read one byte.
        if buf.is_empty() && !matches!(self.inode.metadata().kind, NodeKind::Anon { .. }) {
            return Ok(0);
        }
        let pos = self.pos.load(Ordering::Relaxed);
        // The description is named, not just its position: a node whose answer
        // depends on *which* client is asking - an evdev node's is, because its
        // events belong to whoever holds `EVIOCGRAB` - cannot tell who that is
        // from an offset alone.
        let n = self.inode.read_at_client(pos, buf, self.ofd())?;
        self.pos.fetch_add(n as u64, Ordering::Relaxed);
        // Linux's `file_accessed`: a read that moved bytes touches the file's
        // access clock, unless the description said `O_NOATIME`. The flag is
        // asked *here* rather than inside each `read_at` because it belongs to
        // the description, and because this is the one door `read`, `pread`,
        // `readv` and `preadv` all come through. A failed read touches
        // nothing - the write is after the `?` for the same reason Linux's is.
        //
        // It is the *effective* word [`Self::open_flags`] that decides, not
        // [`Self::born`]: `O_NOATIME` is a [`SETFL_MASK`] member, so a `F_SETFL`
        // may add it to a description that never opened with it or take it back
        // from one that did. Consult `born()` here and a `F_SETFL(O_NOATIME)`
        // would report the bit yet still move the clock - the success-without-
        // teeth this kernel refuses to answer. Measured (the r.c probe, Linux 7.2.14): with atime forced to 1000000000, a plain read
        // moves it, `F_SETFL(O_NOATIME)` + read leaves it, and clearing the bit
        // moves it again.
        if n > 0 && self.open_flags() & O_NOATIME == 0 {
            let _ = self.inode.touch_atime(crate::vfs::now_seconds());
        }
        Ok(n)
    }

    /// Record the access mode the description was opened under, for the
    /// close-time `IN_CLOSE_WRITE`/`IN_CLOSE_NOWRITE` question.
    pub fn mark_opened_for(&self, write: bool) {
        self.opened_for_write
            .store(write, core::sync::atomic::Ordering::Relaxed);
    }

    /// Record the `O_ACCMODE` a path `open` - or a door that knows a direction
    /// itself, `pipe2`'s two ends and `inotify_init1` - made this description
    /// under, so the read/write entry points can refuse a mismatch with `EBADF`
    /// as Linux does and so `fcntl(F_GETFL)` reports the mode it was made with.
    /// The argument is the low two bits of the open flags (`0` read, `1` write,
    /// `2` read-write).
    pub fn set_access(&self, accmode: u32) {
        self.access.store((accmode & 0o3) as u8, Ordering::Relaxed);
    }

    /// The `O_ACCMODE` this description was made under - the write half of
    /// [`Self::open_flags`], and the question [`Self::may_write`] answers.
    pub fn access(&self) -> u32 {
        self.access.load(Ordering::Relaxed) as u32
    }

    /// The `read(2)` door refuses an `O_WRONLY` descriptor with `EBADF` - Linux's
    /// answer, and the check is here rather than in each handler so every read
    /// path (`read`/`readv`/`pread`/`preadv2`) shares it. A zero-length read still
    /// short-circuits first only when the mode permits reading at all; Linux
    /// refuses the wrong-mode `read(2, buf, 0)` with `EBADF` too.
    ///
    /// **An `O_PATH` descriptor is not readable either**, and the two refusals
    /// share this door because they are one question: Linux's `f_mode` has no
    /// `FMODE_READ` for either. The door is `may_read`'s primitive, so every
    /// caller that asks it - `readahead` among them - gets `O_PATH` right
    /// without naming the flag, which is the arrangement item 297 recommended
    /// and item 303 found five doors had stepped around by calling
    /// `Inode::read_at` directly.
    pub(crate) fn check_readable(&self) -> VfsResult<()> {
        if self.is_path_only() || self.access() == ACC_WRONLY {
            return Err(VfsError::BadFd);
        }
        Ok(())
    }

    /// Every judgement a `read`-shaped call makes **before** it looks at the
    /// caller's buffer, in the order Linux makes them.
    ///
    /// This exists because the buffer is judged by the syscall layer - it is
    /// the layer that holds the user pointer - while the descriptor and the
    /// node are judged here, and Linux asks them in this order. Measured on a
    /// current host (Linux 7.2.14, the o.c/z.c/x.c probes):
    /// `read(-1, BAD, 8)` is `EBADF`, `read(dir, BAD, 8)` is `EISDIR`, and
    /// only a describable, readable, non-directory node goes on to answer
    /// `EFAULT` for a buffer the caller cannot write. A door that validated
    /// the buffer first answered `EFAULT` to all three - the divergence
    /// `docs/notes/` §6.133 records.
    ///
    /// It is the same set of questions [`Self::read`] asks, in the same order,
    /// called from both because two spellings of one prefix is how the two
    /// doors come to disagree.
    pub(crate) fn pre_read(&self) -> VfsResult<()> {
        // `O_PATH` first: it is a descriptor that **names** and does not open,
        // so reading it is `EBADF` whatever the access mode says - and it comes
        // before every other check, because the access-mode one would answer
        // `EBADF` for a different reason and a directory one `EISDIR`.
        //
        // Measured on Linux 7.3.4 (the t.c probe): a regular file
        // opened `O_PATH` answers `EBADF` from `read(2)` **and** from
        // `write(2)`, while `fstat` works and reports the real size. This kernel
        // recorded the flag for `F_GETFL` and never acted on it, so a `read` on
        // an `O_PATH` descriptor **succeeded** - the one thing such a descriptor
        // exists to prevent.
        if self.is_path_only() {
            return Err(VfsError::BadFd);
        }
        self.check_readable()?;
        if self.inode.refuses_file_io() {
            return Err(VfsError::BadFd);
        }
        if self.inode.metadata().kind == NodeKind::Dir {
            return Err(VfsError::IsDir);
        }
        Ok(())
    }

    /// The write half of [`Self::pre_read`]: the wrong-mode refusal, the
    /// inode's own flags, and the append-only rule, all of which Linux answers
    /// before it touches the caller's bytes.
    pub(crate) fn pre_write(&self) -> VfsResult<()> {
        // The write half of the same rule, and the same measurement: `write(2)`
        // on an `O_PATH` descriptor is `EBADF`, before the access mode is asked.
        if self.is_path_only() {
            return Err(VfsError::BadFd);
        }
        self.check_writable()?;
        crate::vfs::may_modify(&self.inode)?;
        if crate::vfs::is_append_only(&self.inode)
            && self.status.load(Ordering::Relaxed) & O_APPEND == 0
        {
            return Err(VfsError::NotPermitted);
        }
        Ok(())
    }

    /// The `write(2)` door refuses an `O_RDONLY` descriptor with `EBADF`, the same
    /// per-description rule as [`Self::check_readable`], covering
    /// `write`/`writev`/`pwrite`/`pwritev2`/`splice`/`copy_file_range`.
    pub(crate) fn check_writable(&self) -> VfsResult<()> {
        if self.may_write() {
            Ok(())
        } else {
            Err(VfsError::BadFd)
        }
    }

    /// Whether this description may change the file's bytes at all - the fact
    /// behind [`Self::check_writable`], asked directly by the operations that
    /// write without being a `write(2)`: `ftruncate` and `fallocate`, which owe
    /// their own errno (`EINVAL` and `EBADF`) rather than the door's.
    ///
    /// Every "does this descriptor allow a write" question goes through here.
    /// Two spellings of the same rule is how a third mode - or a fourth
    /// write-shaped operation - comes to be enforced in one place and missed in
    /// the other.
    pub(crate) fn may_write(&self) -> bool {
        // An `O_PATH` descriptor writes nothing, whatever access bits the open
        // was spelled with: Linux sets `acc_mode = 0` for it, so `f_mode` has
        // no `FMODE_WRITE`. Measured on Linux 7.3.4
        // (the matrix.c probe): `fallocate`, `ftruncate`,
        // `copy_file_range` into it and `splice` into it are all `EBADF` on an
        // `O_PATH|O_WRONLY` descriptor. Without this clause that spelling
        // carried `ACC_WRONLY` here and `fallocate` **grew the file from 10
        // bytes to 4096** on the guest - a descriptor that exists to name a file
        // granting the right to write it, which is the whole inversion `O_PATH`
        // is.
        !self.is_path_only() && self.access() != ACC_RDONLY
    }

    /// Whether this description was opened for writing.
    pub fn opened_for_write(&self) -> bool {
        self.opened_for_write
            .load(core::sync::atomic::Ordering::Relaxed)
    }

    /// Write at the description's cursor, advancing it.
    ///
    /// Reports the `IN_MODIFY` a watcher on the file hears: one write is one
    /// event. Doors that write their call in several pieces (a vectored write,
    /// a copy cut into chunks) call [`Self::write_quiet`] instead and report
    /// the single event themselves.
    pub fn write(&self, buf: &[u8]) -> VfsResult<usize> {
        self.write_reporting(buf, true)
    }

    /// [`Self::write`] with the `IN_MODIFY` report suppressed.
    ///
    /// The vectored and copy doors write their whole call through this and say
    /// the one event themselves, because Linux's `fsnotify_modify` is once per
    /// *call* however many iovecs or chunks it wrote - measured on a current
    /// host (`docs/notes/probes/probe_inotify_modify.c`): a two-iovec `writev`/
    /// `pwritev`/`pwritev2`, a 10 KB `copy_file_range` (three chunks),
    /// `sendfile` and a pipe-to-file `splice` each answer exactly one record,
    /// where the same kernel reports one *per* iovec when the pieces are
    /// separate calls.
    pub(crate) fn write_quiet(&self, buf: &[u8]) -> VfsResult<usize> {
        self.write_reporting(buf, false)
    }

    fn write_reporting(&self, buf: &[u8], report: bool) -> VfsResult<usize> {
        // Wrong mode, then the inode's own flags - Linux's `rw_verify_area`,
        // which is a fact about the *file* and so is re-asked on every write
        // rather than trusted from the open. Both live in `pre_write` because
        // the syscall layer has to ask the same two questions before it looks
        // at the caller's bytes, and one prefix spelled twice is how the two
        // doors come to disagree.
        self.pre_write()?;
        let status = self.status.load(Ordering::Relaxed);
        // `O_APPEND` decides the position here rather than at the open,
        // because that is what the flag promises: the end of the file *now*,
        // re-read on every write, so a description held open while somebody
        // else appends does not overwrite what they wrote. A regular file is
        // the only thing the flag means anything for - a pipe or a terminal
        // has no end to append at, and its offset is ignored anyway - so the
        // size is asked of the inode only for one.
        let pos = if status & O_APPEND != 0 && self.inode.metadata().kind == NodeKind::File {
            self.inode.metadata().size
        } else {
            self.pos.load(Ordering::Relaxed)
        };
        let n = self.inode.write_at_client(pos, buf, self.ofd())?;
        self.pos.fetch_add(n as u64, Ordering::Relaxed);
        // `remove_privs` on every write that moved bytes, and the `IN_MODIFY`
        // report unless the calling door owns the one event of its whole call
        // (`report = false` above). Kernel-internal writers that must report
        // nothing at all (the rename copy) call `Inode::write_at` directly.
        if n > 0 {
            // Bytes moved, so the set-id bits go unless `CAP_FSETID` spares
            // them - Linux's `file_remove_privs`, and the reason a set-uid
            // program cannot be handed over by being edited in place. A write
            // that wrote *nothing* costs nothing, which is why this sits inside
            // the `n > 0`: measured on a current host
            // (`docs/notes/probes/probe_suid_write.c`), a zero-length write leaves
            // `4755` where a one-byte one stores `0755`.
            crate::vfs::remove_privs(&self.inode);
            if report {
                crate::vfs::inotify::emit_write(&self.inode);
                crate::vfs::fanotify::notice_modify(&self.inode);
            }
        }
        Ok(n)
    }
}

/// One process's descriptors: one slot per fd, `None` is free, and slots are
/// reused lowest-first, which is what the fd contract promises callers may
/// assume.
pub struct FdTable {
    slots: RefLock<Slots>,
    /// The `RLIMIT_NOFILE` soft ceiling: no descriptor may be allocated at a
    /// number at or above it. Seeded from the default and lifted by
    /// `setrlimit`; inherited whole across `fork`.
    nofile: RefLock<usize>,
}

/// How many descriptors one block of the table describes.
///
/// A block costs `1024 * 8` bytes for the descriptions and `1024 * 4` for the
/// flags - 8 KiB and 4 KiB, an order-1 and an order-0 allocation. Linux's
/// descriptor table is a radix tree of such small nodes and never asks for one
/// contiguous run; this table used to be a single `Vec`, whose growth asked for
/// `capacity * 8` in one piece - 1 245 184 bytes at the 155 648th slot, order 9,
/// which a fragmented machine refuses even with a gigabyte free (`docs/notes/`
/// §8.0.6). Splitting it into blocks removes that demand: the largest ask is
/// fixed at one block, however many descriptors a process opens.
const FD_CHUNK: usize = 1024;

/// One process's descriptions, handed over in blocks - what
/// [`FdTable::take_all`](FdTable::take_all) answers and the scheduler parks.
pub type FileBatch = alloc::vec::Vec<alloc::vec::Vec<Arc<File>>>;

/// The descriptor slots, in fixed blocks.
///
/// Indexing is `fd / FD_CHUNK` for the block and `fd % FD_CHUNK` inside it, so
/// nothing about the shape leaks to callers - the fd contract is the numbers,
/// which are unchanged. `len` is the high-water mark: how many slots have ever
/// been described, which `close_range(2)` needs as a bound and `select(2)` as
/// the table's capacity.
struct Slots {
    blocks: alloc::vec::Vec<alloc::vec::Vec<Option<Arc<File>>>>,
    flags: alloc::vec::Vec<alloc::vec::Vec<u32>>,
    len: usize,
}

impl Slots {
    fn new() -> Slots {
        Slots {
            blocks: alloc::vec::Vec::new(),
            flags: alloc::vec::Vec::new(),
            len: 0,
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    /// Open one more block, or answer the machine's refusal.
    ///
    /// Both halves ask for their room before they take it, so a machine that
    /// cannot serve an 8 KiB block refuses the descriptor instead of ending
    /// through `handle_alloc_error`.
    fn open_block(&mut self) -> VfsResult<()> {
        let mut block: alloc::vec::Vec<Option<Arc<File>>> = alloc::vec::Vec::new();
        block
            .try_reserve_exact(FD_CHUNK)
            .map_err(|_| VfsError::NoMemory)?;
        block.resize_with(FD_CHUNK, || None);
        let mut flag_block: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        flag_block
            .try_reserve_exact(FD_CHUNK)
            .map_err(|_| VfsError::NoMemory)?;
        flag_block.resize(FD_CHUNK, 0);
        self.blocks.try_reserve(1).map_err(|_| VfsError::NoMemory)?;
        self.flags.try_reserve(1).map_err(|_| VfsError::NoMemory)?;
        self.blocks.push(block);
        self.flags.push(flag_block);
        Ok(())
    }

    /// Describe slots up to and including `fd`, opening blocks as they are
    /// needed. A hole between the high-water mark and `fd` reads as free.
    fn describe_up_to(&mut self, fd: usize) -> VfsResult<()> {
        while self.len <= fd {
            if self.len.is_multiple_of(FD_CHUNK) {
                self.open_block()?;
            }
            self.len += 1;
        }
        Ok(())
    }

    fn slot(&self, fd: usize) -> Option<&Option<Arc<File>>> {
        if fd >= self.len {
            return None;
        }
        self.blocks.get(fd / FD_CHUNK)?.get(fd % FD_CHUNK)
    }

    fn slot_mut(&mut self, fd: usize) -> Option<&mut Option<Arc<File>>> {
        if fd >= self.len {
            return None;
        }
        self.blocks.get_mut(fd / FD_CHUNK)?.get_mut(fd % FD_CHUNK)
    }

    fn flag(&self, fd: usize) -> Option<u32> {
        if fd >= self.len {
            return None;
        }
        self.flags.get(fd / FD_CHUNK)?.get(fd % FD_CHUNK).copied()
    }

    fn flag_mut(&mut self, fd: usize) -> Option<&mut u32> {
        if fd >= self.len {
            return None;
        }
        self.flags.get_mut(fd / FD_CHUNK)?.get_mut(fd % FD_CHUNK)
    }

    /// The lowest free slot at or above `from`, or the high-water mark when
    /// every slot from there up is taken.
    fn first_free_from(&self, from: usize) -> usize {
        for fd in from..self.len {
            if matches!(self.slot(fd), Some(None)) {
                return fd;
            }
        }
        self.len
    }

    /// Every open descriptor with its number, in number order.
    fn open_entries(&self) -> alloc::vec::Vec<(usize, Arc<File>)> {
        let mut open = alloc::vec::Vec::new();
        for fd in 0..self.len {
            if let Some(Some(file)) = self.slot(fd) {
                open.push((fd, file.clone()));
            }
        }
        open
    }

    /// Empty the table, returning the descriptions it held in blocks.
    ///
    /// In blocks, not in one vector: a process can exit holding as many
    /// descriptors as it opened - 180 000 in the probe that found this - and a
    /// single flat collector asked for 2 MiB in one piece once its length
    /// doubled (`allocation failed: 2097152 bytes aligned 8`, `docs/notes/`
    /// §8.0.6). A block is 1024 eight-byte entries, order 1, whatever the
    /// process was holding.
    fn take_all(&mut self) -> FileBatch {
        let mut blocks: FileBatch = alloc::vec::Vec::new();
        for fd in 0..self.len {
            let Some(Some(file)) = self.slot_mut(fd).map(|entry| entry.take()) else {
                continue;
            };
            let needs_block = match blocks.last() {
                Some(block) => block.len() == FD_CHUNK,
                None => true,
            };
            if needs_block {
                let mut block: alloc::vec::Vec<Arc<File>> = alloc::vec::Vec::new();
                let _ = block.try_reserve_exact(FD_CHUNK);
                blocks.push(block);
            }
            if let Some(block) = blocks.last_mut() {
                block.push(file);
            }
        }
        self.blocks.clear();
        self.flags.clear();
        self.len = 0;
        blocks
    }
}

/// The descriptor allowance a process starts with, matching the default
/// `RLIMIT_NOFILE` the scheduler seeds each task with.
const DEFAULT_NOFILE: usize = 1024;

impl FdTable {
    pub fn new() -> FdTable {
        FdTable {
            slots: RefLock::new(Slots::new()),
            nofile: RefLock::new(DEFAULT_NOFILE),
        }
    }

    /// A table holding only the three descriptors every POSIX program assumes
    /// it was born with: one description of the console each for input,
    /// output and error.
    pub fn with_standard(tty: Arc<dyn Inode>) -> FdTable {
        let table = FdTable::new();
        table.push_standard(tty);
        table
    }

    /// Hand over every description the table holds, leaving it empty.
    ///
    /// This is what a process exit does with its descriptors. The table itself
    /// has to stay - a zombie still has a slot, and its pid still has to answer
    /// `wait` - but nothing the process had open may stay open: a pipe whose
    /// write end outlived its writer never reports end-of-file, and the reader
    /// at the other end waits forever.
    ///
    /// The descriptions are *returned*, not dropped. Dropping one can wake
    /// whoever was blocked on it, and the caller may be holding locks that wake
    /// would need; the returned vector is dropped by whoever is safe to do it.
    pub fn take_all(&self) -> FileBatch {
        crate::sync::irq::with(|cs| self.slots.borrow(cs).borrow_mut().take_all())
    }

    /// Every open descriptor with its number, in number order: what
    /// `/proc/<pid>/fd` is a listing of.
    ///
    /// Only the open ones are listed - Linux's own rule. A closed slot keeps
    /// no name, and a listing that carried its number would point tools at an
    /// entry that answers `ENOENT` on the very next lookup. Each entry carries
    /// the number it actually occupies, so the numbers stay the process's own
    /// whether or not anything below has been closed.
    pub fn open_files(&self) -> alloc::vec::Vec<(RawFd, Arc<File>)> {
        crate::sync::irq::with(|cs| {
            self.slots
                .borrow(cs)
                .borrow()
                .open_entries()
                .into_iter()
                .map(|(fd, file)| (fd as RawFd, file))
                .collect()
        })
    }

    /// Add fds 0, 1 and 2 over one inode. Without them the first `pipe()`
    /// would be handed fd 0.
    fn push_standard(&self, tty: Arc<dyn Inode>) {
        for _ in 0..3 {
            // The three standard descriptors are below `RLIMIT_NOFILE`'s soft
            // default, and they bypass the machine-wide file budget: a process
            // must be born with the descriptors POSIX promises even while a
            // user has filled `fs.file-max`.
            self.install_unchecked(Arc::new(File::new(tty.clone())))
                .expect("standard descriptors fit under the default ceiling");
        }
    }

    /// A copy of this table: the same numbers naming the same open file
    /// descriptions, with the same per-descriptor flags.
    ///
    /// This is what `fork` gives a child, and the distinction it draws is the
    /// whole of POSIX's inheritance rule. The *descriptions* are shared - both
    /// processes read and write through one open file, sharing one file
    /// position - but the *numbering* is not: closing fd 3 in the parent must
    /// not close it in the child, and a `dup2` on one side must not move the
    /// other. Handing the child the same `Arc<FdTable>` would make all of that
    /// leak across, and a shell's pipeline - which is nothing but `dup2` and
    /// `close` on both sides of a fork - would close the parent's own pipe ends
    /// out from under it.
    pub fn duplicate(&self) -> FdTable {
        let copy = FdTable::new();
        crate::sync::irq::with(|cs| {
            let slots = self.slots.borrow(cs).borrow();
            let nofile = *self.nofile.borrow(cs).borrow();
            let mut fresh = Slots::new();
            fresh.blocks = slots.blocks.clone();
            fresh.flags = slots.flags.clone();
            fresh.len = slots.len;
            *copy.slots.borrow(cs).borrow_mut() = fresh;
            *copy.nofile.borrow(cs).borrow_mut() = nofile;
        });
        copy
    }

    /// Raise or lower the descriptor ceiling - what `setrlimit(RLIMIT_NOFILE)`
    /// does to the process's table. A value past `usize`'s range (an
    /// `RLIM_INFINITY` of `u64::MAX`) is taken as "no practical cap".
    pub fn set_nofile(&self, n: u64) {
        crate::sync::irq::with(|cs| {
            *self.nofile.borrow(cs).borrow_mut() = n as usize;
        });
    }

    /// The current ceiling, for tests and `/proc`.
    pub fn nofile(&self) -> usize {
        crate::sync::irq::with(|cs| *self.nofile.borrow(cs).borrow())
    }

    pub fn install(&self, file: Arc<File>) -> VfsResult<RawFd> {
        crate::sync::irq::with(|cs| {
            let mut slots = self.slots.borrow(cs).borrow_mut();
            let cap = *self.nofile.borrow(cs).borrow();
            let slot = slots.first_free_from(0);
            // A new descriptor at or past the ceiling is EMFILE, not growth -
            // this is the line `RLIMIT_NOFILE` draws, and the reason the table
            // no longer grows without bound.
            if slot >= cap {
                return Err(VfsError::TooManyDescriptors);
            }
            slots.describe_up_to(slot)?;
            if FILE_BUDGET.over() {
                return Err(VfsError::FileTableFull);
            }
            if let Some(entry) = slots.slot_mut(slot) {
                *entry = Some(file);
            }
            if let Some(word) = slots.flag_mut(slot) {
                *word = 0;
            }
            Ok(slot as RawFd)
        })
    }

    /// [`install`](Self::install) with no global file budget - only the
    /// standard three of a new process, which must not fail because a user has
    /// filled the machine's `fs.file-max`. The description itself is still
    /// charged to [`FILE_BUDGET`] by `File::new`; this skips only the check, so
    /// a process is born with the descriptors POSIX promises.
    fn install_unchecked(&self, file: Arc<File>) -> VfsResult<RawFd> {
        crate::sync::irq::with(|cs| {
            let mut slots = self.slots.borrow(cs).borrow_mut();
            let cap = *self.nofile.borrow(cs).borrow();
            let slot = slots.first_free_from(0);
            if slot >= cap {
                return Err(VfsError::TooManyDescriptors);
            }
            slots.describe_up_to(slot)?;
            if let Some(entry) = slots.slot_mut(slot) {
                *entry = Some(file);
            }
            if let Some(word) = slots.flag_mut(slot) {
                *word = 0;
            }
            Ok(slot as RawFd)
        })
    }

    /// [`install`](Self::install) with a floor: the descriptor handed back is
    /// the lowest free one at or above `at`, which is what `fcntl(F_DUPFD)`
    /// promises. A free slot below the floor is left alone - the caller asked
    /// for a number it can keep out of the way of something else.
    pub fn install_at_least(&self, file: Arc<File>, at: RawFd) -> VfsResult<RawFd> {
        crate::sync::irq::with(|cs| {
            let mut slots = self.slots.borrow(cs).borrow_mut();
            let cap = *self.nofile.borrow(cs).borrow();
            let at = (at.max(0)) as usize;
            let slot = slots.first_free_from(at);
            if slot >= cap {
                return Err(VfsError::TooManyDescriptors);
            }
            slots.describe_up_to(slot)?;
            if let Some(entry) = slots.slot_mut(slot) {
                *entry = Some(file);
            }
            if let Some(word) = slots.flag_mut(slot) {
                *word = 0;
            }
            Ok(slot as RawFd)
        })
    }

    /// The description `fd` names. Cloned out rather than borrowed: a read can
    /// block for a line, and no lock may be held while it does.
    fn get(&self, fd: RawFd) -> VfsResult<Arc<File>> {
        crate::sync::irq::with(|cs| {
            let slots = self.slots.borrow(cs).borrow();
            slots
                .slot(usize::try_from(fd).unwrap_or(usize::MAX))
                .cloned()
                .flatten()
                .ok_or(VfsError::BadFd)
        })
    }

    /// Release an fd. The description dies when the last fd naming it does.
    pub fn close(&self, fd: RawFd) -> VfsResult<()> {
        crate::sync::irq::with(|cs| {
            let mut slots = self.slots.borrow(cs).borrow_mut();
            let slot = usize::try_from(fd).map_err(|_| VfsError::BadFd)?;
            slots
                .slot_mut(slot)
                .filter(|entry| entry.is_some())
                .ok_or(VfsError::BadFd)?
                .take();
            Ok(())
        })
    }

    /// Make `new` name what `old` names, closing whatever `new` named first.
    /// Equal numbers are a successful no-op, which is how POSIX spells a
    /// duplicate that is already where it was asked to go.
    pub fn dup2(&self, old: RawFd, new: RawFd) -> VfsResult<RawFd> {
        let file = self.get(old)?;
        self.install_at(file, new)?;
        Ok(new)
    }

    /// Put `file` at `new` in this table, dropping whatever was there.
    ///
    /// The cross-table half of [`dup2`](Self::dup2), and the whole of what
    /// starting a process with a redirected descriptor needs: a child's table
    /// is built fresh, and the descriptions it should hold live in whoever is
    /// starting it.
    pub fn install_at(&self, file: Arc<File>, new: RawFd) -> VfsResult<()> {
        let slot = usize::try_from(new).map_err(|_| VfsError::BadFd)?;
        crate::sync::irq::with(|cs| -> VfsResult<()> {
            let mut slots = self.slots.borrow(cs).borrow_mut();
            slots.describe_up_to(slot)?;
            if let Some(entry) = slots.slot_mut(slot) {
                *entry = Some(file);
            }
            if let Some(word) = slots.flag_mut(slot) {
                *word = 0;
            }
            Ok(())
        })
    }

    /// How many slots the table has ever grown to - the bound a
    /// `close_range(2)` walk needs.
    ///
    /// A caller passes `last` as a `u32` and may say `~0`, which is four
    /// billion numbers; the table holds at most `RLIMIT_NOFILE` of them, and
    /// walking the range without this bound is four billion critical sections
    /// for a machine that has twenty descriptors open.
    pub fn slot_count(&self) -> usize {
        crate::sync::irq::with(|cs| self.slots.borrow(cs).borrow().len())
    }

    /// The descriptor numbers this table can name, as `select(2)` counts them.
    ///
    /// This is *not* `RLIMIT_NOFILE` and it is not `FD_SETSIZE`: Linux's
    /// `select` clamps a caller's `nfds` to the descriptor table's capacity,
    /// the high-water mark of the slot vector rounded up to a power of two,
    /// floored at one machine word's worth of bits. Measured on 7.2.11 by
    /// hunting for the smallest mapped `fd_set` that still succeeds
    /// (the  probe): with three descriptors open the clamp is 64,
    /// and it doubles as descriptors are handed out - 65 fds → 128, 253 → 256,
    /// 1003 → 1024, 3003 → 4096.
    ///
    /// It never shrinks, because `close` frees a slot without truncating the
    /// vector: closing all 3000 of those descriptors left the clamp at 512
    /// bytes' worth. And the bits at or above it are **never read and never
    /// cleared** - measured, `select(2048, set)` with three descriptors open
    /// answers 0 and leaves a bit naming fd 2000 set, while the same shape
    /// inside the clamp (a closed fd) answers `EBADF`.
    pub fn select_clamp(&self) -> usize {
        self.slot_count().next_power_of_two().max(64)
    }

    /// Lift every description in `first..=last` out of the table, returning
    /// them so the caller can drop them where a wake is safe.
    ///
    /// This is `close_range(2)`'s bulk half. The numbers are *removed* rather
    /// than dropped here for the reason [`take_all`](Self::take_all) gives: a
    /// description's death can wake a task that a critical section must not
    /// re-enter, and one of the descriptions in a closed span is very often a
    /// pipe end or a socket somebody is parked on.
    ///
    /// `last` is the caller's, which may be `u32::MAX` ("to the end of the
    /// table"); the span is clamped to what the table actually holds, because
    /// the slots past the highest open number are not part of it.
    pub fn close_span(&self, first: usize, last: usize) -> alloc::vec::Vec<Arc<File>> {
        crate::sync::irq::with(|cs| {
            let mut slots = self.slots.borrow(cs).borrow_mut();
            let end = last.min(slots.len().saturating_sub(1));
            if first > end {
                return alloc::vec::Vec::new();
            }
            let mut files = alloc::vec::Vec::new();
            for slot in first..=end {
                if let Some(Some(file)) = slots.slot_mut(slot).map(|entry| entry.take()) {
                    files.push(file);
                }
                if let Some(word) = slots.flag_mut(slot) {
                    *word = 0;
                }
            }
            files
        })
    }

    /// Set the descriptor flag on every open slot in `first..=last`.
    ///
    /// `CLOSE_RANGE_CLOEXEC` marks a span rather than closing it - what a
    /// program does before an `execve` when it wants the descriptors gone in
    /// the program it is becoming but still usable in the call that sets them
    /// up. Setting the flag on a free slot is not an error and creates no
    /// descriptor, which is why this does not go through `fd_flags_set`.
    pub fn cloexec_span(&self, first: usize, last: usize, flags_word: u32) {
        crate::sync::irq::with(|cs| {
            let mut slots = self.slots.borrow(cs).borrow_mut();
            let end = last.min(slots.len().saturating_sub(1));
            if first > end {
                return;
            }
            for slot in first..=end {
                let open = matches!(slots.slot(slot), Some(Some(_)));
                if let (true, Some(word)) = (open, slots.flag_mut(slot)) {
                    *word = flags_word;
                }
            }
        });
    }

    /// The description `fd` names, for handing to another table.
    pub fn clone_at(&self, fd: RawFd) -> VfsResult<Arc<File>> {
        self.get(fd)
    }

    /// The flag word `fd` carries - what `fcntl(F_GETFD)` reads back.
    pub fn fd_flags_get(&self, fd: RawFd) -> VfsResult<u32> {
        self.get(fd)?;
        Ok(crate::sync::irq::with(|cs| {
            self.slots
                .borrow(cs)
                .borrow()
                .flag(usize::try_from(fd).unwrap_or(usize::MAX))
                .unwrap_or(0)
        }))
    }

    /// Store `fd`'s flag word - what `fcntl(F_SETFD)` writes.
    pub fn fd_flags_set(&self, fd: RawFd, flags: u32) -> VfsResult<()> {
        self.get(fd)?;
        crate::sync::irq::with(|cs| {
            let slot = usize::try_from(fd).map_err(|_| VfsError::BadFd)?;
            let mut slots = self.slots.borrow(cs).borrow_mut();
            slots.describe_up_to(slot)?;
            if let Some(word) = slots.flag_mut(slot) {
                *word = flags;
            }
            Ok(())
        })
    }
}

impl Default for FdTable {
    fn default() -> FdTable {
        FdTable::new()
    }
}

/// The table every kernel task shares. Kernel code has no process identity,
/// and one task handing an fd to another - a pipe end, in m11 - only works if
/// the numbers mean the same thing on both sides.
static KERNEL_FDS: RefLock<Option<Arc<FdTable>>> = RefLock::new(None);

pub fn kernel_fds() -> Arc<FdTable> {
    crate::sync::irq::with(|cs| {
        KERNEL_FDS
            .borrow(cs)
            .borrow_mut()
            .get_or_insert_with(|| Arc::new(FdTable::new()))
            .clone()
    })
}

/// The fd table of whoever is calling. On the machine that is the running
/// task's; on the host, where there are no tasks, it is the kernel's.
#[cfg(target_os = "none")]
fn current_table() -> Arc<FdTable> {
    crate::sched::current_fds()
}

#[cfg(not(target_os = "none"))]
fn current_table() -> Arc<FdTable> {
    kernel_fds()
}

/// Give the kernel's own table the standard descriptors: three open
/// descriptions of the console tty, one cursor each. Call once, at start-up,
/// before anything opens a file.
pub fn init_standard(tty: Arc<dyn Inode>) {
    kernel_fds().push_standard(tty);
}

/// Resolve `path` and open a fresh description on it.
pub fn open(path: &str) -> VfsResult<RawFd> {
    let inode = resolve(path)?;
    current_table().install(Arc::new(File::new(inode)))
}

/// Call `tell` once for each description in `files` that the batch holds every
/// reference to, naming it by its [`File::ofd`].
///
/// This is the exit path's question - "which of these descriptions is really
/// gone?" - and it is a question about *references*, not descriptors: a `dup`
/// that outlives the batch is the same reader, and a description several of the
/// batch's slots name is one description. `inotify`'s close events, `flock`'s
/// owners and the input layer's per-client state all have to answer it the same
/// way, so the rule is written once, here, next to the type it is about.
pub fn for_each_last(files: &[Arc<File>], mut tell: impl FnMut(&Arc<File>, u64)) {
    let mut seen: Vec<u64> = Vec::new();
    for file in files {
        let ofd = file.ofd();
        if seen.contains(&ofd) {
            continue;
        }
        let total = Arc::strong_count(file);
        let in_batch = files.iter().filter(|other| other.ofd() == ofd).count();
        if total != in_batch {
            continue;
        }
        seen.push(ofd);
        tell(file, ofd);
    }
}

/// Open a fresh description on an inode already in hand - a pipe end, whose
/// channel is anonymous and has no name to resolve.
pub fn open_inode(inode: Arc<dyn Inode>) -> VfsResult<RawFd> {
    current_table().install(Arc::new(File::new(inode)))
}

/// The inode a *descriptor's second name* denotes: what `/proc/<pid>/fd/N` and
/// the `/dev/stdin`, `/dev/stdout` and `/dev/stderr` links into it are a name
/// for.
///
/// Opening such a name is opening the file the descriptor holds - and the walk
/// that reaches one needs the same answer, because every *other* door that
/// follows a name acts on what the name denotes: `stat` reports the file where
/// `lstat` reports the link, `truncate`/`chmod`/`utimensat` change the file, and
/// a name *inside* a path (`/proc/self/fd/<dirfd>/<name>`) is a directory the
/// walk continues through. Measured on a current host through `syscall(2)`
/// (`docs/notes/probes/probe_fdlink.c`); the one door that answers differently is
/// `open` itself, and it differs in *which* thing it makes rather than in what
/// it acts on - see [`open_opt`].
///
/// A descriptor nothing is open on is `NoEntry`, which is Linux's `ENOENT` for
/// `/proc/self/fd/1000` rather than the `EBADF` the number alone would earn.
pub fn descriptor_inode(fd: usize) -> VfsResult<Arc<dyn Inode>> {
    let fd = RawFd::try_from(fd).map_err(|_| VfsError::NoEntry)?;
    current_table()
        .clone_at(fd)
        .map(|file| file.inode())
        .map_err(|_| VfsError::NoEntry)
}

/// [`open`](fn.open.html) with a caller-supplied start for relative paths.
/// `None` is the root, which is what every kernel caller means.
///
/// `flags` is the open's own flag word, carried through because a *door* may
/// need it: a FIFO's open takes its direction from `O_ACCMODE` and its
/// blocking behaviour from `O_NONBLOCK`, and it is `open_replacement` that runs
/// that rendezvous (see [`Inode::open_replacement`]).
pub fn open_opt(path: &str, start: Option<Arc<dyn Inode>>, flags: usize) -> VfsResult<RawFd> {
    let inode = match start {
        Some(dir) => super::resolve_at(path, dir)?,
        None => resolve(path)?,
    };
    // A name that is a descriptor's second name is *already* the descriptor's
    // file by the time it gets here: the walk denotes it (see
    // [`descriptor_inode`]), so this installs a fresh description of the same
    // file. That is Linux's own answer, and it is measured rather than
    // assumed - on a current host, `open("/proc/self/fd/<N>", O_RDWR)` reads
    // from offset 0 while the descriptor it names still stands where it was,
    // and its `F_GETFL` is the word the *call* asked for rather than the
    // descriptor's (`O_WRONLY` on a name whose descriptor is
    // `O_RDWR|O_APPEND` answers `0x8001`). So it is a second open of the file
    // and not a `dup`: no position and no status flags are shared
    // (`docs/notes/probes/probe_fdlink.c`).
    //
    // This used to clone the descriptor instead - position, flags and all -
    // on the reading that `> /dev/stdout` "is fd 1". A shell's `> /dev/stdout`
    // lands wherever standard output goes either way, because the *file* is
    // what the name denotes in both kernels; what the clone changed was the
    // half a caller cannot see, and it changed it away from Linux's.
    //
    // A name can also be a door rather than a thing: opening `/dev/ptmx`
    // mints a new pty pair and hands back that pair's master, and opening a
    // locked pty's slave refuses. The node itself says which it is.
    let inode = match inode.open_replacement(flags)? {
        Some(replacement) => replacement,
        None => inode,
    };
    current_table().install(Arc::new(File::new(inode)))
}

/// Everything a `read`-shaped call answers **before** it looks at the caller's
/// buffer: the description's mode, whether it names a file at all, and the
/// node's kind.
///
/// The syscall layer holds the user pointer, so it is the layer that judges the
/// buffer - but it can only judge it in Linux's order if it can ask these three
/// questions first. Measured on a current host (Linux 7.2.14,
/// the o.c probe): `read(-1, BAD, 8)` is `EBADF` and
/// `read(dir, BAD, 8)` is `EISDIR`, where a door that validated the buffer first
/// answers `EFAULT` to both. `docs/notes/` §6.133.
pub fn pre_read(fd: RawFd) -> VfsResult<()> {
    current_table().get(fd)?.pre_read()
}

/// [`pre_read`]'s write half: the wrong-mode refusal, the inode's flags and the
/// append-only rule, all of which Linux answers before it reads a byte.
pub fn pre_write(fd: RawFd) -> VfsResult<()> {
    current_table().get(fd)?.pre_write()
}

/// The mode half of [`pre_read`], for the vectored doors - which ask the
/// descriptor and the `iovcnt` before the *node's kind*, because Linux imports
/// the iovec array first and only meets the kind inside the transfer it drives
/// (`readv(dir, BAD, 1)` is `EFAULT`, `readv(dir, one, 1)` is `EISDIR`;
/// the z.c/x.c probes).
pub fn pre_read_mode(fd: RawFd) -> VfsResult<()> {
    current_table().get(fd)?.check_readable()
}

/// The mode half of [`pre_write`], for the same reason and the same doors.
pub fn pre_write_mode(fd: RawFd) -> VfsResult<()> {
    current_table().get(fd)?.check_writable()
}

/// Read at the description's cursor, advancing it.
pub fn read(fd: RawFd, buf: &mut [u8]) -> VfsResult<usize> {
    current_table().get(fd)?.read(buf)
}

/// Write at the description's cursor, advancing it.
pub fn write(fd: RawFd, buf: &[u8]) -> VfsResult<usize> {
    current_table().get(fd)?.write(buf)
}

/// [`write`] with the `IN_MODIFY` report suppressed, for a door that writes its
/// whole call in several pieces and reports the one event itself. See
/// [`File::write_quiet`].
pub fn write_quiet(fd: RawFd, buf: &[u8]) -> VfsResult<usize> {
    current_table().get(fd)?.write_quiet(buf)
}

/// Release an fd, in the caller's own table.
pub fn close(fd: RawFd) -> VfsResult<()> {
    current_table().close(fd)
}

/// Duplicate one descriptor onto another, in the caller's own table. Returns
/// `new`, so the caller can use the result without a second look.
pub fn dup2(old: RawFd, new: RawFd) -> VfsResult<RawFd> {
    current_table().dup2(old, new)
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use alloc::sync::Arc;

    use super::{FdTable, File, FileBudget, close, open, read, write};
    use crate::vfs::ramfs::RamFs;
    use crate::vfs::{FileSystem, NodeKind, VfsError};

    #[test]
    fn a_file_budget_refuses_at_its_ceiling_and_forgives_a_release() {
        let budget = FileBudget::new(2);
        assert!(!budget.over());
        budget.acquire();
        budget.acquire();
        assert_eq!(budget.active(), 2);
        assert!(!budget.over(), "at the ceiling is not past it");
        budget.acquire();
        assert!(budget.over(), "one more description is past it");
        budget.release();
        assert!(!budget.over(), "a release makes room for the next open");
        budget.set_max(0);
        assert!(budget.over(), "the ceiling is a value the sysctl can lower");
    }

    /// A name is what `/proc/<pid>/fd/<n>` prints, and a descriptor that outlives
    /// it says so the way Linux does: ` (deleted)` after the path, once every
    /// name that reached the file is gone. The question is its own door because
    /// `nlink()`'s `0` is ambiguous - already true for ramfs, and the reason
    /// `Inode::name_is_gone` exists at all (`docs/notes/` §6.70/§6.71).
    #[test]
    fn a_descriptor_outliving_its_name_says_so() {
        let fs = RamFs::new();
        let root = fs.root();
        let inode = root.create("doomed", NodeKind::File, None).unwrap();

        // The label is what makes the answer a path at all; without one the
        // tree search would have to find a name that is about to be gone, and
        // this filesystem is not mounted, so the fallback is the kind's
        // spelling rather than a path.
        let file = File::new(inode.clone());
        file.set_label(alloc::string::String::from("/doomed"));
        assert_eq!(file.display_name(), "/doomed");

        root.unlink("doomed").unwrap();
        assert!(inode.name_is_gone(), "the last name is gone");
        assert_eq!(file.display_name(), "/doomed (deleted)");
    }

    #[test]
    fn a_file_cursor_walks_what_it_writes_then_hits_eof() {
        let inode = RamFs::new()
            .root()
            .create("f", NodeKind::File, None)
            .unwrap();
        let file = File::new(inode.clone());

        assert_eq!(file.write(b"hello").unwrap(), 5);
        assert_eq!(file.write(b" world").unwrap(), 6);
        assert_eq!(file.metadata().size, 11);

        // One cursor per description, shared by reads and writes: the writer's
        // own cursor sits at the end now, so its next read is EOF, while a
        // fresh description starts at the beginning.
        let mut buf = [0u8; 16];
        let back = File::new(inode);
        assert_eq!(back.read(&mut buf).unwrap(), 11);
        assert_eq!(&buf[..11], b"hello world");
        assert_eq!(file.read(&mut buf).unwrap(), 0);
    }

    /// A directory is not a byte stream, and the question is its *kind* before
    /// it is the buffer: measured on a current host
    /// (`docs/notes/probes/probe_dir_io.c`, Linux 7.2.9), `read(dir, buf, 0)` answers
    /// `EISDIR` exactly as `read(dir, buf, 16)` does, where the same zero count
    /// on a file is `0`. Linux's own reader for the kind is
    /// `generic_read_dir` - `read = generic_read_dir` in the directory `f_op` -
    /// so this is not a door's decision but the kind's, and every byte-read
    /// door (`read`, `pread64`, `readv`, `preadv`) arrives here.
    #[test]
    fn a_directory_has_no_byte_reader() {
        let dir = RamFs::new()
            .root()
            .create("d", NodeKind::Dir, None)
            .unwrap();
        assert_eq!(
            dir.metadata().kind,
            NodeKind::Dir,
            "the fixture is a directory"
        );
        let description = File::new(dir);

        let mut buf = [0u8; 16];
        assert_eq!(description.read(&mut buf).unwrap_err(), VfsError::IsDir);
        // And with no room asked for: the kind outranks the count.
        assert_eq!(description.read(&mut []).unwrap_err(), VfsError::IsDir);

        // The controls: the same two questions against a regular file, so a
        // refusal above is the kind rather than the fixture.
        let file = File::new(
            RamFs::new()
                .root()
                .create("f", NodeKind::File, None)
                .unwrap(),
        );
        assert_eq!(file.read(&mut buf).unwrap(), 0);
        assert_eq!(file.read(&mut []).unwrap(), 0);
    }

    /// `O_APPEND` lands every write at the end of the file, and it is the
    /// *description's* flag, not a cursor trick: a description that has never
    /// written - whose cursor still reads 0 - appends where the file ends.
    /// That is the case `busybox syslogd` is: it reopens `/var/log/messages`
    /// on every write, so a kernel that wrote at the cursor put each new line
    /// over the start of the previous one.
    #[test]
    fn a_description_opened_for_append_writes_at_the_end() {
        let inode = RamFs::new()
            .root()
            .create("f", NodeKind::File, None)
            .unwrap();
        let first = File::new(inode.clone());
        assert_eq!(first.write(b"one\n").unwrap(), 4);

        // A fresh description, as the second `open` of a log file makes: its
        // cursor is 0, and with `O_APPEND` set the write must not use it.
        let appending = File::new(inode.clone());
        appending.set_status(super::O_APPEND);
        assert_eq!(appending.write(b"two\n").unwrap(), 4);

        let mut buf = [0u8; 16];
        assert_eq!(File::new(inode).read(&mut buf).unwrap(), 8);
        assert_eq!(&buf[..8], b"one\ntwo\n");

        // Without the flag the same fresh description writes at its cursor,
        // which is the behaviour the flag exists to change.
        let overwriting = File::new(
            RamFs::new()
                .root()
                .create("g", NodeKind::File, None)
                .unwrap(),
        );
        overwriting.write(b"abcdef").unwrap();
        let plain = File::new(overwriting.inode());
        plain.write(b"XY").unwrap();
        let mut buf = [0u8; 8];
        let n = File::new(plain.inode()).read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"XYcdef");
    }

    /// The flag bits the description keeps are the ones the headers spell:
    /// `O_APPEND` is `0o2000`, `O_NONBLOCK` is `0o4000`, `O_NOATIME` is
    /// `0o1000000`, and the access mode is *not* one of them - it lives in
    /// [`File::access`], and the reported word is composed from both.
    /// `O_NOATIME` joining the mask is what lets a `F_SETFL` add it to a
    /// description that did not open with it; the two members Linux has that
    /// this kernel cannot serve (`O_ASYNC`, `O_DIRECT`) stay named residuals
    /// rather than numbers in this mask.
    #[test]
    fn the_status_flag_bits_match_the_headers() {
        assert_eq!(super::O_APPEND, 0o2000);
        assert_eq!(super::O_NONBLOCK, 0o4000);
        assert_eq!(super::O_NOATIME, 0o1000000);
        assert_eq!(super::SETFL_MASK, 0o2000 | 0o4000 | 0o1000000);
        assert_eq!(super::ACC_RDONLY, 0);
        assert_eq!(super::ACC_WRONLY, 1);
        assert_eq!(super::ACC_RDWR, 2);
    }

    /// Linux's `setfl` guards the fresh 0->1 edge of `O_NOATIME` only. This is
    /// the pure predicate the bare-metal `F_SETFL` arm asks, pinned here so the
    /// guard cannot drift from the measurements (the  probe).
    #[test]
    fn the_noatime_guard_asks_only_for_a_fresh_set() {
        use super::{O_APPEND, O_NOATIME, O_NONBLOCK, setfl_fresh_noatime};
        // A fresh set, alone or beside another bit, is the guarded edge.
        assert!(setfl_fresh_noatime(O_NOATIME, 0));
        assert!(setfl_fresh_noatime(O_NOATIME | O_NONBLOCK, 0));
        // Re-affirming an already-set bit (1->1) is served.
        assert!(!setfl_fresh_noatime(O_NOATIME, O_NOATIME));
        // Clearing (1->0) and a word with no O_NOATIME at all are served.
        assert!(!setfl_fresh_noatime(0, O_NOATIME));
        assert!(!setfl_fresh_noatime(O_APPEND, O_NOATIME));
        assert!(!setfl_fresh_noatime(0, 0));
    }

    /// `F_SETFL(O_NOATIME)` has teeth: a read through a description whose
    /// status carries the bit leaves the inode's access clock alone, and
    /// clearing the bit makes the next read move it again (measured
    /// the r.c probe, Linux 7.2.14, with atime forced to
    /// 1000000000). The counterfactual is [`File::read`] consulting
    /// [`File::born`] - the flags the *open* carried - instead of the effective
    /// [`File::open_flags`]: these descriptions opened plain, so born() never
    /// has `O_NOATIME`, every read would touch the clock, and the middle
    /// assertion would fail.
    #[test]
    fn a_setfl_noatime_set_after_open_leaves_the_access_clock_alone() {
        let inode = RamFs::new()
            .root()
            .create("f", NodeKind::File, None)
            .unwrap();
        File::new(inode.clone()).write(b"hello").unwrap();

        let reader = File::new(inode.clone());
        let mut buf = [0u8; 1];

        // A plain read touches atime. Force the clock to 1000, a value the
        // host's now_seconds() (a counter from 1_700_000_000) never returns.
        inode.set_times(1000, 1000).unwrap();
        reader.set_status(0);
        reader.set_pos(0);
        assert_eq!(reader.read(&mut buf).unwrap(), 1);
        assert_ne!(inode.atime(), 1000, "a plain read moved the access clock");

        // The same description with F_SETFL(O_NOATIME) leaves it standing.
        inode.set_times(1000, 1000).unwrap();
        reader.set_status(super::O_NOATIME);
        reader.set_pos(0);
        assert_eq!(reader.read(&mut buf).unwrap(), 1);
        assert_eq!(inode.atime(), 1000, "F_SETFL's O_NOATIME has teeth");

        // Clearing the bit restores the touch: the effective word decides.
        reader.set_status(0);
        reader.set_pos(0);
        assert_eq!(reader.read(&mut buf).unwrap(), 1);
        assert_ne!(inode.atime(), 1000, "clearing O_NOATIME restores the touch");
    }

    #[test]
    fn descriptions_over_one_inode_read_independently() {
        let inode = RamFs::new()
            .root()
            .create("f", NodeKind::File, None)
            .unwrap();
        let writer = File::new(inode.clone());
        let reader = File::new(inode);
        assert_eq!(writer.write(b"abcd").unwrap(), 4);

        let mut buf = [0u8; 2];
        assert_eq!(reader.read(&mut buf).unwrap(), 2);
        assert_eq!(&buf, b"ab");
        // The writer's cursor moved with its writes and sits at EOF; the
        // reader's moved only with its own reads.
        assert_eq!(writer.read(&mut buf).unwrap(), 0);
        assert_eq!(reader.read(&mut buf).unwrap(), 2);
        assert_eq!(&buf, b"cd");
    }

    #[test]
    fn the_fd_table_reuses_the_lowest_free_slot_and_reports_bad_fds() {
        // The one test here that uses the global tree and table; the mount is
        // first-come and nothing else in this module competes for either.
        crate::vfs::mount_root(RamFs::new());
        crate::vfs::resolve("/")
            .unwrap()
            .create("f", NodeKind::File, None)
            .unwrap();

        let fd = open("/f").unwrap();
        assert_eq!(fd, 0);
        assert_eq!(write(fd, b"hi").unwrap(), 2);
        close(fd).unwrap();

        // The freed slot is the lowest one, so the next open takes it.
        assert_eq!(open("/f").unwrap(), fd);
        let mut buf = [0u8; 2];
        assert_eq!(read(fd, &mut buf).unwrap(), 2);
        assert_eq!(&buf, b"hi");

        close(fd).unwrap();
        assert_eq!(close(fd).unwrap_err(), VfsError::BadFd);
        assert_eq!(read(fd, &mut buf).unwrap_err(), VfsError::BadFd);
        assert_eq!(write(-1, b"x").unwrap_err(), VfsError::BadFd);
        assert_eq!(open("/nope").unwrap_err(), VfsError::NoEntry);
    }

    fn file_on(name: &str) -> Arc<File> {
        let inode = RamFs::new()
            .root()
            .create(name, NodeKind::File, None)
            .unwrap();
        Arc::new(File::new(inode))
    }

    #[test]
    fn numbers_mean_nothing_without_the_table_they_index() {
        let a = FdTable::new();
        let b = FdTable::new();
        let fd = a.install(file_on("f")).unwrap();

        // The same number in another process's table names nothing at all.
        assert_eq!(b.get(fd).err(), Some(VfsError::BadFd));
        b.close(fd).unwrap_err();
    }

    #[test]
    fn the_descriptor_table_honours_its_ceiling() {
        let table = FdTable::new();
        table.set_nofile(4);
        // Slots 0..3 all sit below a ceiling of 4.
        for expected in 0..4i32 {
            assert_eq!(table.install(file_on("f")).unwrap(), expected);
        }
        // The fifth would land on number 4, at the ceiling: EMFILE, and no
        // growth - the table no longer extends past RLIMIT_NOFILE.
        assert_eq!(
            table.install(file_on("f")).err(),
            Some(VfsError::TooManyDescriptors)
        );
        // Closing one frees a slot below the ceiling, and reuse fits again.
        table.close(1).unwrap();
        assert_eq!(table.install(file_on("f")).unwrap(), 1);
    }

    #[test]
    fn a_fresh_process_starts_with_the_standard_three() {
        let table = FdTable::with_standard(RamFs::new().root());
        for fd in 0..3 {
            table.get(fd).expect("every process is born with fd {fd}");
        }
        assert_eq!(table.get(3).err(), Some(VfsError::BadFd));
        // Whatever it opens next lands past them: without the standard three
        // the first pipe would be handed fd 0.
        assert_eq!(table.install(file_on("f")).unwrap(), 3);
    }

    #[test]
    fn dup2_points_a_second_number_at_the_same_description() {
        let table = FdTable::new();
        let fd = table.install(file_on("f")).unwrap();

        assert_eq!(table.dup2(fd, 2).unwrap(), 2);
        assert!(Arc::ptr_eq(&table.get(fd).unwrap(), &table.get(2).unwrap()));

        // The two numbers are independent: closing one leaves the other.
        table.close(fd).unwrap();
        assert_eq!(table.get(fd).err(), Some(VfsError::BadFd));
        assert!(table.get(2).is_ok());

        // Duplicating onto itself is the no-op POSIX says it is, and a number
        // that names nothing cannot be duplicated from.
        assert_eq!(table.dup2(2, 2).unwrap(), 2);
        assert!(table.get(2).is_ok());
        assert_eq!(table.dup2(7, 1).err(), Some(VfsError::BadFd));
        assert_eq!(table.get(1).err(), Some(VfsError::BadFd));
    }

    /// The access mode is enforced after the open, as Linux does: `write()` on an
    /// `O_RDONLY` description and `read()` on an `O_WRONLY` one answer `EBADF`.
    /// Before this, `File::read`/`write` never consulted the mode, so an `O_RDONLY`
    /// description happily took a write - the silent-success this pins against.
    /// The default (no `set_access`) is read-write, which is what keeps a
    /// description whose direction Linux itself mints as read-write - a socket,
    /// an `eventfd`, a `timerfd` - permissive, and is the answer the host gives
    /// those descriptors too.
    #[test]
    fn access_mode_is_enforced_after_open() {
        let inode = RamFs::new()
            .root()
            .create("f", NodeKind::File, None)
            .unwrap();

        // A fresh description is permissive: this is the anonymous-object case.
        let both = File::new(inode.clone());
        assert_eq!(both.write(b"hi").unwrap(), 2);

        // Opened read-only: the write is refused before anything is touched, and
        // even a zero-length write cannot sneak past the mode check.
        let rd = File::new(inode.clone());
        rd.set_access(super::ACC_RDONLY);
        assert_eq!(rd.write(b"x").err(), Some(VfsError::BadFd));
        assert_eq!(rd.write(b"").err(), Some(VfsError::BadFd));
        assert!(!rd.may_write(), "and the fact is one question, not two");
        let mut buf = [0u8; 8];
        assert_eq!(rd.read(&mut buf).unwrap(), 2, "the read still works");

        // Opened write-only: the read is refused, the write is not.
        let wr = File::new(inode);
        wr.set_access(super::ACC_WRONLY);
        assert_eq!(wr.read(&mut buf).err(), Some(VfsError::BadFd));
        assert_eq!(wr.write(b"y").unwrap(), 1);
        assert!(wr.may_write(), "write-only may still write");
    }

    /// `F_GETFL` reports the access mode the description was made under, and
    /// `F_SETFL` cannot move it: Linux rewrites `filp->f_flags` as
    /// `(arg & SETFL_MASK) | (old & ~SETFL_MASK)`, and `SETFL_MASK` has no
    /// member for the access mode, so a caller that asks for `O_NONBLOCK` alone
    /// keeps the direction it opened with. Measured on a current host: an
    /// `O_WRONLY` descriptor asked for `O_NONBLOCK` reports `1|0o4000`, and one
    /// asked for `O_RDWR` still reports `1`.
    #[test]
    fn the_reported_word_keeps_the_access_mode_setfl_cannot_change() {
        let inode = RamFs::new()
            .root()
            .create("f", NodeKind::File, None)
            .unwrap();
        let file = File::new(inode);
        assert_eq!(
            file.open_flags(),
            super::ACC_RDWR,
            "a description no door gave a direction to is read-write"
        );

        file.set_access(super::ACC_WRONLY);
        assert_eq!(file.open_flags(), super::ACC_WRONLY);

        file.set_status(super::O_NONBLOCK);
        assert_eq!(file.open_flags(), super::ACC_WRONLY | super::O_NONBLOCK);

        // A word that names another access mode cannot move the one the
        // description has, and cannot clear it either.
        file.set_status(super::ACC_RDWR);
        assert_eq!(file.open_flags(), super::ACC_WRONLY);
        file.set_status(super::O_APPEND);
        assert_eq!(
            file.open_flags(),
            super::ACC_WRONLY | super::O_APPEND,
            "the one bit replaced was O_NONBLOCK, and O_APPEND arrived"
        );

        // The other direction, and it is a replacement rather than a merge:
        // the open-only flags (`O_CREAT|O_EXCL|O_NOCTTY|O_TRUNC`, `0o1700`)
        // were spent by the open and are not file status, so a word that
        // carries them and nothing else clears `O_APPEND` - measured, a host
        // `F_SETFL(0o1700)` on an `O_WRONLY|O_APPEND` descriptor answers
        // `O_WRONLY` - while the access mode, which the caller cannot name,
        // is untouched.
        file.set_status(0o1700);
        assert_eq!(file.open_flags(), super::ACC_WRONLY);
    }

    /// The other half of `F_GETFL`'s word: what the open was *asked* for comes
    /// back, minus the bits the open spends, and a later `F_SETFL` cannot reach
    /// it.
    ///
    /// The table this walks is a host's (`docs/notes/probes/probe_getfl.c`, Linux
    /// 7.2.11, every call through `syscall(2)`):
    ///
    /// ```text
    /// open(dir, O_RDONLY|O_DIRECTORY)  F_GETFL = 0x18000  O_DIRECTORY
    /// open(O_RDONLY|O_NOFOLLOW)        F_GETFL = 0x28000  O_NOFOLLOW
    /// open(O_PATH)                     F_GETFL = 0x200000 O_PATH
    /// open(O_WRONLY|O_SYNC)            F_GETFL = 0x109001 O_SYNC|O_DSYNC
    /// open(O_RDONLY|O_ASYNC)           F_GETFL = 0xa000   O_ASYNC
    /// open(O_RDONLY|O_NOATIME)         F_GETFL = 0x48000  O_NOATIME
    /// open(O_WRONLY|O_CREAT|O_TRUNC)   F_GETFL = 0x8001   neither reported
    /// open(O_WRONLY|O_CLOEXEC)         F_GETFL = 0x8001   not reported
    /// ```
    ///
    /// (`0x8000` on each line is `O_LARGEFILE`, which Linux adds and this
    /// kernel does not carry - the one member of Linux's word that stays
    /// missing, named in `docs/uapi/` §5.2.)
    #[test]
    fn the_reported_word_holds_what_the_open_asked_for() {
        // The bits used here are the ones both machines number the same way
        // (`asm-generic`'s: `O_SYNC`, `O_ASYNC`, `O_NOATIME`). The
        // machine-specific pair - `O_DIRECTORY` and `O_NOFOLLOW`, which this
        // kernel's ABI table gives different numbers per machine - is pinned
        // from userspace by `t-fcntl`, where `libc` supplies the numbers.
        const O_SYNC: u32 = 0o4010000;
        const O_ASYNC: u32 = 0o20000;
        const O_NOATIME: u32 = 0o1000000;

        let inode = RamFs::new()
            .root()
            .create("f", NodeKind::File, None)
            .unwrap();

        let file = File::new(inode.clone());
        file.set_access(super::ACC_WRONLY);
        file.set_born(O_SYNC);
        file.set_status(super::O_APPEND);
        assert_eq!(
            file.open_flags(),
            super::ACC_WRONLY | O_SYNC | super::O_APPEND,
            "both halves of the word are there: what the open asked for and \
             what `F_SETFL` wrote"
        );

        // `F_SETFL` replaces the status half and nothing else: a word that
        // names neither half leaves the open's own flags where they were.
        file.set_status(0);
        assert_eq!(
            file.open_flags(),
            super::ACC_WRONLY | O_SYNC,
            "the status half was cleared and the open's half was not"
        );

        // The status half keeps exactly the members of `SETFL_MASK`, and
        // `O_NOATIME` is one of them now: a `F_SETFL` can add it to a
        // description whose open never named it (and `File::read` will then
        // leave the access clock alone - pinned by the atime test below).
        // `O_ASYNC` is not a member, because there is no fasync/SIGIO here;
        // naming it in the word stores nothing. This is the counterfactual for
        // the widened mask: before `O_NOATIME` joined, the assertion read just
        // `ACC_WRONLY | O_SYNC` and a `F_SETFL(O_NOATIME)` reported nothing.
        file.set_status(O_ASYNC | O_NOATIME);
        assert_eq!(
            file.open_flags(),
            super::ACC_WRONLY | O_SYNC | O_NOATIME,
            "O_NOATIME is a status member now; O_ASYNC is not one"
        );

        // The bits the open spends never get in, whatever is handed over: the
        // creation flags, `O_CLOEXEC`, and the access mode itself.
        let spent = File::new(inode);
        spent.set_access(super::ACC_WRONLY);
        spent.set_born(0o1700 | 0o200_0000 | super::O_ACCMODE);
        assert_eq!(
            spent.open_flags(),
            super::ACC_WRONLY,
            "the open spent those, and `F_GETFL` is not where they are counted"
        );

        // ... and the word really is the whole of what was asked for, not a
        // whitelist: a bit no table here names is still the caller's.
        let odd = File::new(
            RamFs::new()
                .root()
                .create("g", NodeKind::File, None)
                .unwrap(),
        );
        odd.set_born(0x0080_0000);
        assert_eq!(odd.open_flags(), super::ACC_RDWR | 0x0080_0000);
    }

    #[test]
    fn a_span_close_lifts_every_number_it_covers_and_no_other() {
        let table = FdTable::new();
        let inode = RamFs::new()
            .root()
            .create("f", NodeKind::File, None)
            .unwrap();
        let mut fds = alloc::vec::Vec::new();
        for _ in 0..6 {
            fds.push(table.install(Arc::new(File::new(inode.clone()))).unwrap());
        }

        // 3..=4 is lifted; 5 and 2 are not - a range is not "everything below".
        let lifted = table.close_span(fds[2] as usize, fds[3] as usize);
        assert_eq!(lifted.len(), 2, "both numbers in the span are lifted");
        assert_eq!(table.get(fds[2]).is_err(), true, "the first is gone");
        assert_eq!(table.get(fds[3]).is_err(), true, "the last is gone");
        assert!(table.get(fds[1]).is_ok(), "one below the span stays");
        assert!(table.get(fds[4]).is_ok(), "one above the span stays");

        // A span over free slots lifts nothing and is not an error.
        assert!(table.close_span(200, 210).is_empty());
        // An empty or inverted span lifts nothing.
        assert!(table.close_span(9, 8).is_empty());
    }

    #[test]
    fn a_span_marked_close_on_exec_keeps_its_descriptors_open() {
        let table = FdTable::new();
        let inode = RamFs::new()
            .root()
            .create("f", NodeKind::File, None)
            .unwrap();
        let a = table.install(Arc::new(File::new(inode.clone()))).unwrap();
        let b = table.install(Arc::new(File::new(inode.clone()))).unwrap();
        let c = table.install(Arc::new(File::new(inode.clone()))).unwrap();

        table.cloexec_span(a as usize, b as usize, 1);
        assert_eq!(table.fd_flags_get(a).unwrap(), 1, "marked");
        assert_eq!(table.fd_flags_get(b).unwrap(), 1, "marked");
        assert_eq!(table.fd_flags_get(c).unwrap(), 0, "outside the span");
        // Marking does not close: the measurement's whole point.
        assert!(table.get(a).is_ok() && table.get(b).is_ok());

        // A free slot inside the span is skipped, not created.
        table.cloexec_span(200, 210, 1);
        assert!(table.get(200).is_err(), "marking created no descriptor");
    }

    #[test]
    fn the_slot_count_bounds_a_span_the_caller_spelled_as_the_whole_table() {
        let table = FdTable::new();
        let inode = RamFs::new()
            .root()
            .create("f", NodeKind::File, None)
            .unwrap();
        for _ in 0..4 {
            table.install(Arc::new(File::new(inode.clone()))).unwrap();
        }
        // The table has four slots, so a span ending at `u32::MAX` lifts four.
        let lifted = table.close_span(0, u32::MAX as usize);
        assert_eq!(lifted.len(), 4);
        assert_eq!(table.slot_count(), 4);
    }
    /// The table describes fds in fixed blocks, so the arithmetic that crosses
    /// a block boundary is the new thing a refactor of it can get wrong. This
    /// opens more descriptors than one block holds and checks every promise the
    /// fd contract makes about them: the numbers are lowest-first and
    /// consecutive, flags land on the number they were set for, a span close
    /// takes exactly the span, and the high-water mark - which `select(2)` and
    /// `close_range(2)` both read - counts the whole table, not one block.
    #[test]
    #[cfg_attr(miri, ignore = "installs 2500 descriptors to cross the chunk boundary")]
    fn a_descriptor_table_crosses_its_blocks_without_losing_a_number() {
        let fs = RamFs::new();
        let inode = fs.root();
        let sink = || Arc::new(File::new(inode.clone()));
        let table = FdTable::with_standard(inode.clone());
        table.set_nofile(1 << 20);
        let held = 2_500;
        let mut numbers = alloc::vec::Vec::new();
        for _ in 0..held {
            numbers.push(
                table
                    .install(sink())
                    .expect("the ceiling is far above this"),
            );
        }
        assert_eq!(numbers.first().copied(), Some(3));
        assert_eq!(numbers.last().copied(), Some(2 + held as i32));
        for pair in numbers.windows(2) {
            assert_eq!(pair[1], pair[0] + 1, "numbers stay consecutive");
        }
        let beyond = 1_500;
        table.fd_flags_set(beyond, 1).unwrap();
        assert_eq!(table.fd_flags_get(beyond).unwrap(), 1);
        assert_eq!(table.fd_flags_get(beyond + 1).unwrap(), 0);
        let taken = table.close_span(1_000, 1_600);
        assert_eq!(taken.len(), 601, "the span is taken whole");
        assert_eq!(table.fd_flags_get(1_600).unwrap_or(0), 0);
        assert!(table.clone_at(1_600).is_err(), "the span is closed");
        assert!(table.clone_at(999).is_ok(), "below the span is untouched");
        assert_eq!(table.slot_count(), 3 + held, "the mark counts every block");
        assert_eq!(table.select_clamp(), 4_096, "past 2048 rounds to 4096");
        table.close(numbers[0]).unwrap();
        assert_eq!(
            table.install(sink()).unwrap(),
            numbers[0],
            "lowest-first reuse still holds across blocks"
        );
    }
    /// Exiting hands the descriptors over in blocks, not in one vector: a
    /// process can hold as many as it opened, and one flat collector asked for
    /// 2 MiB in one piece at 180 000 of them (`docs/notes/` §8.0.6). This pins
    /// the block boundary on the exit path - every description comes back
    /// exactly once, in blocks no larger than the table's own - which is where
    /// a refactor of it can silently drop or duplicate one.
    #[test]
    #[cfg_attr(miri, ignore = "installs 2500 descriptors to cross the chunk boundary")]
    fn take_all_hands_descriptors_over_in_blocks() {
        let fs = RamFs::new();
        let inode = fs.root();
        let table = FdTable::with_standard(inode.clone());
        table.set_nofile(1 << 20);
        let held = 2_500;
        for _ in 0..held {
            table.install(Arc::new(File::new(inode.clone()))).unwrap();
        }
        let blocks = table.take_all();
        let sizes: alloc::vec::Vec<usize> = blocks.iter().map(|block| block.len()).collect();
        assert_eq!(
            sizes,
            alloc::vec![1024, 1024, 455],
            "blocks of at most one chunk"
        );
        assert_eq!(
            blocks.iter().map(|block| block.len()).sum::<usize>(),
            3 + held
        );
        assert_eq!(table.slot_count(), 0, "the table is emptied");
        assert!(table.clone_at(3).is_err(), "and holds nothing after");
    }
}
