//! The device filesystem: named character devices over a flat directory.
//!
//! A character device is a stream, not bytes at offsets - so the [`Inode`]
//! offset contract does not fit it, and [`DevNode`] bridges the two by
//! ignoring the offset and letting the open description's cursor do the
//! sequencing. Reading a device through a `File` therefore reads the stream
//! in order, which is what every caller expects.
//!
//! Devices are registered before the filesystem is mounted; the node a
//! driver registered is the driver's, and a caller cannot make one by name -
//! making a device node means having a driver for it. What a caller *can*
//! make here are directories (mdev's persistent-name pass) and socket nodes:
//! real devtmpfs lets `bind(2)` create a `SOCK_FILE` in `/dev`, and busybox
//! syslog's `/dev/log` is exactly that - a name whose only content is the
//! unix registry's key, so the node needs no stream face at all.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicU64, Ordering};

use critical_section::Mutex;

use super::{Clocks, FileSystem, Ino, Inode, Metadata, NodeKind, VfsError, VfsResult};

/// The whole surface of a character device, in the only units that make sense
/// for one: bytes in, bytes out.
///
/// `read` returning `Ok(0)` is end of input, matching the `Inode` contract. A
/// device with nothing to say yet may block instead: the tty does, and it is
/// the device's own business to decide, not this trait's.
///
/// A read therefore answers a `VfsResult`, because a blocking device has a
/// third answer a byte count cannot carry: a signal ended the wait, and the
/// caller must be told `EINTR` rather than be handed 0 - which on the read side
/// means the terminal closed. A program that blocked in `read` on its own
/// terminal and had it interrupted by its `SIGALRM` timeout is exactly the
/// caller that cannot afford to be told its terminal is gone.
pub trait CharDevice: Send + Sync {
    fn read(&self, buf: &mut [u8]) -> VfsResult<usize>;
    fn write(&self, buf: &[u8]) -> usize;

    /// The error a write should report instead of succeeding, if any.
    ///
    /// A stream reports "how many bytes landed", and there is no count that
    /// means "the write was refused". `/dev/full` is the device that needs
    /// one: its whole purpose is to be written to and to answer ENOSPC, and a
    /// write that returned zero bytes would read as a successful short write
    /// rather than as a full disk - the failure the device exists to provoke.
    fn write_error(&self) -> Option<VfsError> {
        None
    }

    /// The device's own `ioctl` answer, if this device speaks any request:
    /// the full `_IOC` word and the caller's argument, whose validity as a
    /// buffer the syscall layer has already checked. `None` - the answer for
    /// every device without an ioctl surface - says the request is as
    /// unknown here as it would be on Linux, and the syscall answers
    /// `ENOTTY`. A device that has the request and refuses *it* answers
    /// `Some(EINVAL)`, because refusal is the device's answer to give, not
    /// the dispatcher's.
    fn ioctl(&self, _request: u32, _arg: usize) -> Option<isize> {
        None
    }

    /// Whether a mapping of this device is anonymous memory rather than a
    /// stream of bytes - the `mmap` a character device is allowed to have an
    /// answer for.
    ///
    /// Linux asks this of the driver as `f_op->mmap`, and exactly one of the
    /// memory streams has one: `/dev/zero`. What it hands a mapping is fresh
    /// private zero pages - measured on Linux 7.2.14
    /// (the w.c/v.c/mat.c/n.c probes) a `MAP_SHARED` mapping of it is
    /// not aliased by a second one, a `MAP_PRIVATE` one is independent, an
    /// offset a thousand pages past any size is accepted, and `smaps` calls
    /// the page `Anonymous`. So this is not "map the device's bytes": there are
    /// no bytes, and [`Inode::maps_as_anonymous`] is the door that says so.
    ///
    /// The default is false. `/dev/null`, `/dev/full`, `/dev/random` and
    /// `/dev/urandom` are `ENODEV` under both flags in the same probe, and a
    /// device that claimed this without serving it would fail on the first
    /// touch of the page with a `SIGSEGV` instead of an errno at the call.
    ///
    /// [`Inode::maps_as_anonymous`]: crate::vfs::Inode::maps_as_anonymous
    fn maps_as_anonymous(&self) -> bool {
        false
    }
}

/// The mode and ownership one device node keeps, behind the same
/// `critical_section` door everything else in this filesystem uses.
///
/// A device's *existence* belongs to its driver, but its permissions belong
/// to the machine: Linux's devtmpfs creates each node with the driver's
/// default mode - a strict one, `0600 root:root`, until the filesystem predates
/// the mount - and it is udev's rules that hand back `0660 root:tty` and
/// friends. For those rules to be more than a log line, `chmod(2)` and
/// `chown(2)` on a device node have to *stick*: a node that answers success
/// while keeping nothing is the silent approximation this kernel's rules put
/// above any convenience, and it is what `stat` reported a mode that no check
/// ever read.
///
/// A device inode that is its own `Inode` implementation - the tty, the DRM
/// card, an event node - holds one of these and forwards the trait's methods to
/// it; that is the whole of the mutable-attribute story for that node.
///
/// The two clocks live here for the same reason the mode does, and arrived
/// last: Linux's devtmpfs keeps each node's `atime`/`mtime`, and udev's node
/// path sets them on the devices it manages. Which devices those are was worth
/// measuring rather than guessing - a boot whose refusal was instrumented for
/// one run named `BlockDev` with `rdev 254:1` four times over, so this guest's
/// udev was touching the *disk* nodes (`/dev/vda`, `/dev/vda1`, `/dev/vda2`,
/// `/dev/sda`) and no character node at all. A `/dev` node that answered
/// `utimensat` with `EOPNOTSUPP` therefore sent eudev down a path Linux never
/// sends it down - once per boot on the wire, and nowhere else visible, which
/// is the shape `docs/uapi/` §5.2 recorded and this closes. A node nobody has
/// stamped reports the trait's zero, not a made-up time: what would be stamped
/// instead is the mount's or the driver's moment, and this filesystem has
/// neither to hand a node that arrives when its driver registers it.
pub struct NodePerms {
    mode: Mutex<RefCell<u32>>,
    owner: Mutex<RefCell<(u32, u32)>>,
    atime: Mutex<Cell<u64>>,
    mtime: Mutex<Cell<u64>>,
}

impl NodePerms {
    /// The node's mode at birth, and its owner - and no clocks, because a node
    /// has no time of its own to report until a caller sets one (see the
    /// struct). Numbers are the low twelve permission bits only; the kind bits
    /// belong to [`Metadata::kind`].
    pub const fn new(mode: u32, uid: u32, gid: u32) -> NodePerms {
        NodePerms {
            mode: Mutex::new(RefCell::new(mode)),
            owner: Mutex::new(RefCell::new((uid, gid))),
            atime: Mutex::new(Cell::new(0)),
            mtime: Mutex::new(Cell::new(0)),
        }
    }

    /// The answers an `Inode` forwards - see [`Inode::keeps_modes`].
    /// `keeps` is true by construction: a node carrying one of these is a
    /// node that stores what it is told.
    pub fn keeps(&self) -> bool {
        true
    }

    pub fn mode(&self) -> u32 {
        critical_section::with(|cs| *self.mode.borrow(cs).borrow())
    }

    pub fn set_mode(&self, mode: u32) {
        critical_section::with(|cs| *self.mode.borrow(cs).borrow_mut() = mode & 0o7777);
    }

    pub fn owner(&self) -> (u32, u32) {
        critical_section::with(|cs| *self.owner.borrow(cs).borrow())
    }

    pub fn set_owner(&self, uid: u32, gid: u32) {
        critical_section::with(|cs| *self.owner.borrow(cs).borrow_mut() = (uid, gid));
    }

    pub fn atime(&self) -> u64 {
        critical_section::with(|cs| self.atime.borrow(cs).get())
    }

    pub fn mtime(&self) -> u64 {
        critical_section::with(|cs| self.mtime.borrow(cs).get())
    }

    /// `utimensat`: keep both clocks the caller gave.
    ///
    /// Both, rather than the mtime alone: the two words are independent - `touch
    /// -a` sends an atime with `UTIME_OMIT` in the other slot, and the syscall
    /// layer resolves each sentinel against the value *this* node reports - so a
    /// node that folded them into one would hand back the other's number. The
    /// change time is left to the trait's default, which reports the mtime: a
    /// device node's `ctime` is not a number any caller here reads, and inventing
    /// one would be the approximation this file's rules refuse.
    pub fn set_times(&self, atime: u64, mtime: u64) {
        critical_section::with(|cs| {
            self.atime.borrow(cs).set(atime);
            self.mtime.borrow(cs).set(mtime);
        });
    }
}

/// What Linux's devtmpfs creates a node with, measured rather than assumed.
///
/// devtmpfs gives a new device node `0600 root:root` and leaves the widening to
/// udev - and that is the fact this `/dev` did not keep: every class was born
/// `0666 root:root` until this table existed, so a boot that ran no udev (a
/// test sweep, an initramfs before its rules have run) handed callers more than
/// Linux does. The exceptions are the ones devtmpfs writes itself, and they are
/// three shapes rather than one:
///
/// * `0666` for the memory class's stream nodes (`/dev/null`, `zero`, `full`,
///   `random`, `urandom`) and the two tty-aux aliases (`/dev/tty`, number
///   `5:0`, and `/dev/ptmx`, `5:2`). These are nodes a caller must be able to
///   reach unaided - a shell redirects to `/dev/null` before any rule can have
///   run - so devtmpfs writes the wide number at creation instead of waiting
///   for udev to hand it back.
/// * `0644` for `/dev/kmsg`, the one measured node that is neither wide nor
///   strict.
/// * `0600` for everything else: `console`, the serial ttys, `tty0` and the
///   virtual consoles, the DRM nodes (`card0` and - measured, not assumed -
///   the `renderD*` nodes too: even a render node is born strict and widened by
///   a rule), `fb0`, the evdev nodes, `uinput`, `rtc`, `hwrng`, `hvc*`, `dsp`
///   and every block node.
///
/// Measured three ways on Linux 7.2.11: a boot with no udev at all (a static
/// init that mounted devtmpfs and stat'ed every node - that table is the
/// definitive one), and twice on this host with udev's exec queue frozen while
/// `null_blk`, `vkms`, `vgem` and `uinput` were loaded and then resumed (each
/// node born `0600 0:0`, then widened by the rules). What the image's own udev
/// makes of these numbers afterwards is `docs/notes/03-filesystem.md` §3.4.
pub(crate) const BIRTH_RESTRICTED: u32 = 0o600;
pub(crate) const BIRTH_MEM_STREAM: u32 = 0o666;
pub(crate) const BIRTH_KMSG: u32 = 0o644;
pub(crate) const BIRTH_TTYAUX: u32 = 0o666;

/// The mode `devtmpfs` creates the node registered under `name` with - the
/// table above, keyed by the names this kernel's `/dev` actually uses.
///
/// A name the table does not know is born strict: devtmpfs's default is
/// `0600`, and a class this kernel has not measured is one whose wide birth
/// nobody has evidence for. That direction is the deliberate one - a node born
/// too tight is opened by root and widened by udev's rules, while a node born
/// too wide is wider than Linux in every boot that runs none, and no rule is
/// even guaranteed to run.
pub(crate) fn birth_mode(name: &str) -> u32 {
    match name {
        "null" | "zero" | "full" | "random" | "urandom" => BIRTH_MEM_STREAM,
        "kmsg" => BIRTH_KMSG,
        "tty" | "ptmx" => BIRTH_TTYAUX,
        _ => BIRTH_RESTRICTED,
    }
}

/// One registered device, as an inode.
struct DevNode {
    ino: Ino,
    dev: Arc<dyn CharDevice>,
    /// The device number `st_rdev` reports - the identity libc's `ttyname`
    /// matches descriptors by when it walks `/dev`.
    dev_id: (u32, u32),
    /// What `chmod(2)`/`chown(2)`/`utimensat(2)` on this node leave behind, and
    /// what the permission checks and `stat` read. The mode it is born with is
    /// devtmpfs's, by [`birth_mode`]: `0600 root:root` for most classes, `0666`
    /// for the memory streams and the tty-aux aliases, `0644` for `/dev/kmsg`
    /// (see [`BIRTH_RESTRICTED`] for the measurements). Handing a class its
    /// group and widening it is udev's job, not this file's - which is why the
    /// birth is the strict number and `keeps_modes` is what lets a rule stick.
    perms: NodePerms,
}

impl Inode for DevNode {
    fn rdev(&self) -> Option<(u32, u32)> {
        Some(self.dev_id)
    }

    fn keeps_modes(&self) -> bool {
        self.perms.keeps()
    }

    fn mode(&self) -> u32 {
        self.perms.mode()
    }

    fn set_mode(&self, mode: u32) {
        self.perms.set_mode(mode);
    }

    fn owner(&self) -> (u32, u32) {
        self.perms.owner()
    }

    fn set_owner(&self, uid: u32, gid: u32) {
        self.perms.set_owner(uid, gid);
    }

    fn atime(&self) -> u64 {
        self.perms.atime()
    }

    fn mtime(&self) -> u64 {
        self.perms.mtime()
    }

    fn set_times(&self, atime: u64, mtime: u64) -> VfsResult<()> {
        self.perms.set_times(atime, mtime);
        Ok(())
    }

    fn as_chardev(&self) -> Option<&dyn CharDevice> {
        Some(&*self.dev)
    }

    /// The node's answer is its driver's: `mmap` on a character device is the
    /// driver's operation to have or to lack, so `/dev/zero` maps because the
    /// device behind it says so and `/dev/null` does not.
    fn maps_as_anonymous(&self) -> bool {
        self.dev.maps_as_anonymous()
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::CharDev,
            // Streams have no size; reporting one would be a lie.
            size: 0,
        }
    }

    fn read_at(&self, _offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        self.dev.read(buf)
    }

    fn write_at(&self, _offset: u64, buf: &[u8]) -> VfsResult<usize> {
        // A device that refuses writes does so before the write is offered to
        // it: the stream interface has no way to say no, and a device whose
        // answer is always ENOSPC should not have its bytes copied first.
        if let Some(error) = self.dev.write_error() {
            return Err(error);
        }
        Ok(self.dev.write(buf))
    }
}

/// A block device, as an inode: the disk and each of its partitions get a
/// name here, which is what makes them reachable from userland at all.
///
/// Reading one is reading the storage at an offset - a block device is the one
/// device whose `read_at` offset means something, and the one inode whose
/// [`Inode::as_block`] answers, because `mount(2)` receives its source as a
/// *path* and has to arrive at storage through the tree.
struct DevBlockNode {
    ino: Ino,
    dev: Arc<dyn crate::blk::BlockDev>,
    /// The device number `st_rdev` reports, and the number a mount of this
    /// node takes as its filesystem's `st_dev`.
    ///
    /// A block device without one is a node whose own identity is missing: `ls
    /// -l /dev/vda2` has no `254, 2` to print it by, `stat(2)` on it answers
    /// nothing about which device it is, and a mounted filesystem has no way to
    /// say which storage it came from - which is exactly the link `lsblk` and
    /// `df` follow to put a partition and its mount point on one line.
    dev_id: (u32, u32),
    /// The mode, owner and clocks this node keeps, like every other device
    /// node's - see [`NodePerms`]. It arrived last of the four device kinds,
    /// and the trace that found it is the measurement: a boot's only
    /// `utimensat` refusal named `BlockDev` with `rdev 254:1`, which is
    /// `/dev/vda1` - udev's node path sets the timestamps of the disks it
    /// finds, and a block node that answered `EOPNOTSUPP` there was the one
    /// node kind the devtmpfs half of this file had left out.
    ///
    /// The mode it is born with is devtmpfs's own `0600 root:root`
    /// ([`BIRTH_RESTRICTED`]). The older comment here claimed `0660`
    /// (`brw-rw----`) was "Linux's own devtmpfs birth for one"; the measurement
    /// says otherwise - a `null_blk` disk loaded with udev's queue frozen was
    /// `/dev/nullb0` `0600 0:0` at birth, and it is eudev's `GROUP=disk` rule
    /// (which names no `MODE`) that hands the node to the disk group afterwards.
    perms: NodePerms,
}

impl Inode for DevBlockNode {
    fn rdev(&self) -> Option<(u32, u32)> {
        Some(self.dev_id)
    }

    fn keeps_modes(&self) -> bool {
        self.perms.keeps()
    }

    fn mode(&self) -> u32 {
        self.perms.mode()
    }

    fn set_mode(&self, mode: u32) {
        self.perms.set_mode(mode);
    }

    fn owner(&self) -> (u32, u32) {
        self.perms.owner()
    }

    fn set_owner(&self, uid: u32, gid: u32) {
        self.perms.set_owner(uid, gid);
    }

    fn atime(&self) -> u64 {
        self.perms.atime()
    }

    fn mtime(&self) -> u64 {
        self.perms.mtime()
    }

    fn set_times(&self, atime: u64, mtime: u64) -> VfsResult<()> {
        self.perms.set_times(atime, mtime);
        Ok(())
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::BlockDev,
            size: self.dev.capacity_sectors() * 512,
        }
    }

    fn as_block(&self) -> Option<Arc<dyn crate::blk::BlockDev>> {
        Some(self.dev.clone())
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        // Reads past the end are an empty read, the same answer a file gives:
        // a caller sizing the device by reading it gets a stop rather than a
        // panic out of the driver underneath.
        let end = self.dev.capacity_sectors() * 512;
        if offset >= end {
            return Ok(0);
        }
        let len = buf.len().min((end - offset) as usize);
        if len == 0 {
            return Ok(0);
        }
        // A block device moves whole sectors from a sector boundary, and a
        // caller reading one does not: probing a filesystem reads the few
        // hundred bytes of a superblock out of the middle of the first
        // sector. The sector-sized window covering the request is read, and
        // the part that was asked for is copied out of it.
        let (first, covered) = window_for(offset, len as u64, end);
        let mut window = vec![0; covered as usize];
        self.dev.read_at(first, &mut window);
        let from = (offset - first) as usize;
        buf[..len].copy_from_slice(&window[from..from + len]);
        Ok(len)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> VfsResult<usize> {
        let end = self.dev.capacity_sectors() * 512;
        if offset >= end {
            return Err(VfsError::NoSpace);
        }
        let len = buf.len().min((end - offset) as usize);
        if len == 0 {
            return Ok(0);
        }
        // The read twin of the window above, with the same reason: a write
        // that does not cover whole sectors has to read them first, or it
        // would erase the bytes around what it was given.
        let (first, covered) = window_for(offset, len as u64, end);
        let mut window = vec![0; covered as usize];
        let at = (offset - first) as usize;
        self.dev.read_at(first, &mut window);
        window[at..at + len].copy_from_slice(&buf[..len]);
        self.dev.write_at(first, &window);
        Ok(len)
    }
}

/// A sector, the unit a block device moves.
const SECTOR: u64 = 512;

/// The sector-aligned window that covers `offset..offset + len` of a device
/// whose last byte is at `end`: where it starts and how many bytes it holds.
///
/// Both answers are in whole sectors because that is the only shape the
/// device underneath accepts, and the window is clipped to the device because
/// a read of its last partial sector must not ask for the sector after it.
fn window_for(offset: u64, len: u64, end: u64) -> (u64, u64) {
    let first = offset - offset % SECTOR;
    let last = offset + len;
    let wanted = last + (SECTOR - last % SECTOR) % SECTOR;
    (first, (wanted.min(end) - first).max(SECTOR))
}

/// The two questions an `rmdir` asks about a name before the name is taken
/// away: that it is a directory, and that nothing is under it.
///
/// One function for the two directories an `rmdir` can name - `/dev` itself and
/// a directory under it - because the answers are the same at either level,
/// and they are Linux's: measured on a host whose `/dev` is a devtmpfs
/// (`docs/notes/probes/probe_devfs_doors.c`), a populated directory is `ENOTEMPTY`
/// (39) whether it is the root's child or a child's, and a device node, a
/// regular file, and a symlink are all `ENOTDIR` (20), since `rmdir` does not
/// follow the last name. Emptiness is asked *before* the name is dropped, which
/// is what makes a refused `rmdir` leave the directory where it was.
fn check_empty_dir(node: &Arc<dyn Inode>) -> VfsResult<()> {
    if node.metadata().kind != NodeKind::Dir {
        return Err(VfsError::NotDir);
    }
    if !node.read_dir()?.is_empty() {
        return Err(VfsError::NotEmpty);
    }
    Ok(())
}

/// The one directory, holding every device by name.
struct DevRoot {
    clocks: Clocks,
    inodes: Mutex<RefCell<BTreeMap<String, Arc<dyn Inode>>>>,
    next_ino: Arc<AtomicU64>,
}

impl Inode for DevRoot {
    fn metadata(&self) -> Metadata {
        Metadata {
            ino: 0,
            kind: NodeKind::Dir,
            size: 0,
        }
    }

    fn mtime(&self) -> u64 {
        self.clocks.mtime()
    }

    fn atime(&self) -> u64 {
        self.clocks.atime()
    }

    /// `utimensat`: kept, on the shape Linux measures for a `/dev` directory,
    /// a device node's symlink and a socket (`docs/notes/probes/utimensat_host.c`) -
    /// a node that answers `EOPNOTSUPP` here is a node `touch` cannot use.
    fn set_times(&self, atime: u64, mtime: u64) -> VfsResult<()> {
        self.clocks.set(atime, mtime);
        Ok(())
    }

    fn lookup(&self, name: &str) -> VfsResult<Arc<dyn Inode>> {
        critical_section::with(|cs| {
            self.inodes
                .borrow(cs)
                .borrow()
                .get(name)
                .cloned()
                .ok_or(VfsError::NoEntry)
        })
    }

    fn read_dir(&self) -> VfsResult<Vec<(String, NodeKind)>> {
        critical_section::with(|cs| {
            let inodes = self.inodes.borrow(cs).borrow();
            // The kind each name actually carries: a listing that calls the
            // directories char devices is how `ls /dev` lies.
            Ok(inodes
                .iter()
                .map(|(name, node)| (name.clone(), node.metadata().kind))
                .collect())
        })
    }

    /// Make a directory - or a socket name - under `/dev`. Real devtmpfs lets
    /// userland make directories too - `mkdir` answered ENOSYS here, and the
    /// script Alpine's mdev runs for every hotplugged disk builds `/dev/block`
    /// and `/dev/disk` before it links anything into them, so its whole
    /// persistent-name pass died one syscall in. Sockets are the other half:
    /// devtmpfs permits `bind(2)` of a `SOCK_FILE` here, and busybox syslog
    /// does exactly that for `/dev/log` on every boot. Device nodes stay the
    /// driver's decision; a fifo would need a pipe face to be worth making.
    ///
    /// The number [`Inode::create`] carries is refused rather than ignored: the
    /// nodes this tree publishes are the drivers' own, each with the number its
    /// driver declared, and a device node made from a name alone would be a
    /// second kind of device with nothing behind it.
    fn create(
        &self,
        name: &str,
        kind: NodeKind,
        rdev: Option<(u32, u32)>,
    ) -> VfsResult<Arc<dyn Inode>> {
        if rdev.is_some() {
            return Err(VfsError::Unsupported);
        }
        match kind {
            NodeKind::Dir | NodeKind::Socket => {}
            _ => return Err(VfsError::Unsupported),
        }
        critical_section::with(|cs| {
            let mut inodes = self.inodes.borrow(cs).borrow_mut();
            if inodes.contains_key(name) {
                return Err(VfsError::Exists);
            }
            let ino = self.next_ino.fetch_add(1, Ordering::Relaxed);
            let node: Arc<dyn Inode> = if kind == NodeKind::Dir {
                Arc::new(DevDirNode {
                    ino,
                    clocks: Clocks::new(),
                    children: Mutex::new(RefCell::new(BTreeMap::new())),
                    next_ino: self.next_ino.clone(),
                })
            } else {
                Arc::new(DevSocketNode {
                    ino,
                    clocks: Clocks::new(),
                })
            };
            inodes.insert(String::from(name), node.clone());
            Ok(node)
        })
    }

    /// Name a symbolic link under `/dev`. mdev's persistent-storage script
    /// links every hotplugged disk into `/dev/block` and `/dev/disk` - without
    /// this the whole pass died on the first `ln -sf`.
    fn symlink(&self, name: &str, target: &str) -> VfsResult<Arc<dyn Inode>> {
        critical_section::with(|cs| {
            let mut inodes = self.inodes.borrow(cs).borrow_mut();
            if inodes.contains_key(name) {
                return Err(VfsError::Exists);
            }
            let ino = self.next_ino.fetch_add(1, Ordering::Relaxed);
            let node: Arc<dyn Inode> = Arc::new(DevSymlinkNode {
                ino,
                target: String::from(target),
                clocks: Clocks::new(),
            });
            inodes.insert(String::from(name), node.clone());
            Ok(node)
        })
    }

    /// Drop the child called `name`. `rm -f` in mdev's link script needs this,
    /// and a name that was registered by a driver goes with it - the driver
    /// still owns the device, the name was just one way to reach it.
    ///
    /// A *directory* is refused, with Linux's word for it: `unlink` removes a
    /// name whose contents are bytes, and a directory's contents are its
    /// children, so this is the door [`Self::rmdir`] exists to be told no.
    /// Measured on a host whose `/dev` *is* a devtmpfs
    /// (`docs/notes/probes/probe_devfs_doors.c`): `unlink` of a device node, a regular
    /// file or a symlink is served, and `unlink` of a directory - a mount point
    /// among them - answers `EISDIR` (21).
    fn unlink(&self, name: &str) -> VfsResult<()> {
        critical_section::with(|cs| {
            let mut inodes = self.inodes.borrow(cs).borrow_mut();
            match inodes.get(name).map(|node| node.metadata().kind) {
                None => Err(VfsError::NoEntry),
                Some(NodeKind::Dir) => Err(VfsError::IsDir),
                Some(_) => {
                    inodes.remove(name);
                    Ok(())
                }
            }
        })
    }

    /// Remove the **empty** directory called `name`.
    ///
    /// The second half of the idiom udev runs over `/dev/dri/by-path` at every
    /// boot - remove the directory, then publish the `by-path` links under it
    /// again - and the half this filesystem refused, which is what a boot
    /// printed once per boot: `mpos: syscall 84 (path /dev/dri/by-path) ->
    /// EOPNOTSUPP`, leaving that directory reachable only if the kernel itself
    /// had published it (`docs/uapi/` §5.2). `create` makes one and this takes
    /// it back, and the questions between them are Linux's, measured on a host
    /// whose `/dev` is a devtmpfs (`docs/notes/probes/probe_devfs_doors.c`): a name
    /// that is not a directory is `ENOTDIR` (20) whatever it is instead, one
    /// that still holds something is `ENOTEMPTY` (39), and a name nothing
    /// answers to is `ENOENT` (2). Both questions are asked *before* the name
    /// goes, so a refused `rmdir` leaves the directory where it was.
    fn rmdir(&self, name: &str) -> VfsResult<()> {
        check_empty_dir(&self.lookup(name)?)?;
        critical_section::with(|cs| {
            self.inodes
                .borrow(cs)
                .borrow_mut()
                .remove(name)
                .map(|_| ())
                .ok_or(VfsError::NoEntry)
        })
    }
}

/// A symbolic link under `/dev`, as mdev's persistent-name pass makes: the
/// target is a path, carried verbatim for [`Inode::readlink`].
struct DevSymlinkNode {
    ino: Ino,
    target: String,
    clocks: Clocks,
}

impl Inode for DevSymlinkNode {
    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::Symlink,
            size: self.target.len() as u64,
        }
    }

    fn mtime(&self) -> u64 {
        self.clocks.mtime()
    }

    fn atime(&self) -> u64 {
        self.clocks.atime()
    }

    /// `utimensat`: kept, on the shape Linux measures for a `/dev` directory,
    /// a device node's symlink and a socket (`docs/notes/probes/utimensat_host.c`) -
    /// a node that answers `EOPNOTSUPP` here is a node `touch` cannot use.
    fn set_times(&self, atime: u64, mtime: u64) -> VfsResult<()> {
        self.clocks.set(atime, mtime);
        Ok(())
    }

    fn readlink(&self) -> VfsResult<String> {
        Ok(self.target.clone())
    }
}

/// A socket name made by `bind(2)` - `/dev/log`.
///
/// It is a nameplate, not a pipe: the unix registry resolves a connect to a
/// live socket through this node's `(fs id, ino)` key, so the node itself
/// carries only its identity and kind. Opening the name is opening the
/// socket - which is decided by the registry lookup, not by anything here.
struct DevSocketNode {
    ino: Ino,
    clocks: Clocks,
}

impl Inode for DevSocketNode {
    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::Socket,
            size: 0,
        }
    }

    fn mtime(&self) -> u64 {
        self.clocks.mtime()
    }

    fn atime(&self) -> u64 {
        self.clocks.atime()
    }

    /// `utimensat`: kept, on the shape Linux measures for a `/dev` directory,
    /// a device node's symlink and a socket (`docs/notes/probes/utimensat_host.c`) -
    /// a node that answers `EOPNOTSUPP` here is a node `touch` cannot use.
    fn set_times(&self, atime: u64, mtime: u64) -> VfsResult<()> {
        self.clocks.set(atime, mtime);
        Ok(())
    }
}

/// A plain directory under `/dev` - `/dev/pts`, `/dev/shm` - which exists to
/// be a mountpoint, and the subdirectories mdev makes below `/dev/disk`.
/// Mountpoint directories hold nothing and refuse every name: what lands on
/// them is a whole filesystem. The ones userland creates hold children, so
/// the node carries a table and answers lookups, creation, linking and
/// unlinking for them.
pub(crate) struct DevDirNode {
    ino: u64,
    clocks: Clocks,
    children: Mutex<RefCell<BTreeMap<String, Arc<dyn Inode>>>>,
    next_ino: Arc<AtomicU64>,
}

impl DevDirNode {
    /// Place an already-built inode under this directory. This is how a
    /// driver that owns its node objects - the evdev devices, each with its
    /// own read/ioctl face - gets them into `/dev/input/` rather than the
    /// `/dev` root, which is the path udev and `libinput` look in.
    pub(crate) fn insert(&self, name: &str, inode: Arc<dyn Inode>) {
        critical_section::with(|cs| {
            self.children
                .borrow(cs)
                .borrow_mut()
                .insert(String::from(name), inode);
        });
    }

    /// Take a node back out of this directory, and say whether it was there.
    ///
    /// A device userland made and then destroyed needs this: its name was
    /// allocated to it for as long as it exists, and a `/dev/input/eventN` that
    /// outlives its device is a name that opens onto nothing - and one the next
    /// device of that kind can never be given, since names here are not reused
    /// by accident.
    pub(crate) fn remove(&self, name: &str) -> bool {
        critical_section::with(|cs| self.children.borrow(cs).borrow_mut().remove(name).is_some())
    }
}

impl Inode for DevDirNode {
    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::Dir,
            size: 0,
        }
    }

    fn mtime(&self) -> u64 {
        self.clocks.mtime()
    }

    fn atime(&self) -> u64 {
        self.clocks.atime()
    }

    /// `utimensat`: kept, on the shape Linux measures for a `/dev` directory,
    /// a device node's symlink and a socket (`docs/notes/probes/utimensat_host.c`) -
    /// a node that answers `EOPNOTSUPP` here is a node `touch` cannot use.
    fn set_times(&self, atime: u64, mtime: u64) -> VfsResult<()> {
        self.clocks.set(atime, mtime);
        Ok(())
    }

    fn lookup(&self, name: &str) -> VfsResult<Arc<dyn Inode>> {
        critical_section::with(|cs| {
            self.children
                .borrow(cs)
                .borrow()
                .get(name)
                .cloned()
                .ok_or(VfsError::NoEntry)
        })
    }

    fn read_dir(&self) -> VfsResult<Vec<(String, NodeKind)>> {
        critical_section::with(|cs| {
            let children = self.children.borrow(cs).borrow();
            Ok(children
                .iter()
                .map(|(name, node)| (name.clone(), node.metadata().kind))
                .collect())
        })
    }

    /// The same two kinds, in a directory a driver planted under `/dev`. The
    /// device number is refused here too - see the parent's `create`.
    fn create(
        &self,
        name: &str,
        kind: NodeKind,
        rdev: Option<(u32, u32)>,
    ) -> VfsResult<Arc<dyn Inode>> {
        if rdev.is_some() {
            return Err(VfsError::Unsupported);
        }
        match kind {
            NodeKind::Dir | NodeKind::Socket => {}
            _ => return Err(VfsError::Unsupported),
        }
        critical_section::with(|cs| {
            let mut children = self.children.borrow(cs).borrow_mut();
            if children.contains_key(name) {
                return Err(VfsError::Exists);
            }
            let ino = self.next_ino.fetch_add(1, Ordering::Relaxed);
            let node: Arc<dyn Inode> = if kind == NodeKind::Dir {
                Arc::new(DevDirNode {
                    ino,
                    clocks: Clocks::new(),
                    children: Mutex::new(RefCell::new(BTreeMap::new())),
                    next_ino: self.next_ino.clone(),
                })
            } else {
                Arc::new(DevSocketNode {
                    ino,
                    clocks: Clocks::new(),
                })
            };
            children.insert(String::from(name), node.clone());
            Ok(node)
        })
    }

    fn symlink(&self, name: &str, target: &str) -> VfsResult<Arc<dyn Inode>> {
        critical_section::with(|cs| {
            let mut children = self.children.borrow(cs).borrow_mut();
            if children.contains_key(name) {
                return Err(VfsError::Exists);
            }
            let ino = self.next_ino.fetch_add(1, Ordering::Relaxed);
            let node: Arc<dyn Inode> = Arc::new(DevSymlinkNode {
                ino,
                target: String::from(target),
                clocks: Clocks::new(),
            });
            children.insert(String::from(name), node.clone());
            Ok(node)
        })
    }

    /// Drop the child called `name`, with the same refusal its `create` above
    /// is the other half of: a *directory* is `EISDIR` here, because a name
    /// whose contents are children is removed by [`Self::rmdir`] and by nothing
    /// else (`docs/uapi/` §5.2; `docs/notes/probes/probe_devfs_doors.c` measured the
    /// word on a host).
    fn unlink(&self, name: &str) -> VfsResult<()> {
        critical_section::with(|cs| {
            let mut children = self.children.borrow(cs).borrow_mut();
            match children.get(name).map(|node| node.metadata().kind) {
                None => Err(VfsError::NoEntry),
                Some(NodeKind::Dir) => Err(VfsError::IsDir),
                Some(_) => {
                    children.remove(name);
                    Ok(())
                }
            }
        })
    }

    /// Remove the **empty** directory called `name` - this directory's own
    /// `create`'s other half, and the door the boot's `/dev/dri/by-path` pass
    /// needed. The measurement behind the words, and the same two questions
    /// asked of the root's own children, are on `DevRoot`'s `rmdir` above.
    fn rmdir(&self, name: &str) -> VfsResult<()> {
        check_empty_dir(&self.lookup(name)?)?;
        critical_section::with(|cs| {
            self.children
                .borrow(cs)
                .borrow_mut()
                .remove(name)
                .map(|_| ())
                .ok_or(VfsError::NoEntry)
        })
    }
}

/// The filesystem itself: a flat name space of devices.
pub struct DevFs {
    root: Arc<DevRoot>,
}

impl DevFs {
    pub fn new() -> Arc<DevFs> {
        Arc::new(DevFs {
            root: Arc::new(DevRoot {
                clocks: Clocks::new(),
                inodes: Mutex::new(RefCell::new(BTreeMap::new())),
                next_ino: Arc::new(AtomicU64::new(1)),
            }),
        })
    }

    /// Add a device under `name`. Panics on a duplicate: device names are as
    /// fixed as the drivers behind them.
    ///
    /// Registering a device also *announces* it: userland that has to find a
    /// device - an initramfs looking for its root, udev building `/dev` -
    /// learns about it from the event, and a device that is never announced
    /// is one nothing can find.
    pub fn register(&self, name: &str, dev: Arc<dyn CharDevice>) {
        self.register_id(name, dev, 0, 0)
    }

    /// [`register`](Self::register) with the device number the node reports
    /// as `st_rdev` - the tty names need real ones, because libc's `ttyname`
    /// identifies a descriptor by matching the number against `/dev`'s nodes.
    pub fn register_id(&self, name: &str, dev: Arc<dyn CharDevice>, major: u32, minor: u32) {
        let ino = self.root.next_ino.fetch_add(1, Ordering::Relaxed);
        let node: Arc<dyn Inode> = Arc::new(DevNode {
            ino,
            dev,
            dev_id: (major, minor),
            perms: NodePerms::new(birth_mode(name), 0, 0),
        });
        critical_section::with(|cs| {
            let prev = self
                .root
                .inodes
                .borrow(cs)
                .borrow_mut()
                .insert(String::from(name), node);
            assert!(prev.is_none(), "device {name} registered twice");
        });
        announce(name, subsystem_of(name), "/devices/virtual", 0, 0);
    }

    /// Add an empty directory under `name`, for the mountpoints userland
    /// expects `/dev` to carry: an init mounting devpts asks for `/dev/pts`
    /// the way it asks for `/proc`, and a devtmpfs that cannot hold the
    /// directory sends it looking for a tmpfs to mount a devpts on.
    pub(crate) fn register_dir(&self, name: &str) -> Arc<DevDirNode> {
        let ino = self.root.next_ino.fetch_add(1, Ordering::Relaxed);
        let node = Arc::new(DevDirNode {
            ino,
            clocks: Clocks::new(),
            children: Mutex::new(RefCell::new(BTreeMap::new())),
            next_ino: self.root.next_ino.clone(),
        });
        critical_section::with(|cs| {
            let prev = self
                .root
                .inodes
                .borrow(cs)
                .borrow_mut()
                .insert(String::from(name), node.clone() as Arc<dyn Inode>);
            assert!(prev.is_none(), "device {name} registered twice");
        });
        node
    }

    /// Add a symbolic link under `name`.
    ///
    /// `/dev/fd`, `/dev/stdin`, `/dev/stdout` and `/dev/stderr` are links on
    /// Linux - into `/proc/self/fd` and the three descriptors inside it - and
    /// a script that names `/dev/stdout` is naming a descriptor, not a device:
    /// `echo x > /dev/stdout` has to land wherever the shell's fd 1 goes. A
    /// device node there would be a second, unrelated thing that happened to
    /// answer to the same name.
    pub fn register_symlink(&self, name: &str, target: &str) {
        let ino = self.root.next_ino.fetch_add(1, Ordering::Relaxed);
        critical_section::with(|cs| {
            let prev = self.root.inodes.borrow(cs).borrow_mut().insert(
                String::from(name),
                Arc::new(DevSymlinkNode {
                    ino,
                    target: String::from(target),
                    clocks: Clocks::new(),
                }) as Arc<dyn Inode>,
            );
            assert!(prev.is_none(), "device {name} registered twice");
        });
    }

    /// Add an already-built inode under `name`.
    ///
    /// The tty is the reason this exists: a real devfs's tty names are all
    /// doors into one line discipline, whose termios and `as_tty` behaviour a
    /// bare character-device wrapper cannot answer - getty's `TIOCSCTTY`,
    /// a shell's `TCGETS` and every `isatty` ask the node itself.
    ///
    /// A driver-built inode arrives with its birth mode already set - the
    /// constructor's own `NodePerms`, given devtmpfs's number for that node's
    /// class ([`birth_mode`]) - because the driver is the one that knows which
    /// class its node is, and a table keyed by registration name here could
    /// only guess at the names a driver registers dynamically (`event0`,
    /// `tty3`).
    pub fn register_node(&self, name: &str, inode: Arc<dyn Inode>) {
        critical_section::with(|cs| {
            let prev = self
                .root
                .inodes
                .borrow(cs)
                .borrow_mut()
                .insert(String::from(name), inode);
            assert!(prev.is_none(), "device {name} registered twice");
        });
    }

    /// Add a block device under `name` - the disk itself, or one partition of
    /// it. These are the names `mount(2)` is pointed at, and the reason the
    /// choice of what to mount belongs to userland.
    ///
    /// The number the node carries comes from the system's numbering, asked by
    /// name - the same lookup the `add` event this publishes is built from, so
    /// `/dev/vda2`'s `st_rdev`, the `dev` attribute `/sys/class/block/vda2`
    /// publishes and the numbers a listener matches the event by are one fact
    /// with one source rather than three copies of it. A caller therefore does
    /// not pass a major and a minor in: only the disk's own driver knows which
    /// major its disks are numbered under, and it has already said so.
    pub fn register_block(&self, name: &str, dev: Arc<dyn crate::blk::BlockDev>) {
        let ino = self.root.next_ino.fetch_add(1, Ordering::Relaxed);
        let dev_id = crate::uevent::Numbering::of_this_machine()
            .find(name)
            .map(|(major, minor, _whole)| (major, minor))
            .unwrap_or((0, 0));
        let node: Arc<dyn Inode> = Arc::new(DevBlockNode {
            ino,
            dev,
            dev_id,
            perms: NodePerms::new(BIRTH_RESTRICTED, 0, 0),
        });
        critical_section::with(|cs| {
            let prev = self
                .root
                .inodes
                .borrow(cs)
                .borrow_mut()
                .insert(String::from(name), node);
            assert!(prev.is_none(), "device {name} registered twice");
        });
        announce_block(name);
    }
}

/// Announce a device on the event bus.
///
/// A device that is never announced is one no listener can find - which is
/// what an initramfs looking for its root does. The bus itself lives with the
/// network stack's module tree, so on the host (where there is no network
/// stack and nothing listening) this is a no-op.
fn announce(name: &str, subsystem: &'static str, devpath: &str, major: u32, minor: u32) {
    crate::uevent::publish(&crate::uevent::Event {
        action: "add",
        devpath: alloc::format!("{devpath}/{name}"),
        subsystem,
        devname: String::from(name),
        major,
        minor,
        extra: &[],
    });
}

/// Announce a block device, with the numbering `/sys` and `/dev` agree on:
/// a listener matches an event against a device by exactly these numbers.
fn announce_block(name: &str) {
    let numbering = crate::uevent::Numbering::of_this_machine();
    let (major, minor, _whole) = numbering.find(name).unwrap_or((0, 0, false));
    // The tree the name hangs under comes from the numbering, which got it from
    // the disk's own driver: a virtio disk and a SATA disk are the same shape
    // here and not the same device, and only the driver knows which it is.
    let devpath = numbering
        .devpath_of(name)
        .unwrap_or("/devices/virtual/block");
    announce(name, "block", devpath, major, minor);
}

/// The subsystem a device belongs to, by the name it is registered under.
///
/// These are Linux's own subsystem names - `/sys/class/tty`, `/sys/class/mem`,
/// `/sys/class/misc` - because a listener sorts events by them, and an
/// invented name is an event it cannot place.
fn subsystem_of(name: &str) -> &'static str {
    match name {
        // Both serial names, because this table is asked by *name* about a node
        // that is the console tty on whichever machine published it: `ttyS0` is
        // x86_64's spelling of the first serial port and `ttyAMA0` aarch64's, and
        // `drivers::devices::standard_devfs` registers exactly one of them.
        "tty" | "console" | "ttyS0" | "ttyAMA0" => "tty",
        "null" | "zero" | "random" | "urandom" => "mem",
        _ => "misc",
    }
}

impl FileSystem for DevFs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn name(&self) -> &'static str {
        "devfs"
    }
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicUsize, Ordering};

    use critical_section::Mutex;

    use super::{CharDevice, DevFs};
    use crate::vfs::{File, FileSystem, Inode, NodeKind, VfsError, VfsResult};

    /// Emits its bytes once, then end of input.
    struct Source {
        bytes: &'static [u8],
        taken: AtomicUsize,
    }

    impl CharDevice for Source {
        fn read(&self, buf: &mut [u8]) -> VfsResult<usize> {
            let start = self.taken.fetch_add(buf.len(), Ordering::Relaxed);
            if start >= self.bytes.len() {
                return Ok(0);
            }
            let end = (start + buf.len()).min(self.bytes.len());
            buf[..end - start].copy_from_slice(&self.bytes[start..end]);
            Ok(end - start)
        }

        fn write(&self, _buf: &[u8]) -> usize {
            0
        }
    }

    /// Keeps everything written to it, for the test to inspect.
    struct Sink {
        got: Mutex<core::cell::RefCell<Vec<u8>>>,
    }

    impl CharDevice for Sink {
        fn read(&self, _buf: &mut [u8]) -> VfsResult<usize> {
            Ok(0)
        }

        fn write(&self, buf: &[u8]) -> usize {
            critical_section::with(|cs| {
                self.got.borrow(cs).borrow_mut().extend_from_slice(buf);
            });
            buf.len()
        }
    }

    fn sink() -> Arc<Sink> {
        Arc::new(Sink {
            got: Mutex::new(core::cell::RefCell::new(Vec::new())),
        })
    }

    /// A block device with no storage behind it. What a block *node* is asked
    /// here is about its attributes, and a claim about them has no reason to
    /// move sectors.
    struct BlankDisk;

    impl crate::blk::BlockDev for BlankDisk {
        fn capacity_sectors(&self) -> u64 {
            8
        }

        fn read_at(&self, _offset: u64, buf: &mut [u8]) {
            buf.fill(0);
        }

        fn write_at(&self, _offset: u64, _buf: &[u8]) {}
    }

    #[test]
    fn devices_appear_by_name_and_report_their_kind() {
        let _bus = crate::uevent::test_bus::take();
        let fs = DevFs::new();
        fs.register(
            "null",
            Arc::new(Source {
                bytes: b"",
                taken: AtomicUsize::new(0),
            }),
        );
        let root = fs.root();

        let null = root.lookup("null").unwrap();
        let meta = null.metadata();
        assert_eq!(meta.kind, NodeKind::CharDev);
        assert_eq!(meta.size, 0);
        assert_eq!(root.lookup("nope").err(), Some(VfsError::NoEntry));
    }

    #[test]
    fn a_stream_reads_in_order_through_the_description_cursor() {
        let _bus = crate::uevent::test_bus::take();
        let fs = DevFs::new();
        fs.register(
            "src",
            Arc::new(Source {
                bytes: b"abcdef",
                taken: AtomicUsize::new(0),
            }),
        );

        let file = File::new(fs.root().lookup("src").unwrap());
        let mut buf = [0u8; 4];
        // The offset the inode layer passes is ignored; the description's
        // cursor is what walks the stream.
        assert_eq!(file.read(&mut buf).unwrap(), 4);
        assert_eq!(&buf, b"abcd");
        assert_eq!(file.read(&mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], b"ef");
        assert_eq!(file.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn writes_land_in_the_device() {
        let _bus = crate::uevent::test_bus::take();
        let fs = DevFs::new();
        let dev = sink();
        fs.register("sink", dev.clone());

        let file = File::new(fs.root().lookup("sink").unwrap());
        assert_eq!(file.write(b"hi").unwrap(), 2);
        assert_eq!(file.write(b" there").unwrap(), 6);
        critical_section::with(|cs| {
            assert_eq!(&*dev.got.borrow(cs).borrow(), b"hi there");
        });
    }

    #[test]
    #[should_panic = "registered twice"]
    fn registering_the_same_name_twice_is_a_bug() {
        let _bus = crate::uevent::test_bus::take();
        let fs = DevFs::new();
        fs.register("null", sink());
        fs.register("null", sink());
    }

    #[test]
    fn chmod_on_a_device_sticks_and_is_policed() {
        // The whole point of the node storing a mode: an answer of success
        // to `chmod` means the number is really there afterwards, and the
        // permission checks read it - which, before this, they could not,
        // and a udev `MODE=` rule was a line of logs and nothing else.
        let _bus = crate::uevent::test_bus::take();
        let fs = DevFs::new();
        fs.register("null", sink());
        let node = fs.root().lookup("null").unwrap();
        assert!(node.keeps_modes(), "a device node keeps what it is told");
        assert_eq!(
            node.mode(),
            0o666,
            "and is born at devtmpfs's measured mem-stream mode"
        );

        let writable_by_anyone = crate::vfs::Caller::ids(1, 1);
        assert!(crate::vfs::may_as(writable_by_anyone, &node, crate::vfs::W_OK).is_ok());

        node.set_mode(0o600);
        assert_eq!(node.mode(), 0o600);
        assert_eq!(
            crate::vfs::may_as(writable_by_anyone, &node, crate::vfs::W_OK).err(),
            Some(VfsError::Access),
            "the tightened mode is what the next check sees"
        );
        assert!(
            crate::vfs::may_as(crate::vfs::Caller::root(), &node, crate::vfs::W_OK).is_ok(),
            "and root still reaches it, the way CAP_DAC_OVERRIDE does"
        );

        // chown moves the triads along with it: the new owner reads what the
        // old root grant took away.
        node.set_owner(1, 1);
        assert_eq!(node.owner(), (1, 1));
        assert!(crate::vfs::may_as(writable_by_anyone, &node, crate::vfs::W_OK).is_ok());
    }

    #[test]
    fn the_birth_table_is_the_measured_one() {
        // The counterfactual this change is pinned by: every class that used to
        // be born 0666 must keep the number devtmpfs gave it, and the classes
        // devtmpfs really does widen at creation must stay wide. Numbers and
        // the three boots that produced them: `birth_mode`'s doc.
        for name in ["null", "zero", "full", "random", "urandom", "tty", "ptmx"] {
            assert_eq!(super::birth_mode(name), 0o666, "{name}");
        }
        assert_eq!(super::birth_mode("kmsg"), 0o644, "kmsg");
        for name in [
            "console",
            "ttyS0",
            "ttyAMA0",
            "tty0",
            "tty1",
            "tty63",
            "hvc0",
            "hvc",
            "card0",
            "renderD128",
            "fb0",
            "event0",
            "uinput",
            "rtc0",
            "rtc",
            "hwrng",
            "dsp",
            "vda",
            "vda1",
            "vda2",
            "sda",
            "sda1",
        ] {
            assert_eq!(super::birth_mode(name), 0o600, "{name}");
        }
        // The direction the fallback takes for a class nobody measured.
        assert_eq!(super::birth_mode("an-unmeasured-node"), 0o600);
    }

    #[test]
    fn a_node_is_born_with_devtmpfs_s_mode_for_its_class() {
        // The table above is one thing; that the registrars *ask* it is the
        // other. This registers each class and reads the node back.
        let _bus = crate::uevent::test_bus::take();
        let fs = DevFs::new();
        fs.register("null", sink());
        fs.register("console", sink());
        fs.register("kmsg", sink());
        fs.register("ttyS0", sink());
        fs.register_block("vda1", Arc::new(BlankDisk));

        let node = |name: &str| fs.root().lookup(name).unwrap();
        assert_eq!(
            node("null").mode(),
            0o666,
            "a mem-class stream is born 0666"
        );
        assert_eq!(node("kmsg").mode(), 0o644, "kmsg is born 0644");
        assert_eq!(node("console").mode(), 0o600, "console is born 0600");
        assert_eq!(node("ttyS0").mode(), 0o600, "a serial tty is born 0600");
        assert_eq!(node("vda1").mode(), 0o600, "a block node is born 0600");
        for name in ["null", "console", "kmsg", "ttyS0", "vda1"] {
            assert_eq!(node(name).owner(), (0, 0), "devtmpfs births root:root");
        }
    }

    #[test]
    fn directories_make_dirs_and_sockets_only() {
        let fs = DevFs::new();
        // A device node - and any other kind - is still the driver's decision.
        assert_eq!(
            fs.root().create("node", NodeKind::CharDev, None).err(),
            Some(VfsError::Unsupported)
        );
        assert_eq!(
            fs.root().create("plain", NodeKind::File, None).err(),
            Some(VfsError::Unsupported)
        );
        // A socket name is the caller's: bind(2) of /dev/log arrives here.
        let sock = fs.root().create("log", NodeKind::Socket, None).unwrap();
        assert_eq!(sock.metadata().kind, NodeKind::Socket);
        assert_eq!(
            fs.root().lookup("log").unwrap().metadata().ino,
            sock.metadata().ino
        );
        assert_eq!(
            fs.root().create("log", NodeKind::Socket, None).err(),
            Some(VfsError::Exists)
        );
        // unlink retires the name, and the same name is bindable again -
        // syslog's restart path is create, unlink, create.
        fs.root().unlink("log").unwrap();
        assert_eq!(fs.root().lookup("log").err(), Some(VfsError::NoEntry));
        assert!(fs.root().create("log", NodeKind::Socket, None).is_ok());
    }

    #[test]
    fn a_made_directory_is_removable_and_unlink_refuses_one() {
        // The idiom a desktop runs at every boot: udev removes
        // `/dev/dri/by-path` and then publishes the `by-path` links under it
        // again. This filesystem served the `mkdir` and refused the `rmdir`
        // (`EOPNOTSUPP` on the wire, once per boot), so the directory was
        // reachable only if the kernel itself had published it - the gap
        // `docs/uapi/` §5.2 carried. The claims below follow the host's table
        // (`docs/notes/probes/probe_devfs_doors.c`, a `/dev` that is a devtmpfs):
        // both calls answer 0, the second `mkdir` of one name is EEXIST, and
        // the *other* removal door refuses the kind.
        let fs = DevFs::new();
        let root = fs.root();

        let dir = root
            .create("disk", NodeKind::Dir, None)
            .expect("mkdir /dev/disk");
        assert_eq!(
            root.create("disk", NodeKind::Dir, None).err(),
            Some(VfsError::Exists)
        );
        assert_eq!(
            root.lookup("disk").unwrap().metadata().ino,
            dir.metadata().ino,
            "the name reaches the node mkdir handed back"
        );

        // A directory is what `unlink` refuses: Linux's EISDIR, and the reason
        // the trait has two removal entries rather than one.
        assert_eq!(root.unlink("disk").err(), Some(VfsError::IsDir));
        assert!(root.lookup("disk").is_ok(), "the refusal took nothing away");

        assert_eq!(root.rmdir("disk"), Ok(()));
        assert_eq!(root.lookup("disk").err(), Some(VfsError::NoEntry));
        assert_eq!(root.rmdir("disk"), Err(VfsError::NoEntry));
    }

    #[test]
    fn the_removal_doors_answer_for_the_other_kinds() {
        // The rest of that table: what the two doors say about a directory
        // that still holds something, about a device node, about a link to a
        // directory, and about a name nothing ever made.
        let _bus = crate::uevent::test_bus::take();
        let fs = DevFs::new();
        fs.register("null", sink());
        let root = fs.root();

        // A directory holding a child: ENOTEMPTY, and the name survives. That
        // is the whole reason `rmdir` is not a recursive delete.
        let dri = root
            .create("dri", NodeKind::Dir, None)
            .expect("mkdir /dev/dri");
        dri.create("by-path", NodeKind::Dir, None)
            .expect("mkdir /dev/dri/by-path");
        assert_eq!(root.rmdir("dri"), Err(VfsError::NotEmpty));
        assert!(
            root.lookup("dri").is_ok(),
            "a refused rmdir takes nothing away"
        );

        // The nested door, which is exactly where udev's pass lands and the
        // half `DevDirNode`'s own `create` had no answer for.
        assert_eq!(dri.unlink("by-path").err(), Some(VfsError::IsDir));
        assert_eq!(dri.rmdir("by-path"), Ok(()));
        assert_eq!(root.rmdir("dri"), Ok(()));

        // A device node: ENOTDIR from this door, and `unlink` - not `rmdir` -
        // is the one that retires the name. Both are the host's answers.
        assert_eq!(root.rmdir("null").err(), Some(VfsError::NotDir));
        assert_eq!(root.unlink("null"), Ok(()));

        // A link to a directory is refused too: `rmdir` does not follow the
        // last name, so the link's own kind is what answers.
        root.create("target", NodeKind::Dir, None)
            .expect("mkdir /dev/target");
        root.symlink("link", "/dev/target").expect("symlink");
        assert_eq!(root.rmdir("link").err(), Some(VfsError::NotDir));
        assert_eq!(root.unlink("link"), Ok(()));
        assert_eq!(root.rmdir("target"), Ok(()));

        // And a name nothing ever made.
        assert_eq!(root.rmdir("gone").err(), Some(VfsError::NoEntry));
    }

    /// The clocks claim, made of whichever device node the caller hands in:
    /// the node takes a stamp, `stat`'s reader reads both words back, and the
    /// two words move independently.
    fn keeps_the_clocks(node: &Arc<dyn Inode>, what: &str) {
        assert_eq!(
            (node.atime(), node.mtime()),
            (0, 0),
            "a {what} node nobody has stamped reports the trait's zero, not a made-up time"
        );

        node.set_times(111, 222).expect("utimensat");
        assert_eq!(node.atime(), 111, "a {what} node's st_atime took the value");
        assert_eq!(node.mtime(), 222, "a {what} node's st_mtime took the value");
        assert_eq!(
            node.ctime(),
            222,
            "and its ctime follows the mtime, the trait's default for one clock"
        );

        // The two words are independent - `touch -a` sends an atime with
        // `UTIME_OMIT` in the other slot, and the syscall resolves each
        // sentinel against what the node reports - so a node that folded them
        // into one would hand back the other's number here.
        node.set_times(333, 222).expect("utimensat, mtime omitted");
        assert_eq!((node.atime(), node.mtime()), (333, 222));
    }

    #[test]
    fn device_nodes_keep_the_clocks_they_are_given() {
        // udev's node path sets the timestamps of every device node it manages.
        // This filesystem answered the trait's default `EOPNOTSUPP` instead -
        // one line of a boot's log, and a caller sent down a path Linux never
        // sends it down (`docs/uapi/` §5.2). The mode next door was already
        // kept, which is how the two halves came to disagree.
        let _bus = crate::uevent::test_bus::take();
        let fs = DevFs::new();
        fs.register("sink", sink());
        fs.register_block("vda1", Arc::new(BlankDisk));

        // The node the filesystem makes around a driver, and the block node
        // beside it. The second is the kind this file left out until a boot
        // said so: its one refusal named `BlockDev` with `rdev 254:1`, which is
        // `/dev/vda1`.
        keeps_the_clocks(&fs.root().lookup("sink").unwrap(), "character");
        keeps_the_clocks(&fs.root().lookup("vda1").unwrap(), "block");
    }

    #[test]
    fn path_named_nodes_keep_the_clocks_they_are_given() {
        // §15.32 wired the character and block nodes, and the refusal a
        // desktop showed came back right after "Populating /dev with existing
        // devices through uevents" - the pass where udev *names a symlink*
        // (`/dev/root`) and mdev lays directories. Measured on a host, `/dev`
        // itself and a device node's symlink both keep the two clocks, so the
        // four nodes still answering the trait's default - the root, an mdev
        // directory, a link and a socket name - keep them too.
        let _bus = crate::uevent::test_bus::take();
        let fs = DevFs::new();
        fs.register_dir("dri");
        fs.register_symlink("root", "vda1");
        let sock = fs.root().create("log", NodeKind::Socket, None).unwrap();

        keeps_the_clocks(&fs.root(), "/dev itself");
        keeps_the_clocks(&fs.root().lookup("dri").unwrap(), "/dev/dri");
        keeps_the_clocks(&fs.root().lookup("root").unwrap(), "/dev/root");
        keeps_the_clocks(&sock, "/dev/log");
    }

    #[test]
    fn read_dir_lists_every_registered_device() {
        let _bus = crate::uevent::test_bus::take();
        let fs = DevFs::new();
        fs.register("null", sink());
        fs.register("sink", sink());

        let listed = fs.root().read_dir().unwrap();
        assert_eq!(listed.len(), 2);
        assert!(
            listed.iter().all(
                |(name, kind)| *kind == NodeKind::CharDev && (name == "null" || name == "sink")
            )
        );
    }

    /// A device whose mapping is anonymous memory.
    ///
    /// Stands in for `/dev/zero`: the driver answers, the node passes the answer
    /// through, and a device that says nothing keeps the trait's `false` - which
    /// is the half that matters, because a node wrongly claiming this accepts a
    /// mapping whose first touch is a `SIGSEGV` instead of an errno at the call.
    struct Zeroish;

    impl CharDevice for Zeroish {
        fn read(&self, buf: &mut [u8]) -> VfsResult<usize> {
            buf.fill(0);
            Ok(buf.len())
        }

        fn write(&self, buf: &[u8]) -> usize {
            buf.len()
        }

        fn maps_as_anonymous(&self) -> bool {
            true
        }
    }

    #[test]
    fn the_node_answers_a_mapping_question_the_way_its_driver_does() {
        let _bus = crate::uevent::test_bus::take();
        let fs = DevFs::new();
        fs.register("zeroish", Arc::new(Zeroish));
        fs.register("null", sink());

        let zeroish = fs.root().lookup("zeroish").unwrap();
        assert!(
            zeroish.maps_as_anonymous(),
            "the driver's answer is the node's"
        );
        assert!(
            !zeroish.mappable(),
            "and it is a *different* question: /dev/zero maps although its \\
             bytes are not storage - its read_at invents them"
        );

        let null = fs.root().lookup("null").unwrap();
        assert!(
            !null.maps_as_anonymous(),
            "a device that says nothing is not a mapping"
        );
        assert!(!null.mappable(), "and has no bytes to be one either");
    }
}
