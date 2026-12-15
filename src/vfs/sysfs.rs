//! `/sys`: the sysfs tree.
//!
//! On Linux this is where drivers publish themselves, and it is a large and
//! growing surface. What this kernel must publish is smaller, and it is not
//! optional: userland that has to *find* a device reads `/sys` to learn which
//! devices exist, and - for the ones that appeared before it started looking -
//! writes to a device's `uevent` attribute to have the kernel announce it
//! again. mkinitfs's `nlplug-findfs` is exactly that program, and an initramfs
//! with no `/sys` to walk cannot find its root.
//!
//! So the tree is the block devices, spelled the way Linux spells them:
//!
//!   /class/block/vda3/dev      "254:3" - the numbers `/dev` nodes are made of
//!   /class/block/vda3/uevent   the keys a device event carries, and writable:
//!                              writing `add` re-announces the device
//!   /kernel/ostype             what this kernel is
//!
//! The numbering comes from [`crate::uevent::Numbering`], the same function
//! the events and the `/dev` nodes use, so the three cannot disagree about
//! what `vda3` is.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::sync::spin::RefLock;

use super::{FileSystem, Ino, Inode, Metadata, NodeKind, VfsError, VfsResult};
use crate::pci::Device;
use crate::uevent::{Event, Numbering};

/// The permission bits a sysfs attribute reports about itself: the read-only
/// one, and the one that can also be written.
///
/// Linux's own split - `DEVICE_ATTR_RO` against `DEVICE_ATTR_RW` - measured
/// on a current host over the attributes this tree builds. `0444`: a PCI
/// function's `vendor`, `device`, `class`, `irq`, `modalias`, `resource` and
/// `power_state`, a block device's `dev`, `size` and `partition`, an input
/// node's `name`, and a DRM node's `dev`. `0644`: `uevent` on either (writing
/// it is how `udevadm trigger` re-announces a device) and the configuration
/// space window `config`. This kernel reported its kind's default `0644` for
/// every one of them, so each read-only attribute claimed a write it does not
/// answer (`docs/uapi/` §5.2).
const SYS_RO_ATTR_MODE: u32 = 0o444;
const SYS_RW_ATTR_MODE: u32 = 0o644;

/// One `/sys/devices/system/cpu` list's body, rendered on each read: the
/// machine's online set can change (`smp::set_online_mask`), so the tree stores
/// the question rather than the answer.
type CpuListRender = fn() -> String;

/// A sysfs directory. Its entries are fixed at mount time: what the kernel
/// has is what the kernel has, and a directory that grew one on demand would
/// be a second device registry.
struct SysDir {
    ino: Ino,
    entries: RefLock<BTreeMap<String, Arc<dyn Inode>>>,
    /// The permission bits Linux gives *this* directory - `0755` unless the
    /// tree's own root passed `0555` - and the place a `chmod` leaves its word,
    /// as Linux's kernfs keeps it on the inode (`docs/notes/` §3.23).
    mode: AtomicU32,
}

impl SysDir {
    fn new(ino: Ino) -> Arc<SysDir> {
        // `0755`: the word every directory under `/sys` reports on Linux, and
        // the one its own entries are created with here (`/sys` itself is the
        // tree's `0555`, passed explicitly by `SysFs::new`).
        SysDir::own(ino, 0o755)
    }

    /// A directory whose own word is Linux's rather than the kind's default.
    ///
    /// Measured on a current host, `/sys` itself is `0555` while every
    /// directory under it - `/sys/class`, `/sys/bus`, `/sys/devices`,
    /// `/sys/kernel`, `/sys/dev` - is the `0755` of the kind, so this
    /// constructor has exactly one caller.
    fn own(ino: Ino, mode: u32) -> Arc<SysDir> {
        Arc::new(SysDir {
            ino,
            entries: RefLock::new(BTreeMap::new()),
            mode: AtomicU32::new(mode),
        })
    }

    fn add(&self, name: &str, node: Arc<dyn Inode>) -> Arc<dyn Inode> {
        crate::sync::irq::with(|cs| {
            let mut entries = self.entries.borrow(cs).borrow_mut();
            // A name is taken or it is free. Inserting over one would drop
            // whatever was there - silently, and only for the reader who went
            // looking for it - so the second add of a name is a bug to fix,
            // not a directory to replace.
            assert!(
                !entries.contains_key(name),
                "sysfs: {name} is already in this directory"
            );
            entries.insert(String::from(name), node.clone());
        });
        node
    }

    fn add_dir(&self, name: &str, ino: Ino) -> Arc<SysDir> {
        let dir = SysDir::new(ino);
        self.add(name, dir.clone());
        dir
    }
}

impl Inode for SysDir {
    /// This node's word is its own: a `chmod` by the caller the word permits
    /// stores it here, for the mount's life - Linux's kernfs does the same on
    /// the inode (measured: root's `chmod 0700 /sys/kernel` answers `0` and
    /// `stat` then reports `0700`, while an ordinary user's is `EPERM`;
    /// the p.c probe).
    fn keeps_modes(&self) -> bool {
        true
    }

    fn set_mode(&self, mode: u32) {
        self.mode.store(mode & 0o7777, Ordering::Relaxed);
    }
    /// sysfs reports a mode and keeps no timestamps, and Linux answers `0` to
    /// root's `utimensat(2)` here (an ordinary user gets `EACCES` from the
    /// reported word, which `may_touch` asks) - measured, the p2.c probe.
    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    /// What Linux answers for `st_nlink`: two (`.` and `..`) plus one per real
    /// subdirectory, the same rule procfs follows for its ordinary directories
    /// (`docs/notes/` §4aa). Measured on the host for the two that have any:
    /// `/sys` is `13` (`2 + 11` subdirectories) and `/sys/kernel` is `18`
    /// (`2 + 16`), while this tree answered the flat `2` every directory got
    /// before it kept the count.
    fn nlink(&self) -> Option<u64> {
        Some(
            2 + self
                .read_dir()
                .map(|listed| {
                    listed
                        .iter()
                        .filter(|(_, kind)| *kind == NodeKind::Dir)
                        .count() as u64
                })
                .unwrap_or(0),
        )
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::Dir,
            size: 0,
        }
    }

    fn mode(&self) -> u32 {
        self.mode.load(Ordering::Relaxed)
    }

    fn lookup(&self, name: &str) -> VfsResult<Arc<dyn Inode>> {
        crate::sync::irq::with(|cs| {
            self.entries
                .borrow(cs)
                .borrow()
                .get(name)
                .cloned()
                .ok_or(VfsError::NoEntry)
        })
    }

    fn read_dir(&self) -> VfsResult<Vec<(String, NodeKind)>> {
        crate::sync::irq::with(|cs| {
            let entries = self.entries.borrow(cs).borrow();
            Ok(entries
                .iter()
                .map(|(name, node)| (name.clone(), node.metadata().kind))
                .collect())
        })
    }
}

/// A read-only attribute with fixed contents.
struct SysFile {
    ino: Ino,
    /// The word a `chmod` leaves here, kept for the mount's life as Linux's
    /// kernfs keeps it on the inode (`docs/notes/` §3.23).
    mode: AtomicU32,
    content: &'static str,
}

impl Inode for SysFile {
    /// A `SysFile` is a value kernfs renders and nothing can set: Linux's
    /// `kernfs_fop_open` refuses an `O_WRONLY`/`O_RDWR` open of such an
    /// attribute with `EACCES` before the caller's ids are even weighed - root
    /// gets `EACCES` on a `0444` attribute and a descriptor on a writable one
    /// (measured, the q.c probe, `docs/notes/` §3.25).
    fn has_write_method(&self) -> bool {
        false
    }

    /// This node's word is its own: a `chmod` by the caller the word permits
    /// stores it here, for the mount's life - Linux's kernfs does the same on
    /// the inode (measured: root's `chmod 0700 /sys/kernel` answers `0` and
    /// `stat` then reports `0700`, while an ordinary user's is `EPERM`;
    /// the p.c probe).
    fn keeps_modes(&self) -> bool {
        true
    }

    fn set_mode(&self, mode: u32) {
        self.mode.store(mode & 0o7777, Ordering::Relaxed);
    }
    /// sysfs reports a mode and keeps no timestamps, and Linux answers `0` to
    /// root's `utimensat(2)` here (an ordinary user gets `EACCES` from the
    /// reported word, which `may_touch` asks) - measured, the p2.c probe.
    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            size: self.content.len() as u64,
        }
    }

    fn mode(&self) -> u32 {
        self.mode.load(Ordering::Relaxed)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        let bytes = self.content.as_bytes();
        let start = offset.min(bytes.len() as u64) as usize;
        let end = (start + buf.len()).min(bytes.len());
        buf[..end - start].copy_from_slice(&bytes[start..end]);
        Ok(end - start)
    }
}

/// The `uevent` file a **directory** carries: Linux puts one on every kobject, and
/// on a directory that is not a device it is empty.
///
/// Measured on this host (7.2.11): `/sys/devices/pci0000:00/uevent` is `0644`, 0
/// bytes, and a root write of `add` answers `0`; `/sys/bus/pci/uevent` is the same
/// file whose word is printed and whose value is never used (a device's own
/// `uevent` is what a listener reads). Directories without a kobject behind them -
/// `/sys/bus`, `/sys/class`, `/sys/devices/virtual`, `/sys/class/net` - have no
/// such file at all, so the rule is per directory and not per kind.
///
/// The emptiness is the answer: `udevadm` (pid 18) asked for
/// `/sys/devices/pci0000:00/uevent` and this tree answered `ENOENT`
/// (the info-boot.log probe), which reads as "no such directory".
struct SysEmptyEvent {
    ino: Ino,
    mode: AtomicU32,
}

impl Inode for SysEmptyEvent {
    fn has_write_method(&self) -> bool {
        false
    }

    fn keeps_modes(&self) -> bool {
        true
    }

    fn set_mode(&self, mode: u32) {
        self.mode.store(mode & 0o7777, Ordering::Relaxed);
    }

    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            size: 0,
        }
    }

    fn mode(&self) -> u32 {
        self.mode.load(Ordering::Relaxed)
    }

    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> VfsResult<usize> {
        Ok(0)
    }
}

/// An attribute whose text is the driver's answer at the moment of the read.
///
/// A netlink link declaration can be *changed* - `SIOCSIFMTU`, a rename, a
/// link going up - so a word stored when the tree was built would be a claim
/// about the machine at boot, not about the machine. Linux's `netdev_show`
/// reads the device every time; this is the same rule for the attributes whose
/// value the stack owns (`/sys/class/net/*`, `docs/notes/` §7.9o).
///
/// Not `has_write_method`: nothing here is settable through the file (the
/// `mtu` door is `SIOCSIFMTU`, as in Linux, where `mtu` is `0644` but its
/// `store` is the device's own and not a general writable attribute).
struct SysLiveFile {
    ino: Ino,
    mode: AtomicU32,
    /// The answer, made at the read: whatever the closure captured was the
    /// driver's value when the tree was built, and a `&'static str` here would
    /// be that value for the mount's life.
    render: Arc<dyn Fn() -> alloc::string::String + Send + Sync>,
}

impl Inode for SysLiveFile {
    fn has_write_method(&self) -> bool {
        false
    }

    fn keeps_modes(&self) -> bool {
        true
    }

    fn set_mode(&self, mode: u32) {
        self.mode.store(mode & 0o7777, Ordering::Relaxed);
    }

    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            size: (self.render)().len() as u64,
        }
    }

    fn mode(&self) -> u32 {
        self.mode.load(Ordering::Relaxed)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        let content = (self.render)();
        let bytes = content.as_bytes();
        let start = (offset as usize).min(bytes.len());
        let n = buf.len().min(bytes.len() - start);
        buf[..n].copy_from_slice(&bytes[start..start + n]);
        Ok(n)
    }
}

/// The number of the last uevent this kernel sent, as `/sys/kernel/uevent_seqnum`.
///
/// It is the one fact udev's `settle` needs before it will stop: libudev's
/// `udev_queue_get_queue_is_empty()` compares this counter with udevd's own,
/// and a **missing** file makes that call an error, which `udevadm settle`
/// treats as "not empty" -- so it waits out its whole timeout. Measured on the
/// desktop image: `udev-settle` parked 120 s in `poll(7)` with nothing in the
/// block layer, and `/sys/kernel/uevent_seqnum` did not exist
/// (the settle.txt probe, `docs/notes/` §7.9c).
///
/// The shape is Linux's attribute: `0444`, a decimal word and a newline, read
/// from the live counter rather than stored, because the counter moves under
/// the reader (`/sys/kernel/uevent_seqnum` is `uevent_seqnum_show` there).
struct SysSeqnum {
    ino: Ino,
    /// The word a `chmod` leaves here, kept for the mount's life as Linux's
    /// kernfs keeps it on the inode (`docs/notes/` §3.23).
    mode: AtomicU32,
}

impl SysSeqnum {
    /// Linux prints the counter with a trailing newline; the width is not
    /// padded, so a reader parses the same word any value renders as.
    fn rendered() -> alloc::string::String {
        alloc::format!("{}\n", crate::uevent::seqnum())
    }
}

impl Inode for SysSeqnum {
    fn has_write_method(&self) -> bool {
        false
    }

    fn keeps_modes(&self) -> bool {
        true
    }

    fn set_mode(&self, mode: u32) {
        self.mode.store(mode & 0o7777, Ordering::Relaxed);
    }

    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            size: Self::rendered().len() as u64,
        }
    }

    fn mode(&self) -> u32 {
        self.mode.load(Ordering::Relaxed)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        let bytes = Self::rendered();
        let bytes = bytes.as_bytes();
        let start = offset.min(bytes.len() as u64) as usize;
        let end = (start + buf.len()).min(bytes.len());
        buf[..end - start].copy_from_slice(&bytes[start..end]);
        Ok(end - start)
    }
}

/// A symbolic link in the device tree.
///
/// `/sys/bus/pci/devices/<bdf>` is not a directory: it is a link to the
/// device's real home under `/sys/devices/...`. The indirection is what
/// `lspci -t` reads the topology out of - it resolves `<bdf>/..`, parses the
/// name it lands on as a device address, and draws an edge when it parses -
/// so a tree of plain directories has no edges in it to draw.
struct SysSymlink {
    ino: Ino,
    target: String,
}

impl Inode for SysSymlink {
    /// sysfs reports a mode and keeps no timestamps, and Linux answers `0` to
    /// root's `utimensat(2)` here (an ordinary user gets `EACCES` from the
    /// reported word, which `may_touch` asks) - measured, the p2.c probe.
    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::Symlink,
            size: self.target.len() as u64,
        }
    }

    fn readlink(&self) -> VfsResult<String> {
        Ok(self.target.clone())
    }
}

/// A device's `config` attribute: the configuration space itself.
///
/// Not a generated string but a *window*. Every read and write goes back to
/// the device through the same mechanism the kernel found it with, so a
/// program sees the live registers rather than a snapshot taken at boot -
/// which is the difference between `lspci -vv` describing the machine as it
/// is and describing it as it was.
///
/// Its length is the function's own `cfg_size`: 256 for a conventional
/// function, 4096 when the device answered for the extended space. It is not a
/// constant, because the space is the device's and not the mechanism's.
struct SysConfig {
    ino: Ino,
    /// The word a `chmod` leaves here, kept for the mount's life as Linux's
    /// kernfs keeps it on the inode (`docs/notes/` §3.23).
    mode: AtomicU32,
    bus: u8,
    dev: u8,
    func: u8,
    size: u64,
}

impl Inode for SysConfig {
    /// This node's word is its own: a `chmod` by the caller the word permits
    /// stores it here, for the mount's life - Linux's kernfs does the same on
    /// the inode (measured: root's `chmod 0700 /sys/kernel` answers `0` and
    /// `stat` then reports `0700`, while an ordinary user's is `EPERM`;
    /// the p.c probe).
    fn keeps_modes(&self) -> bool {
        true
    }

    fn set_mode(&self, mode: u32) {
        self.mode.store(mode & 0o7777, Ordering::Relaxed);
    }
    /// sysfs reports a mode and keeps no timestamps, and Linux answers `0` to
    /// root's `utimensat(2)` here (an ordinary user gets `EACCES` from the
    /// reported word, which `may_touch` asks) - measured, the p2.c probe.
    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            size: self.size,
        }
    }

    fn mode(&self) -> u32 {
        self.mode.load(Ordering::Relaxed)
    }

    #[cfg(all(target_os = "none", mpos_pci_config))]
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        Ok(crate::drivers::pci::config_read(
            self.bus, self.dev, self.func, self.size, offset, buf,
        ))
    }

    #[cfg(all(target_os = "none", mpos_pci_config))]
    fn write_at(&self, offset: u64, buf: &[u8]) -> VfsResult<usize> {
        Ok(crate::drivers::pci::config_write(
            self.bus, self.dev, self.func, self.size, offset, buf,
        ))
    }
}

/// A PCI device's `uevent` attribute: Linux's `pci_uevent` keys, and
/// writable.
///
/// The keys are what a device's identity is read out of without opening its
/// configuration space, and for one reader they are the *only* source:
/// busybox's `lspci` parses this file and nothing else, so a tree without it
/// lists as empty.
///
/// Writing an action re-announces the device, the same way the block devices'
/// attribute does - a listener that started after the device appeared has no
/// other way to hear about it. The event carries no device node, because a
/// PCI function has none; Linux's own event for one is the same, plus the
/// PCI_* keys this kernel's event shape has no room for.
struct SysPciEvent {
    ino: Ino,
    /// The word a `chmod` leaves here, kept for the mount's life as Linux's
    /// kernfs keeps it on the inode (`docs/notes/` §3.23).
    mode: AtomicU32,
    keys: String,
    event: Event,
}

impl Inode for SysPciEvent {
    /// This node's word is its own: a `chmod` by the caller the word permits
    /// stores it here, for the mount's life - Linux's kernfs does the same on
    /// the inode (measured: root's `chmod 0700 /sys/kernel` answers `0` and
    /// `stat` then reports `0700`, while an ordinary user's is `EPERM`;
    /// the p.c probe).
    fn keeps_modes(&self) -> bool {
        true
    }

    fn set_mode(&self, mode: u32) {
        self.mode.store(mode & 0o7777, Ordering::Relaxed);
    }
    /// sysfs reports a mode and keeps no timestamps, and Linux answers `0` to
    /// root's `utimensat(2)` here (an ordinary user gets `EACCES` from the
    /// reported word, which `may_touch` asks) - measured, the p2.c probe.
    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            size: self.keys.len() as u64,
        }
    }

    fn mode(&self) -> u32 {
        self.mode.load(Ordering::Relaxed)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        let bytes = self.keys.as_bytes();
        let start = offset.min(bytes.len() as u64) as usize;
        let end = (start + buf.len()).min(bytes.len());
        buf[..end - start].copy_from_slice(&bytes[start..end]);
        Ok(end - start)
    }

    fn write_at(&self, _offset: u64, buf: &[u8]) -> VfsResult<usize> {
        // The action, NUL or newline terminated: one of the three the kernel
        // speaks. Anything else is refused, as Linux refuses an action no
        // device has.
        let text: Vec<u8> = buf
            .iter()
            .take_while(|byte| **byte != 0 && **byte != b'\n')
            .copied()
            .collect();
        let action = match text.as_slice() {
            b"add" => "add",
            b"remove" => "remove",
            b"change" => "change",
            _ => return Err(VfsError::Invalid),
        };
        crate::uevent::publish(&Event {
            action,
            devpath: self.event.devpath.clone(),
            subsystem: self.event.subsystem,
            devname: self.event.devname.clone(),
            major: self.event.major,
            minor: self.event.minor,
            extra: self.event.extra,
        });
        Ok(buf.len())
    }
}

/// A device's `uevent` attribute: readable, and *writable*.
///
/// The write is the whole reason this file exists. Userland that started
/// after the device appeared - an initramfs, always - has no way to hear the
/// event that announced it; writing the action here makes the kernel say it
/// again, and the listener's netlink socket is the audience.
struct SysEventAttr {
    ino: Ino,
    /// The word a `chmod` leaves here, kept for the mount's life as Linux's
    /// kernfs keeps it on the inode (`docs/notes/` §3.23).
    mode: AtomicU32,
    event: Event,
}

impl Inode for SysEventAttr {
    /// This node's word is its own: a `chmod` by the caller the word permits
    /// stores it here, for the mount's life - Linux's kernfs does the same on
    /// the inode (measured: root's `chmod 0700 /sys/kernel` answers `0` and
    /// `stat` then reports `0700`, while an ordinary user's is `EPERM`;
    /// the p.c probe).
    fn keeps_modes(&self) -> bool {
        true
    }

    fn set_mode(&self, mode: u32) {
        self.mode.store(mode & 0o7777, Ordering::Relaxed);
    }
    /// sysfs reports a mode and keeps no timestamps, and Linux answers `0` to
    /// root's `utimensat(2)` here (an ordinary user gets `EACCES` from the
    /// reported word, which `may_touch` asks) - measured, the p2.c probe.
    fn set_times(&self, _atime: u64, _mtime: u64) -> VfsResult<()> {
        Ok(())
    }

    fn metadata(&self) -> Metadata {
        Metadata {
            ino: self.ino,
            kind: NodeKind::File,
            // The length is not known before the contents are, and asking is
            // the work: report zero, as Linux does for generated attributes.
            size: 0,
        }
    }

    fn mode(&self) -> u32 {
        self.mode.load(Ordering::Relaxed)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> VfsResult<usize> {
        // What Linux prints in this file - which is **not** what it broadcasts.
        // The netlink message carries `ACTION`/`DEVPATH`/`SUBSYSTEM` as its
        // prologue and the `uevent` file carries them nowhere: a real file is the
        // device number, its name under `/dev`, and the keys the device's own
        // subsystem adds. Measured on this host rather than read off a source:
        // `/sys/class/drm/card1/uevent` is four lines ending
        // `DEVTYPE=drm_minor`, a PCI function's is its six `PCI_*` keys, and an
        // input node's is `MAJOR`/`MINOR`/`DEVNAME` with no `DEVTYPE` at all - so
        // which keys a node has is the subsystem's business, and the only thing
        // this attribute decides is the shape. This file used to print the three
        // broadcast words and drop [`Event::extra`] entirely, which is the shape
        // backwards: the words were the ones Linux never puts here, and the
        // dropped ones - `DEVTYPE` among them - are what the udev rules that give
        // a card its seat and its `by-path` link match on.
        let mut content = alloc::string::String::new();
        // A `net` device's file is its name and index and nothing else (measured
        // on this host: `/sys/devices/virtual/net/<dev>/uevent` is exactly two
        // lines, `INTERFACE=` and `IFINDEX=`), where a device with a `/dev` node
        // leads with its numbers - which is why the two keys are chosen by the
        // subsystem rather than printed for all.
        if self.event.subsystem == "net" {
            content.push_str(&alloc::format!(
                "INTERFACE={}\nIFINDEX={}\n",
                self.event.devname,
                self.event.minor
            ));
            let bytes = content.as_bytes();
            let start = (offset as usize).min(bytes.len());
            let n = buf.len().min(bytes.len() - start);
            buf[..n].copy_from_slice(&bytes[start..start + n]);
            return Ok(n);
        }
        if !self.event.devname.is_empty() {
            content.push_str(&alloc::format!(
                "MAJOR={}\nMINOR={}\nDEVNAME={}\n",
                self.event.major,
                self.event.minor,
                self.event.devname,
            ));
        }
        for &(name, value) in self.event.extra {
            content.push_str(&alloc::format!("{}={}\n", name, value));
        }
        let bytes = content.as_bytes();
        let start = (offset as usize).min(bytes.len());
        let n = buf.len().min(bytes.len() - start);
        buf[..n].copy_from_slice(&bytes[start..start + n]);
        Ok(n)
    }

    fn write_at(&self, _offset: u64, buf: &[u8]) -> VfsResult<usize> {
        // What was written is the action, NUL or newline terminated: one of
        // the three the kernel speaks. Anything else is refused, as Linux
        // refuses an action no device has.
        let text: Vec<u8> = buf
            .iter()
            .take_while(|byte| **byte != 0 && **byte != b'\n')
            .copied()
            .collect();
        let action = match text.as_slice() {
            b"add" => "add",
            b"remove" => "remove",
            b"change" => "change",
            _ => return Err(VfsError::Invalid),
        };
        crate::uevent::publish(&Event {
            action,
            devpath: self.event.devpath.clone(),
            subsystem: self.event.subsystem,
            devname: self.event.devname.clone(),
            major: self.event.major,
            minor: self.event.minor,
            extra: self.event.extra,
        });
        Ok(buf.len())
    }
}

/// The filesystem itself: the device tree, built once.
pub struct SysFs {
    root: Arc<SysDir>,
}

impl SysFs {
    /// The tree for the machine as it is: the boot disk, its partitions, and
    /// every PCI function the boot found.
    pub fn new() -> Arc<SysFs> {
        SysFs::with_links(
            Numbering::of_this_machine(),
            crate::pci::devices(),
            SysFs::this_machines_links(),
        )
    }

    /// The tree for a given set of block devices, and no PCI bus. The host has
    /// no disk and no bus, and the walk a listener does is worth testing
    /// without either.
    pub fn with_devices(numbering: Numbering) -> Arc<SysFs> {
        SysFs::with(numbering, Vec::new())
    }

    /// The interfaces this machine has, as the stack knows them. The host has
    /// no stack (`crate::net` is `target_os = "none"`), and a host test wants a
    /// machine of its own making anyway, so this is empty there.
    #[cfg(target_os = "none")]
    fn this_machines_links() -> Vec<SysLink> {
        crate::net::sysfs_links()
    }

    #[cfg(not(target_os = "none"))]
    fn this_machines_links() -> Vec<SysLink> {
        Vec::new()
    }

    /// The tree with the interfaces given rather than looked up, for a host
    /// test that wants a machine of its own making (the stack does not exist
    /// on the host, so `SysFs::new` cannot ask it).
    pub fn with_links(
        numbering: Numbering,
        pci_devices: Vec<Device>,
        links: Vec<SysLink>,
    ) -> Arc<SysFs> {
        SysFs::build(numbering, pci_devices, links)
    }

    /// The tree for a given set of devices: the same walk the kernel's own
    /// tree is built by, with the devices handed in rather than looked up, so
    /// a host test can put a machine of its own choosing behind it.
    pub fn with(numbering: Numbering, pci_devices: Vec<Device>) -> Arc<SysFs> {
        SysFs::build(numbering, pci_devices, Vec::new())
    }

    fn build(numbering: Numbering, pci_devices: Vec<Device>, links: Vec<SysLink>) -> Arc<SysFs> {
        let fs = Arc::new(SysFs {
            // The tree's own root, and the one sysfs directory Linux does not
            // leave at the kind's `0755`: measured on a current host, `/sys`
            // is `0555` while every directory under it is `0755`.
            root: SysDir::own(0, 0o555),
        });

        // `/bus` and `/class` are the two places a listener walks to find the
        // devices that are already there: `/class` names them by what they
        // are, `/bus` by what they are attached to.
        let bus = fs.root.add_dir("bus", 1);
        let class = fs.root.add_dir("class", 2);
        let block = class.add_dir("block", 3);

        let mut next = 4;
        // `/sys/block`: the *whole* disks and nothing else, each a link to its
        // entry in the class directory - Linux's shape, where `/sys/block/<disk>`
        // is a link into the device tree and a partition is deliberately not
        // listed here.
        //
        // It is not a second spelling of `/sys/class/block`. A reader that wants
        // every block device walks the class directory; a reader that wants to
        // know what the machine has *storage* on walks this one, because a
        // partition is not a disk. `lsblk` builds its table from exactly that
        // distinction: it lists `/sys/block`, then looks inside each entry for
        // the partitions, which is why the partitions are real directories
        // under the disk (below) and not entries of their own.
        let block_root = fs.root.add_dir("block", next);
        next += 1;
        // `/sys/bus/usb/devices`: the USB bus, with nothing on it.
        //
        // Empty, and deliberately so. Linux registers the USB bus whether or not
        // the machine has a host controller, so a machine with no USB has an
        // empty `devices` directory rather than no directory: `lsusb` opens this
        // exact path and lists what it finds, and an empty directory is the true
        // answer - "no USB devices" - where the absent one that used to be here
        // was an error it reported and exited non-zero on. This kernel has no
        // xHCI and no driver for one, so nothing will ever appear here; the
        // directory says what is true about the tree, not what is hoped for.
        let usb = bus.add_dir("usb", next);
        next += 1;
        usb.add_dir("devices", next);
        next += 1;
        // `/sys/devices`: the tree every device really lives in - the input
        // devices under `virtual/`, the PCI functions under `pci0000:00/`.
        // Built *once*: `add_dir` names a directory in its parent, so a second
        // call with the same name is the first directory being replaced, and
        // everything it held dropped without a word.
        let devices = fs.root.add_dir("devices", next);
        next += 1;
        // `/sys/devices/system/cpu`: the CPU class, and the four lists that
        // say which CPUs the machine is running. crashpad reads `online`
        // before it can size its thread list, and without it a crash handler
        // reports "no such file" and falls back to guessing; measured on a
        // current host, all four are `0444` and their contents are a Linux
        // CPU list (`0-15` on this 16-way machine) with `offline` empty.
        //
        // The four lists are **live**, not words stored when the tree was
        // built: which processors this machine brought up is a fact the boot
        // establishes and nothing can change afterwards, so a stored word would
        // be right - but the same four files are the ones a reader consults to
        // size a thread pool, and the value they must carry is the one the
        // *scheduler* would place work on (`smp::online_mask`), not a second
        // copy of it that can drift. `SysLiveFile` is the shape for exactly
        // that: the tree stores the question, the read answers it.
        //
        // What the four mean, in Linux's terms:
        //
        //   online    the processors that are running this kernel
        //   present   the processors the machine physically has (Linux's
        //             `present` is `cpu_present_mask`, which `possible` bounds)
        //   possible  the processors that could ever be online, i.e. the
        //             firmware's list - this kernel never takes one away
        //   offline   `present - online`, which is empty here because every
        //             processor the firmware listed is started. **Empty, not
        //             absent and not `0`**: a machine with nothing offline
        //             prints a bare newline, measured on a current host.
        //
        // The three non-empty lists read `0-15` on a 16-way host and `0` on a
        // uniprocessor - the compressed form `smp::cpu_list` produces, which is
        // also what `/proc/<pid>/status`'s `Cpus_allowed_list` carries, so the
        // two doors spell one fact one way.
        let system = devices.add_dir("system", next);
        next += 1;
        let cpus = system.add_dir("cpu", next);
        next += 1;
        // The four CPU lists, as (name, renderer) pairs. The type is named
        // rather than spelled inline so clippy's `type_complexity` does not
        // have to be argued away at the site.
        let lists: [(&str, CpuListRender); 4] = [
            ("online", || {
                alloc::format!("{}\n", crate::smp::cpu_list(crate::smp::online_mask()))
            }),
            ("present", || {
                alloc::format!("{}\n", crate::smp::cpu_list(crate::smp::possible_mask()))
            }),
            ("possible", || {
                alloc::format!("{}\n", crate::smp::cpu_list(crate::smp::possible_mask()))
            }),
            ("offline", || {
                // `possible & !online`: the processors that exist but are not
                // running. Empty on every machine this kernel boots, and
                // computed rather than stored so a port that could park a
                // processor would not have to remember to edit this line.
                let offline = crate::smp::possible_mask() & !crate::smp::online_mask();
                alloc::format!("{}\n", crate::smp::cpu_list(offline))
            }),
        ];
        for (name, render) in lists {
            cpus.add(
                name,
                Arc::new(SysLiveFile {
                    ino: next,
                    mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                    render: Arc::new(render),
                }),
            );
            next += 1;
        }
        // `/sys/devices/virtual`: the home of every device in this tree that no
        // bus discovered. Created once, here, for exactly the reason the line
        // above gives - the input devices and the DRM nodes both hang under it,
        // and a second `add_dir("virtual")` would replace the first directory
        // and drop everything inside it without a word.
        let virtual_root = devices.add_dir("virtual", next);
        next += 1;
        // Every device number in this tree, with the `/sys`-relative path of
        // the device that carries it and which of `/sys/dev`'s two directories
        // it belongs in. Collected as the classes are built because `/sys/dev`
        // below is the one place they are needed together, and a second walk of
        // the tree to find them would be a second definition of the same fact.
        //
        // The path is the *device tree's*, not the class entry's, wherever the
        // device has one - Linux's driver core points `/sys/dev/char/M:m` at
        // the device itself (`../../devices/...`), and a reader that resolves
        // the link is expected to land on the device, not on another link to
        // it. libudev resolves exactly one hop, and libinput leans on the
        // answer: `evdev_device_have_same_syspath` re-derives the device from
        // its own `fstat` devnum and refuses the device unless the two
        // *strings* are equal. With a class-shaped link they are
        // `/devices/virtual/input/input0/event0` and `/class/input/event0`,
        // the check fails silently, and weston reports "failed to create input
        // device" for a keyboard that is otherwise perfectly well tagged.
        //
        // Block devices are the exception, and honestly so: they have no
        // directory under `/sys/devices` in this tree, so their class entry is
        // where they really live.
        let mut devnodes: Vec<(&'static str, String, u32, u32)> = Vec::new();
        next = build_block(
            &numbering,
            &devices,
            &block,
            &block_root,
            next,
            &mut devnodes,
        );
        #[cfg(all(target_os = "none", mpos_input_registry))]
        {
            next = build_input(&class, &virtual_root, next, &mut devnodes);
        }
        next = build_drm(
            &bus,
            &class,
            &devices,
            &virtual_root,
            pci_devices,
            next,
            &mut devnodes,
        );
        // `/sys/module`: what the kernel has loaded. This kernel has no module
        // loader - everything is in the image - so Linux's answer for a kernel
        // built without one is an empty directory, and that is what this is. It
        // is not decoration either: a device manager probes `/sys/module/<name>`
        // for a driver's parameters, and the directory being absent reads as
        // "this machine has no /sys" rather than "that module is not loaded".
        fs.root.add_dir("module", next);
        next += 1;
        // `/sys/fs`: the mount points of the filesystems that are *registered*
        // with the kernel, one directory per filesystem - Linux's shape, where
        // the directory exists whether or not anything is mounted on it, which
        // is what makes it usable as a mount point in the first place.
        //
        // `/sys/fs/cgroup` is the one this machine needs today: it is where
        // userspace mounts the cgroup2 view (our init does), and a program that
        // asks the *standard* cgroup questions stats that path. `rustup` via
        // the `sysinfo` crate does exactly that, and its absence cost the
        // acceptance three `can't determine memory limit: sysinfo failure`s and
        // the install itself (`docs/notes/` §8.0.21).
        let sys_fs = fs.root.add_dir("fs", next);
        next += 1;
        sys_fs.add_dir("cgroup", next);
        next += 1;
        next = build_net(&class, &virtual_root, links, next);
        next = build_dev_index(&fs, devnodes, next);
        // The PCI bus was built above, before the DRM class: the card hangs
        // off the function that drives it, so the function's directory has to
        // exist first. A device carries many attributes and the inode numbers
        // are handed out in one sequence, but nothing but "no two nodes share
        // a number" is a contract here.

        let _next = build_kernel(&fs, next);
        fs
    }
}

fn build_block(
    numbering: &Numbering,
    devices: &Arc<SysDir>,
    block: &Arc<SysDir>,
    block_root: &Arc<SysDir>,
    mut next: u64,
    devnodes: &mut Vec<(&'static str, String, u32, u32)>,
) -> u64 {
    let text = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    // Every directory of `/sys/devices` this loop has made, keyed by its
    // `/sys`-relative path. `add` panics on the second add of one name, and a
    // directory is made once and then shared by every device under it, so the
    // key is the path rather than the name.
    let mut made: Vec<(String, Arc<SysDir>)> = Vec::new();
    // The disk the partitions that follow belong to. `BlockEntry::of_disk`
    // contributes a disk and then its own partitions, one disk at a time,
    // and that order is the whole of what says which partition is whose -
    // there is no parent to read, and a name does not say it either, since a
    // partition is named `<disk><n>` and a disk may be called `sda1`.
    let mut disk_home: Option<(alloc::string::String, Arc<SysDir>)> = None;
    for entry in numbering.devices.iter() {
        let name = &entry.name;
        // Where this device really lives: the path its own announcement
        // names, `/sys`-relative. A driver files a disk under the bus that
        // found it (`/devices/virtio/block`), and the tree is built at
        // exactly that path - the reader that got the event opens this
        // directory by the name the event gave it, and it has to be there
        // (`/run/udev`'s record of a device begins with this read).
        let home = alloc::format!(
            "devices/{}/{name}",
            entry
                .devpath
                .trim_start_matches('/')
                .trim_start_matches("devices")
                .trim_start_matches('/')
        );
        // A whole disk makes its own home; a partition lives inside its
        // disk's home, which is where Linux puts it - a partition is a child
        // of the disk in the device tree - and where a reader that walks a
        // disk looking for its partitions finds it.
        let home = match (entry.whole, disk_home.as_ref()) {
            (false, Some((parent, _))) => alloc::format!("{parent}/{name}"),
            _ => home,
        };
        let dir = if entry.whole {
            let dir = device_dir(devices, &home, &mut made, &mut next);
            block_root.add(
                name,
                Arc::new(SysSymlink {
                    ino: next,
                    target: alloc::format!("../devices/{}", &home["devices/".len()..]),
                }),
            );
            next += 1;
            disk_home = Some((home.clone(), dir.clone()));
            dir
        } else {
            let (_disk, parent) = disk_home
                .clone()
                .expect("a partition is numbered after its own disk");
            let dir = parent.add_dir(name, next);
            next += 1;
            dir
        };
        // The class entry is a link to that one home, not a second copy of
        // the same attributes: `/sys/class/block/vda` *is* `vda`, and a
        // reader that resolves it lands on the device.
        block.add(
            name,
            Arc::new(SysSymlink {
                ino: next,
                target: alloc::format!("../../{home}"),
            }),
        );
        next += 1;
        devnodes.push(("block", home.clone(), entry.major, entry.minor));
        // `subsystem`, the link every device node carries to the class it
        // belongs to - `../../../..` is `/sys` from a home four deep.
        dir.add(
            "subsystem",
            Arc::new(SysSymlink {
                ino: next,
                target: alloc::format!(
                    "{}class/block",
                    "../".repeat(home.matches('/').count() + 1)
                ),
            }),
        );
        next += 1;
        // The numbers, as `/dev` nodes are made from them.
        dir.add(
            "dev",
            Arc::new(SysFile {
                mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                ino: next,
                content: text(alloc::format!("{}:{}\n", entry.major, entry.minor)),
            }),
        );
        next += 1;
        // What the device is worth, in 512-byte sectors - the unit sysfs
        // uses, and the one `entry.sectors` is in. A reader that wants bytes
        // multiplies; `lsblk` prints `SIZE` from this attribute and would
        // print a partition as empty without it.
        dir.add(
            "size",
            Arc::new(SysFile {
                mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                ino: next,
                content: text(alloc::format!("{}\n", entry.sectors)),
            }),
        );
        next += 1;
        // How a partition is told from a disk, and which partition it is.
        // The attribute exists on partitions only - a whole disk has no
        // `partition` file, and its *absence* is what says "disk" - and its
        // value is the partition's number in its table, which is the number
        // its own name ends with and the minor it was given.
        if !entry.whole {
            dir.add(
                "partition",
                Arc::new(SysFile {
                    mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                    ino: next,
                    content: text(alloc::format!("{}\n", entry.minor)),
                }),
            );
            next += 1;
        }
        dir.add(
            "uevent",
            Arc::new(SysEventAttr {
                mode: AtomicU32::new(SYS_RW_ATTR_MODE),
                ino: next,
                event: Event {
                    action: "add",
                    // And the announcement names that same directory: a
                    // partition is a child of its disk in the tree, so its
                    // `DEVPATH` is `.../vda/vda1` and not the disk's path
                    // with the partition's name appended (`.../vda1`) - the
                    // listener opens this path and a wrong one is a device it
                    // never records (measured: `vda1`'s and `vda2`'s homes
                    // were asked for at the wrong depth and answered ENOENT
                    // while `vda`'s was found).
                    devpath: alloc::format!("/{home}"),
                    subsystem: "block",
                    devname: name.clone(),
                    major: entry.major,
                    minor: entry.minor,
                    extra: if entry.whole {
                        &[("DEVTYPE", "disk")]
                    } else {
                        &[("DEVTYPE", "partition")]
                    },
                },
            }),
        );
        next += 1;
    }
    next
}

/// The directory a device's tree path names, made once: `/devices/virtio/block`
/// is two directories that every disk under it shares, and `add` panics on the
/// second add of one name.
fn device_dir(
    devices: &Arc<SysDir>,
    home: &str,
    made: &mut Vec<(String, Arc<SysDir>)>,
    next: &mut u64,
) -> Arc<SysDir> {
    let mut at = devices.clone();
    let mut prefix = alloc::string::String::from("devices");
    for part in home.split('/').skip(1) {
        prefix.push('/');
        prefix.push_str(part);
        if let Some((_, dir)) = made.iter().find(|(path, _)| *path == prefix) {
            at = dir.clone();
            continue;
        }
        let dir = at.add_dir(part, *next);
        *next += 1;
        made.push((prefix.clone(), dir.clone()));
        at = dir;
    }
    at
}

#[cfg(all(target_os = "none", mpos_input_registry))]
fn build_input(
    class: &Arc<SysDir>,
    virtual_root: &Arc<SysDir>,
    mut next: u64,
    devnodes: &mut Vec<(&'static str, String, u32, u32)>,
) -> u64 {
    // `/class/input`: the evdev nodes, and - under `/sys/devices` - the
    // input devices they belong to. This is how udev and `libinput`
    // enumerate the keyboard and the pointer without scanning `/dev` by
    // hand, and the shape is Linux's rather than a convenient one:
    //
    //   /sys/devices/virtual/input/inputN/           the input device
    //       capabilities/ev, capabilities/key, ...   what it can report
    //       eventN/                                  the node it reports through
    //   /sys/class/input/inputN -> that directory
    //   /sys/class/input/eventN -> .../inputN/eventN
    //
    // The indirection is load-bearing. udev's `input_id` builtin decides a
    // device *is* an input device by walking up from the node to the first
    // parent carrying a `capabilities/ev` attribute, and libudev learns a
    // device's subsystem from the `subsystem` link beside it - so a flat
    // `/sys/class/input/eventN` directory is a node with no parent, no
    // subsystem and no capability: a keyboard that nothing will ever
    // classify as one.
    #[cfg(target_os = "none")]
    {
        use crate::drivers::virtio::input::{CAPABILITY_BYTES, CAPABILITY_TYPES};

        let input = class.add_dir("input", next);
        next += 1;
        let input_root = virtual_root.add_dir("input", next);
        next += 1;

        // The subsystem links point back at the class directory they hang
        // under, which is what makes libudev call these devices "input".
        let to_class = |depth: usize| alloc::format!("{}class/input", "../".repeat(depth));
        let text = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };

        for (index, node) in crate::drivers::virtio::input::nodes().iter().enumerate() {
            let name = alloc::format!("event{index}");
            let device_name = alloc::format!("input{index}");
            let major = crate::drivers::virtio::input::INPUT_MAJOR;
            let minor = crate::drivers::virtio::input::input_minor(index);

            // The input device: everything that describes *what* it is.
            let device = input_root.add_dir(&device_name, next);
            next += 1;
            device.add(
                "subsystem",
                Arc::new(SysSymlink {
                    ino: next,
                    target: to_class(4),
                }),
            );
            next += 1;
            device.add(
                "name",
                Arc::new(SysFile {
                    mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                    ino: next,
                    content: text(alloc::format!("{}\n", node.name())),
                }),
            );
            next += 1;
            // Where the device sits. The rule that groups a device with
            // its siblings matches on this being present at all.
            device.add(
                "phys",
                Arc::new(SysFile {
                    mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                    ino: next,
                    content: text(alloc::format!("virtio{index}/input{index}\n")),
                }),
            );
            next += 1;
            device.add(
                "properties",
                Arc::new(SysFile {
                    mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                    ino: next,
                    content: text(alloc::format!("{}\n", bitmap_attr(node.prop_bits(), 32))),
                }),
            );
            next += 1;

            // Every path under `/sys/devices` needs a `uevent` file, and
            // this one is not decoration either: `udev_device_new_from_syspath`
            // stats `<path>/uevent` for anything under `/devices/` and gives
            // up when it is not there. Without it the input device is not a
            // device at all to udev - so the walk from an `eventN` node up
            // to the thing that reports through it finds nothing, and the
            // node is never tagged as input.
            device.add(
                "uevent",
                Arc::new(SysEventAttr {
                    mode: AtomicU32::new(SYS_RW_ATTR_MODE),
                    ino: next,
                    event: Event {
                        action: "add",
                        devpath: alloc::format!("/devices/virtual/input/{}", device_name),
                        subsystem: "input",
                        // No node of its own: the events are what the
                        // device reports through, and they are the nodes.
                        devname: String::new(),
                        major: 0,
                        minor: 0,
                        extra: &[],
                    },
                }),
            );
            next += 1;

            let id = node.id();
            let ids = device.add_dir("id", next);
            next += 1;
            for (attr, value) in [
                ("bustype", id[0]),
                ("vendor", id[1]),
                ("product", id[2]),
                ("version", id[3]),
            ] {
                ids.add(
                    attr,
                    Arc::new(SysFile {
                        mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                        ino: next,
                        content: text(alloc::format!("{:04x}\n", value)),
                    }),
                );
                next += 1;
            }

            let capabilities = device.add_dir("capabilities", next);
            next += 1;
            let mut scratch = [0u8; CAPABILITY_BYTES];
            for (attr, evtype, declared) in CAPABILITY_TYPES {
                let len = node.eviocgbit(*evtype, &mut scratch);
                capabilities.add(
                    attr,
                    Arc::new(SysFile {
                        mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                        ino: next,
                        content: text(alloc::format!(
                            "{}\n",
                            bitmap_attr(&scratch[..len], *declared)
                        )),
                    }),
                );
                next += 1;
            }

            // The node itself, a child of the device it reports for.
            let event = device.add_dir(&name, next);
            next += 1;
            // `device`: the link to the parent that every class device's
            // directory carries, and the one `udev`'s `input_id` builtin
            // follows to reach the `capabilities/*` that say *what* this
            // node is. Without it the node classifies as nothing, so no
            // `ID_INPUT_KEYBOARD` tag is set, `libinput` walks past every
            // keyboard on the machine, and weston comes up saying "no input
            // devices found" - a compositor with a screen and no keys.
            event.add(
                "device",
                Arc::new(SysSymlink {
                    ino: next,
                    target: alloc::string::String::from(".."),
                }),
            );
            next += 1;
            event.add(
                "subsystem",
                Arc::new(SysSymlink {
                    ino: next,
                    target: to_class(5),
                }),
            );
            next += 1;
            event.add(
                "name",
                Arc::new(SysFile {
                    mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                    ino: next,
                    content: text(alloc::format!("{}\n", node.name())),
                }),
            );
            next += 1;
            event.add(
                "dev",
                Arc::new(SysFile {
                    mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                    ino: next,
                    content: text(alloc::format!("{}:{}\n", major, minor)),
                }),
            );
            next += 1;
            event.add(
                "uevent",
                Arc::new(SysEventAttr {
                    mode: AtomicU32::new(SYS_RW_ATTR_MODE),
                    ino: next,
                    event: Event {
                        action: "add",
                        // The node's own path, as Linux spells it: the
                        // event is a child of the device, so a listener
                        // that walks up from it finds the device.
                        devpath: alloc::format!("/devices/virtual/input/{}/{}", device_name, name),
                        subsystem: "input",
                        devname: alloc::format!("input/{}", name),
                        major,
                        minor,
                        extra: &[],
                    },
                }),
            );
            next += 1;

            // The class entries, as links into the device tree above.
            input.add(
                &device_name,
                Arc::new(SysSymlink {
                    ino: next,
                    target: alloc::format!("../../devices/virtual/input/{}", device_name),
                }),
            );
            next += 1;
            input.add(
                &name,
                Arc::new(SysSymlink {
                    ino: next,
                    target: alloc::format!("../../devices/virtual/input/{}/{}", device_name, name),
                }),
            );
            next += 1;

            devnodes.push((
                "input",
                alloc::format!("devices/virtual/input/{}/{}", device_name, name),
                major,
                minor,
            ));
        }
    }
    next
}

/// One word of an interface as the running stack answers it, or `None` where
/// there is no stack (the host), so a tree built by a test answers what the test
/// put in it.
#[cfg(target_os = "none")]
fn live_word(index: u32, which: u8) -> Option<u64> {
    crate::net::sysfs_word(index, which)
}

#[cfg(not(target_os = "none"))]
fn live_word(_index: u32, _which: u8) -> Option<u64> {
    None
}

/// One interface, as the words `/sys/class/net/<name>` answers.
///
/// The stack fills this in (`crate::net::sysfs_links`) and the tree renders it,
/// so the tree holds no second copy of an interface's numbers: a `mtu` that
/// `SIOCSIFMTU` changed is read from the stack on every open rather than stored
/// here at boot (`docs/notes/` §7.9o).
pub struct SysLink {
    pub name: String,
    pub index: u32,
    pub mtu: u32,
    pub address: [u8; 6],
    /// `ARPHRD_*`: 772 is the loopback and 1 the ethernet, Linux's own words.
    pub arp_type: u32,
    /// `IFF_*` as the attribute prints them, lowercase hex with `0x`.
    pub flags: u16,
    pub up: bool,
}

/// `/sys/class/net`: the interfaces this machine has, each a link to its home
/// under the device tree, and the home a directory whose words are the stack's.
///
/// Measured against Linux (host 7.2.11, `udevadm info -q all -p
/// /sys/devices/virtual/net/<dev>` on a dummy link created and removed to read
/// the record): a link declared on a `net` device announces `DEVPATH` only to
/// the device's own directory (`/devices/virtual/net/mposd3`), its `uevent`
/// file holds `INTERFACE=` and `IFINDEX=` and nothing else, and the netlink
/// message is `ACTION`/`DEVPATH`/`SUBSYSTEM=net` plus those two keys. A second
/// `add` at one path is a rename's `move`. The class entry is a link into that
/// home (`../../devices/virtual/net/<dev>`), which is why a reader resolving
/// `/sys/class/net/lo` lands on the device. Linux has **no** `dev` node under a
/// net device, so none is made here.
///
/// This tree had no `class/net` at all, and a desktop boot's refusal table said
/// so: `udevadm` (pid 20) asked for `/sys/class/net/lo` and `/sys/class/net/eth0`
/// and got `ENOENT` (the info-boot.log probe). A device manager walks this
/// class, so an absent one is a machine whose every client is told there is no
/// network device, whatever `ip link` answers.
fn build_net(
    class: &Arc<SysDir>,
    virtual_root: &Arc<SysDir>,
    links: Vec<SysLink>,
    mut next: u64,
) -> u64 {
    let net = class.add_dir("net", next);
    next += 1;
    let virtual_net = virtual_root.add_dir("net", next);
    next += 1;
    for link in links {
        let name: &'static str = Box::leak(link.name.clone().into_boxed_str());
        let dir = virtual_net.add_dir(name, next);
        next += 1;
        net.add(
            name,
            Arc::new(SysSymlink {
                ino: next,
                target: alloc::format!("../../devices/virtual/net/{name}"),
            }),
        );
        next += 1;
        let index = link.index;
        let mtu_stored = link.mtu;
        let address = link.address;
        let arp_type = link.arp_type;
        let up_stored = link.up;
        let flags_stored = link.flags;
        // A `type` alias here would hide the `Mutex<RefCell<..>>` this tree's shared
        // state is *always* spelled with (AGENTS.md §3, "Never `spin::Mutex`"), which
        // is the one thing a reader of a `static` must not have to go and look up.
        #[allow(clippy::type_complexity)]
        let rendered: Vec<(&'static str, u32, Arc<dyn Fn() -> String + Send + Sync>)> = alloc::vec![
            (
                "ifindex",
                SYS_RO_ATTR_MODE,
                Arc::new(move || alloc::format!("{index}\n")),
            ),
            (
                "mtu",
                SYS_RW_ATTR_MODE,
                Arc::new(move || {
                    let mtu = live_word(index, 0)
                        .map(|word| word as u32)
                        .unwrap_or(mtu_stored);
                    alloc::format!("{mtu}\n")
                }),
            ),
            (
                "address",
                SYS_RO_ATTR_MODE,
                Arc::new(move || {
                    alloc::format!(
                        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\n",
                        address[0],
                        address[1],
                        address[2],
                        address[3],
                        address[4],
                        address[5]
                    )
                }),
            ),
            (
                "flags",
                SYS_RO_ATTR_MODE,
                Arc::new(move || {
                    let flags = live_word(index, 1)
                        .map(|word| word as u16)
                        .unwrap_or(flags_stored);
                    alloc::format!("0x{flags:x}\n")
                }),
            ),
            (
                "type",
                SYS_RO_ATTR_MODE,
                Arc::new(move || alloc::format!("{arp_type}\n")),
            ),
            (
                "operstate",
                SYS_RO_ATTR_MODE,
                Arc::new(move || {
                    let flags = live_word(index, 1)
                        .map(|word| word as u16)
                        .unwrap_or(flags_stored);
                    let up = if live_word(index, 1).is_some() {
                        flags & 1 != 0
                    } else {
                        up_stored
                    };
                    alloc::format!("{}\n", if up { "up" } else { "down" })
                }),
            ),
        ];
        for (attr, mode, render) in rendered {
            dir.add(
                attr,
                Arc::new(SysLiveFile {
                    ino: next,
                    mode: AtomicU32::new(mode),
                    render,
                }),
            );
            next += 1;
        }
        dir.add(
            "uevent",
            Arc::new(SysEventAttr {
                mode: AtomicU32::new(SYS_RW_ATTR_MODE),
                ino: next,
                event: Event {
                    action: "add",
                    devpath: alloc::format!("/devices/virtual/net/{name}"),
                    subsystem: "net",
                    // The uevent file renders `INTERFACE`/`IFINDEX` from these
                    // two, which is the pair Linux's own file carries.
                    devname: link.name.clone(),
                    major: 0,
                    minor: index,
                    extra: &[],
                },
            }),
        );
        next += 1;
        dir.add(
            "subsystem",
            Arc::new(SysSymlink {
                ino: next,
                target: String::from("../../../class/net"),
            }),
        );
        next += 1;
    }
    next
}

fn build_drm(
    bus: &Arc<SysDir>,
    class: &Arc<SysDir>,
    devices: &Arc<SysDir>,
    virtual_root: &Arc<SysDir>,
    pci_devices: Vec<Device>,
    mut next: u64,
    devnodes: &mut Vec<(&'static str, String, u32, u32)>,
) -> u64 {
    // `/class/drm`: the KMS card and its render node, announced the way
    // the DRM class spells them - `card0` with the `dev` number
    // 226:0 and a `DEVNAME` under `dri/`. This is how weston's DRM
    // backend finds a device at all: it enumerates the `drm` subsystem
    // through libudev, matching the sysname against `card[0-9]*`, and
    // opens what answers as its primary GPU. A tree without this class
    // is a machine with no display, however good /dev/dri is; eudev
    // reads exactly the two attributes below.
    //
    // The GPU the two nodes belong to is built beside them, because in
    // Linux a DRM node is a child of the device it drives rather than a
    // device of its own. A reader holding nothing but an open card
    // descriptor reaches that parent in two hops out of the node -
    // `device`, then the parent's `drm/`, whose entries are the node
    // *names* of one GPU - and it is an identity check, not a
    // convenience: the Rust `drm` crate's `is_device_drm` is a `stat` of
    // `/sys/dev/char/226:N/device/drm`, and its `dev_path` then matches
    // the entries below by prefix (`card`, `renderD`) to find the sibling
    // node. Without the directory, a card whose `/dev` node and `st_rdev`
    // are both correct is refused as "the provided file descriptor does
    // not refer to a DRM node" - which is where niri died, before it had
    // drawn anything, with libdrm's different test (`fstat` plus a look
    // for `/dev/dri/card*`) happily passing.
    //
    // Nothing here asks the hardware, so this is not gated on
    // `target_os`: a tree the host cannot build is a tree nothing pins,
    // and the chain above is exactly the kind of shape that rots.
    {
        // The PCI bus, and the devices on it. Built here rather than with
        // the rest of the classes below, because the DRM nodes hang off
        // the function that drives them and its directory has to exist
        // first.
        let pci = bus.add_dir("pci", next);
        next += 1;
        let (after_pci, display) = build_pci(&pci, devices, pci_devices, next);
        next = after_pci;

        let drm = class.add_dir("drm", next);
        next += 1;
        // Where the card's parent lives. In Linux a DRM node is a child of
        // the device that drives it, and the caller that matters asks that
        // parent three questions: `vendor`, `device`, and - resolved, not
        // read - `subsystem`, which is how it learns *which bus* it is
        // looking at before it parses anything else. Measured on a working
        // card and recorded in `NOTES.md` §7.4: libdrm's device parse reads
        // exactly those three, then the parent's `drm/` listing and its
        // `uevent`. A card hung from `/sys/devices/virtual/virtio-gpu` - a
        // directory with no attributes at all - answers none of them,
        // which is why a machine with 3D behind the card still reported a
        // software renderer and no renderer at all when GBM asked.
        //
        // A machine whose bus has no display function keeps the older
        // shape: there is no parent to name, and inventing one would be a
        // claim about a bus nothing found.
        //
        // The climb is three levels - `card0` to `drm`, to `virtual`, to
        // `devices` - and the function's own path is relative to
        // `/sys/devices`, which is the name a `PCI_SLOT_NAME` carries.
        let (gpu, path) = match display {
            Some((dir, path)) => (dir, path),
            None => {
                let dir = virtual_root.add_dir("virtio-gpu", next);
                next += 1;
                (dir, String::from("virtual/virtio-gpu"))
            }
        };
        // The node is a *child* of the device that drives it, which is how
        // Linux's driver core registers one, so `device` climbs one level.
        let parent = String::from("../..");
        // `/sys/devices/<path>/drm/`: the same two levels for a bus that
        // named a function and for the `virtual/virtio-gpu` stand-in a
        // machine with no display function gets.
        let subsystem_up = path.matches('/').count() + 3;
        let gpu_drm = gpu.add_dir("drm", next);
        next += 1;
        for (name, minor, devnode) in [
            ("card0", 0u32, "dri/card0"),
            ("renderD128", 128, "dri/renderD128"),
        ] {
            // The device itself under its *function*, and the class entry as
            // a link to it - the shape Linux's driver core produces, and the
            // shape `udev` needs: a uevent names its device by
            // `/sys/<DEVPATH>`, and libudev's parent walk follows the
            // **devpath**, not a `device` link. A node parked under
            // `/sys/devices/virtual/drm` therefore read as a virtual device
            // with no bus behind it, which is what made Mesa's loader give up
            // on the card and pick `swrast` (`docs/notes/` §7.4).
            let dir = gpu_drm.add_dir(name, next);
            next += 1;
            devnodes.push((
                "drm",
                alloc::format!("devices/{}/drm/{}", path, name),
                226,
                minor,
            ));
            // DRM's major, fixed as a convention since XFree86; the
            // minors are the card index and 128 + index.
            let numbers = alloc::format!("226:{}\n", minor);
            let numbers: &'static str = Box::leak(numbers.into_boxed_str());
            dir.add(
                "dev",
                Arc::new(SysFile {
                    mode: AtomicU32::new(SYS_RO_ATTR_MODE),
                    ino: next,
                    content: numbers,
                }),
            );
            next += 1;
            dir.add(
                "uevent",
                Arc::new(SysEventAttr {
                    mode: AtomicU32::new(SYS_RW_ATTR_MODE),
                    ino: next,
                    event: Event {
                        action: "add",
                        devpath: alloc::format!("/devices/{}/drm/{}", path, name),
                        subsystem: "drm",
                        devname: String::from(devnode),
                        major: 226,
                        minor,
                        // `DEVTYPE=drm_minor`, which every DRM *node* carries and
                        // a connector does not (measured: `card1`, `renderD128`
                        // and every connector on this host, each with the value
                        // its kind has). It is not decoration either - the udev
                        // rules that hand a card its seat and its `by-path` link
                        // match on the subsystem *and* this word, so a node
                        // without it is a card nothing assigns to a seat. That is
                        // the shape §7.4's chain of measurements was walking
                        // towards: libdrm could not describe the card, and what
                        // udev was told about it is the layer underneath.
                        extra: &[("DEVTYPE", "drm_minor")],
                    },
                }),
            );
            next += 1;
            dir.add(
                "subsystem",
                Arc::new(SysSymlink {
                    ino: next,
                    target: alloc::format!("{}class/drm", "../".repeat(subsystem_up)),
                }),
            );
            next += 1;
            // The GPU this node belongs to. The parent is the same
            // directory for both nodes - one card carries both names - so
            // the link is what makes them siblings rather than two trees
            // that agree by hand.
            dir.add(
                "device",
                Arc::new(SysSymlink {
                    ino: next,
                    target: parent.clone(),
                }),
            );
            next += 1;
            // The class entry: `/sys/class/drm/card0` is a link to the node
            // under its function, which is the shape every reader of
            // `/sys/class/...` expects.
            drm.add(
                name,
                Arc::new(SysSymlink {
                    ino: next,
                    target: alloc::format!("../../devices/{}/drm/{}", path, name),
                }),
            );
            next += 1;
        }
    }
    next
}

fn build_dev_index(
    fs: &Arc<SysFs>,
    devnodes: Vec<(&'static str, String, u32, u32)>,
    mut next: u64,
) -> u64 {
    // `/sys/dev/char` and `/sys/dev/block`: the reverse index from a device
    // *number* to the device that carries it. Linux keeps it because a
    // number is all some callers ever have - `udevadm info
    // --device-id-of-file=/`, which the udev cold-plug runs to learn what
    // the root filesystem is mounted from, resolves through
    // `/sys/dev/block`, and libdrm turns a card's file descriptor into a
    // device the same way. A tree without it is a tree in which a device
    // node cannot be identified at all.
    //
    let dev = fs.root.add_dir("dev", next);
    next += 1;
    let chars = dev.add_dir("char", next);
    next += 1;
    let blocks = dev.add_dir("block", next);
    next += 1;
    for (class_name, where_it_lives, major, minor) in devnodes {
        let numbers = alloc::format!("{}:{}", major, minor);
        let target = alloc::format!("../../{}", where_it_lives);
        let dir = if class_name == "block" {
            &blocks
        } else {
            &chars
        };
        dir.add(&numbers, Arc::new(SysSymlink { ino: next, target }));
        next += 1;
    }
    next
}

fn build_kernel(fs: &Arc<SysFs>, mut next: u64) -> u64 {
    let kernel = fs.root.add_dir("kernel", next);
    next += 1;
    kernel.add(
        "ostype",
        Arc::new(SysFile {
            mode: AtomicU32::new(SYS_RO_ATTR_MODE),
            ino: next,
            content: env!("CARGO_PKG_NAME"),
        }),
    );
    next += 1;
    // The counter udev's `settle` compares against its own before declaring the
    // kernel's event queue drained; without it the call errors and the wait is
    // its full timeout (`docs/notes/` §7.9c).
    kernel.add(
        "uevent_seqnum",
        Arc::new(SysSeqnum {
            ino: next,
            mode: AtomicU32::new(SYS_RO_ATTR_MODE),
        }),
    );
    next
}

/// One capability bitmap, printed the way `/sys` prints a kernel bitmap:
/// `unsigned long` words, most significant first, space-separated, in hex.
///
/// The format is the kernel's `%*pb`, and `udev` parses exactly it (`strrchr`
/// on spaces, `strtoul(..., 16)` per word, filling a `unsigned long` array).
/// So the words have to be 64 bits wide and the *high* word has to come first:
/// `input_id` reads `test_bit(EV_ABS, ...)` and `test_bit(ABS_X, ...)` out of
/// these words, and a bitmap printed the other way round classifies a pointer
/// as something else entirely.
///
/// The declared bit count is the *type's*, not the device's - `EV_KEY` covers
/// `KEY_MAX` whatever a keyboard implements - and it is what decides how many
/// words are printed.
fn bitmap_attr(bits: &[u8], declared: usize) -> String {
    let mut out = String::new();
    for word in (0..declared.div_ceil(64)).rev() {
        if !out.is_empty() {
            out.push(' ');
        }
        let mut value = 0u64;
        for byte in 0..8 {
            let at = word * 8 + byte;
            if at < bits.len() {
                value |= (bits[at] as u64) << (byte * 8);
            }
        }
        out.push_str(&alloc::format!("{:x}", value));
    }
    out
}

/// Build `/sys/bus/pci` and the devices under `/sys/devices`, and return the
/// next free inode number.
///
/// The layout is Linux's, and its shape is not arbitrary. `/sys/bus/pci` is an
/// index of links; `/sys/devices/pci0000:00/...` is the tree they point into,
/// with a bridge's children underneath the bridge. Both halves have to agree
/// about where a device really lives, because the reader that cares - the one
/// drawing `lspci -t` - gets a device's parent by resolving the link and
/// reading the name it lands on.
fn build_pci(
    pci_dir: &Arc<SysDir>,
    devices_root: &Arc<SysDir>,
    pci: Vec<Device>,
    mut next: Ino,
) -> (Ino, Option<(Arc<SysDir>, String)>) {
    let root_bus = devices_root.add_dir("pci0000:00", next);
    next += 1;
    let links = pci_dir.add_dir("devices", next);
    next += 1;
    let drivers = pci_dir.add_dir("drivers", next);
    next += 1;
    // The root bus's own `uevent`: Linux's empty per-kobject file, measured on
    // this host (`/sys/devices/pci0000:00/uevent`, 0644, zero bytes). A listener
    // that opens it is asking whether the bus can announce; in this tree it
    // cannot, and an empty file says so where a missing one says "no bus".
    root_bus.add(
        "uevent",
        Arc::new(SysEmptyEvent {
            ino: next,
            mode: AtomicU32::new(SYS_RW_ATTR_MODE),
        }),
    );
    next += 1;

    // The display function, if the machine has one, and the path it lives at.
    // The DRM class is built from this: a DRM node hangs off the device that
    // drives it, so the node's `device` link has to name this directory, and
    // the tree is walked once rather than searched a second time.
    let mut display: Option<(Arc<SysDir>, String)> = None;

    // Which directory holds the devices of each bus, and where that directory
    // sits under `/sys/devices`. Bus 0 is the root bus's own; any other bus is
    // reached through a bridge, and the enumeration walks buses in order, so a
    // device's bridge has always been placed by the time the device is. A bus
    // whose bridge is somehow missing falls back to the root rather than
    // vanishing.
    let mut buses: Vec<(u8, Arc<SysDir>, String)> =
        alloc::vec![(0u8, root_bus.clone(), String::from("pci0000:00"))];

    for device in &pci {
        let (parent, prefix) = buses
            .iter()
            .find(|(bus, _, _)| *bus == device.bus)
            .map(|(_, dir, path)| (dir.clone(), path.clone()))
            .unwrap_or_else(|| (root_bus.clone(), String::from("pci0000:00")));
        let name = device.sysname();
        let path = alloc::format!("{}/{}", prefix, name);
        let dir = parent.add_dir(&name, next);
        next += 1;

        // The link that makes the device reachable by address, which is where
        // every reader looks for it. Relative, as Linux's is, and the same
        // three levels up however deep the device sits: the target is a path
        // *inside* `/sys/devices`, not a count of bridges.
        links.add(
            &name,
            Arc::new(SysSymlink {
                ino: next,
                target: alloc::format!("../../../devices/{}", path),
            }),
        );
        next += 1;

        next = add_pci_attributes(&dir, &drivers, device, &path, next);

        // The DRM card hangs off the function the card's own driver declared,
        // not off a class-code guess. Measured on the first GL boot: q35 puts
        // the firmware's own VGA beside the `virtio-gpu` this machine was
        // given - class `0x03` both - and choosing by class alone hung the card
        // off the VGA, which Mesa read as `pci id for fd 3: 1234:1111, driver
        // (null)`: a display adapter with no driver, where the card it was
        // holding is a virtio-gpu (`1af4:1050`).
        //
        // So the fact is carried, not inferred: the virtio-gpu driver marks its
        // own function in `pci` - `crate::pci::mark_drm_card`, landed as
        // `NOTES.md` §7.4 - and this builder reads that. The driver reaches
        // `pci` and `vfs` reads `pci`, so neither reaches into the other: the
        // honest shape an earlier version of this comment named as the part
        // still to do.
        if device.drm_card && display.is_none() {
            display = Some((dir.clone(), path.clone()));
        }

        if let Some(secondary) = device.bridge {
            buses.push((secondary, dir, path));
        }
    }
    (next, display)
}

/// Hang one device's attributes in its own directory, and return the next free
/// inode number.
///
/// Which attributes exist is a decision, not a copy: Linux has many more
/// (`numa_node`, `iommu_group`, `label`, `msi_irqs`, the per-BAR `resourceN`
/// files) and every one of them is optional to a reader - pciutils opens each
/// and carries on when it is not there. What is here is what can be answered
/// honestly: identity, resources, the live configuration space, and the
/// event.
fn add_pci_attributes(
    dir: &Arc<SysDir>,
    drivers: &Arc<SysDir>,
    device: &Device,
    path: &str,
    mut next: Ino,
) -> Ino {
    let attributes = [
        ("vendor", device.vendor_attr()),
        ("device", device.device_attr()),
        ("subsystem_vendor", device.subsystem_vendor_attr()),
        ("subsystem_device", device.subsystem_device_attr()),
        ("revision", device.revision_attr()),
        ("class", device.class_attr()),
        ("irq", device.irq_attr()),
        ("modalias", device.modalias_attr()),
        ("resource", device.resource_attr()),
        // `enable` is the driver's reference count in Linux, and this kernel
        // has no such count: a device is on because the firmware turned it on,
        // and nothing here ever turns one off. A read-only zero says that. A
        // writable one would claim a power management this kernel does not
        // have, and a tool that wrote it would believe it.
        ("enable", String::from("0\n")),
        ("power_state", String::from("D0\n")),
    ];
    for (name, content) in attributes {
        let content: &'static str = Box::leak(content.into_boxed_str());
        dir.add(
            name,
            Arc::new(SysFile {
                ino: next,
                content,
                mode: AtomicU32::new(SYS_RO_ATTR_MODE),
            }),
        );
        next += 1;
    }

    dir.add(
        "config",
        Arc::new(SysConfig {
            mode: AtomicU32::new(SYS_RW_ATTR_MODE),
            ino: next,
            bus: device.bus,
            dev: device.dev,
            func: device.func,
            size: device.cfg_size,
        }),
    );
    next += 1;

    dir.add(
        "uevent",
        Arc::new(SysPciEvent {
            mode: AtomicU32::new(SYS_RW_ATTR_MODE),
            ino: next,
            keys: device.uevent_attr(),
            event: Event {
                action: "add",
                devpath: alloc::format!("/devices/{}", path),
                subsystem: "pci",
                devname: String::new(),
                major: 0,
                minor: 0,
                extra: &[],
            },
        }),
    );
    next += 1;

    // How far up a relative link has to climb to reach `/sys`: one level for
    // every name in the device's path, plus `devices` and `sys`. Both links
    // below are relative to the device's own directory, so how deep the device
    // sits decides it - one more level for each bridge between it and the root
    // bus.
    let up = path.matches('/').count() + 2;

    // `subsystem` - which bus the device is on. This is not advice for a
    // reader: libdrm resolves this link to learn which bus it is looking at
    // *before* it parses the bus-specific attributes, and gives up when it is
    // missing. Measured on a working card (`NOTES.md` §7.4): it answers
    // `../../../../bus/pci`, and a DRM node whose parent has no such link is a
    // device no caller can classify.
    dir.add(
        "subsystem",
        Arc::new(SysSymlink {
            ino: next,
            target: alloc::format!("{}bus/pci", "../".repeat(up)),
        }),
    );
    next += 1;

    // `driver` - the link `lspci -k` follows to name the driver in use. The
    // directory it points at has to exist, because `realpath` resolves it - a
    // link to nothing names nothing.
    if let Some(driver) = device.driver {
        if drivers.lookup(driver).is_err() {
            drivers.add_dir(driver, next);
            next += 1;
        }
        dir.add(
            "driver",
            Arc::new(SysSymlink {
                ino: next,
                target: alloc::format!("{}bus/pci/drivers/{}", "../".repeat(up), driver),
            }),
        );
        next += 1;
    }
    next
}

impl FileSystem for SysFs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn name(&self) -> &'static str {
        "sysfs"
    }
}

// The fixtures build whole machine-shaped trees per test; under Miri that is
// minutes of string and tree walks, so the host suite keeps these and Miri
// covers the shared filesystem code through the other writers.
#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use crate::uevent::BlockEntry;

    fn fs() -> Arc<SysFs> {
        // A machine with a disk, since the host has none: the same shape the
        // kernel sees, so the tree and its attributes are exercised here.
        SysFs::with_devices(Numbering {
            devices: alloc::vec![
                BlockEntry {
                    name: String::from("vda"),
                    major: 254,
                    minor: 0,
                    whole: true,
                    devpath: "/devices/virtio/block",
                    sectors: 20 * 1024 * 1024,
                },
                BlockEntry {
                    name: String::from("vda1"),
                    major: 254,
                    minor: 1,
                    whole: false,
                    devpath: "/devices/virtio/block",
                    sectors: 1024,
                },
                BlockEntry {
                    name: String::from("vda2"),
                    major: 254,
                    minor: 2,
                    whole: false,
                    devpath: "/devices/virtio/block",
                    sectors: 20 * 1024 * 1024 - 1024,
                },
            ],
        })
    }

    fn block_dir(fs: &Arc<SysFs>) -> Arc<dyn Inode> {
        fs.root().lookup("class").unwrap().lookup("block").unwrap()
    }

    /// The word is the node's to keep: a `chmod` by the caller the word permits
    /// writes it here and the next reader sees it (`docs/notes/` §3.23).
    #[test]
    fn a_sysfs_word_is_stored_where_a_chmod_writes_it() {
        let fs = fs();
        let dir = fs.root().lookup("class").unwrap();
        assert_eq!(dir.mode(), 0o755);
        dir.set_mode(0o700);
        assert_eq!(dir.mode(), 0o700);
        let dev = resolve(&fs, "/sys/class/block/vda").lookup("dev").unwrap();
        assert_eq!(dev.mode(), SYS_RO_ATTR_MODE);
        dev.set_mode(0o600);
        assert_eq!(dev.mode(), 0o600);
        // A word with bits above the triads is the triads: Linux's `chmod`
        // masks the file-type bits out rather than storing them.
        dev.set_mode(0o10_0644);
        assert_eq!(dev.mode(), 0o644);
    }

    #[test]
    fn a_sysfs_node_reports_its_own_mode_rather_than_the_trees_kind_default() {
        // Measured on a current host (`docs/notes/probes/probe_proc_node_modes.c`):
        // `/sys` is `0555` while every directory under it is `0755`, a
        // read-only attribute is `0444`, and the two attributes that can be
        // written - a device's `uevent` and a function's `config` - are `0644`.
        let fs = fs();
        assert_eq!(fs.root().mode(), 0o555, "the tree's own root");
        // A directory under it reports its own word: `0755`. It used to answer
        // `0` and leave the rendering to the stat door, but `mode()` is the
        // word a permission check reads, and a `0` there is the `0000` a
        // `chmod` could never have set.
        assert_eq!(fs.root().lookup("class").unwrap().mode(), 0o755);
        let disk = resolve(&fs, "/sys/class/block/vda");
        assert_eq!(disk.lookup("dev").unwrap().mode(), SYS_RO_ATTR_MODE);
        assert_eq!(disk.lookup("size").unwrap().mode(), SYS_RO_ATTR_MODE);
        assert_eq!(disk.lookup("uevent").unwrap().mode(), SYS_RW_ATTR_MODE);
        // A partition's entry carries the same three, reached through its own
        // directory under the disk.
        let partition = resolve(&fs, "/sys/class/block/vda1");
        assert_eq!(
            partition.lookup("partition").unwrap().mode(),
            SYS_RO_ATTR_MODE
        );
    }

    #[test]
    fn the_tree_is_walkable_the_way_a_listener_walks_it() {
        // /class, then /class/block, then a device, then its attributes -
        // which is `trigger_path("/class", NULL, 2)` in nlplug-findfs.
        //
        // The device is reached by *path*, and that is the part worth stating:
        // a disk's class entry is a directory while a partition's is a link to
        // the directory inside its disk (Linux's shape, and see
        // `a_partition_is_a_directory_under_its_disk_and_a_link_beside_it`), so
        // a walk that went straight through the listing would have to resolve
        // the link itself. Everything that reads this tree - udev, libmount,
        // `lsblk` - resolves it, which is what this asserts.
        let fs = fs();
        let block = block_dir(&fs);
        let mut seen = 0;
        for (name, kind) in block.read_dir().expect("a listing") {
            assert!(
                matches!(kind, NodeKind::Dir | NodeKind::Symlink),
                "{name} is a device entry, not a {kind:?}"
            );
            let device = resolve(&fs, &alloc::format!("/sys/class/block/{name}"));
            device.lookup("dev").expect("dev");
            device.lookup("uevent").expect("uevent");
            seen += 1;
        }
        assert_eq!(seen, 3, "vda and both of its partitions");
    }

    /// The two directories a device manager probes that used to be absent.
    ///
    /// Measured on this host (7.2.11, the sysprobe probe): `/sys/module`
    /// exists and is empty on a kernel with no loadable modules, and
    /// `/sys/devices/pci0000:00/uevent` is a `0644` file of zero bytes. `/sys/
    /// subsystem`, the third probe, is **absent** on the same host, so it stays
    /// absent here too - a tree that invented one would be more Linux-like than
    /// Linux.
    #[test]
    fn the_module_directory_exists_and_is_empty_and_the_root_bus_answers_uevent() {
        let fs = fs();
        let module = resolve(&fs, "/sys/module");
        assert_eq!(module.metadata().kind, NodeKind::Dir);
        assert!(
            module.read_dir().unwrap().is_empty(),
            "no loadable modules means an empty directory, not an absent one"
        );
        assert!(
            resolve(&fs, "/sys").lookup("subsystem").is_err(),
            "absent on Linux too"
        );
        let uevent = resolve(&fs, "/sys/devices/pci0000:00/uevent");
        assert_eq!(uevent.mode() & 0o7777, 0o644, "Linux's word for it");
        let mut buf = [0u8; 16];
        assert_eq!(uevent.read_at(0, &mut buf).unwrap(), 0, "zero bytes");
    }

    /// `/sys/class/net` exists, its entries are links into the device tree, and
    /// the home answers the words `/sys/class/net/lo` answers on Linux.
    ///
    /// Measured on this host (7.2.11): `/sys/class/net/lo -> ../../devices/
    /// virtual/net/lo`, the home's `ifindex` is `1`, its `mtu` `65536`, its
    /// `address` six zero octets, its `type` `772` (`ARPHRD_LOOPBACK`), its
    /// `flags` `0x9` and its `operstate` `unknown`; and there is **no** `dev`
    /// node under a net device at all.
    #[test]
    fn the_net_class_names_the_interfaces_and_their_home_answers_linuxs_words() {
        let fs = SysFs::with_links(
            Numbering {
                devices: Vec::new(),
            },
            Vec::new(),
            alloc::vec![
                SysLink {
                    name: String::from("lo"),
                    index: 1,
                    mtu: 65536,
                    address: [0; 6],
                    arp_type: 772,
                    flags: 0x9,
                    up: true,
                },
                SysLink {
                    name: String::from("eth0"),
                    index: 2,
                    mtu: 1500,
                    address: [0x52, 0x54, 0, 0x12, 0x34, 0x56],
                    arp_type: 1,
                    flags: 0x1043,
                    up: true,
                },
            ],
        );
        let class = resolve(&fs, "/sys/class/net");
        let names: Vec<String> = class
            .read_dir()
            .unwrap()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, alloc::vec![String::from("eth0"), String::from("lo")]);
        // The entry is a link into the device's own home, and resolving it lands
        // on the device - not on a second copy of the attributes.
        let target = class.lookup("lo").unwrap();
        assert_eq!(
            target.readlink().unwrap(),
            "../../devices/virtual/net/lo",
            "Linux's own class link"
        );
        let home = resolve(&fs, "/sys/devices/virtual/net/lo");
        let word = |name: &str| -> String {
            let node = home.lookup(name).expect(name);
            let mut buf = [0u8; 64];
            let n = node.read_at(0, &mut buf).expect("read");
            String::from(String::from_utf8_lossy(&buf[..n]).trim())
        };
        assert_eq!(word("ifindex"), "1");
        assert_eq!(word("mtu"), "65536");
        assert_eq!(word("address"), "00:00:00:00:00:00");
        assert_eq!(word("type"), "772");
        assert_eq!(word("flags"), "0x9");
        assert_eq!(word("operstate"), "up");
        assert!(home.lookup("dev").is_err(), "Linux has no dev node here");
        // The `uevent` file is `INTERFACE`/`IFINDEX` and nothing else: measured
        // shape, and the words a listener's record starts with.
        let uevent = home.lookup("uevent").expect("uevent");
        let mut buf = [0u8; 128];
        let n = uevent.read_at(0, &mut buf).unwrap();
        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
        assert!(
            text.starts_with("INTERFACE=lo\nIFINDEX=1"),
            "Linux's own two lines, got {text:?}"
        );
        // The ethernet's address is the one the machine's card published.
        let eth = resolve(&fs, "/sys/devices/virtual/net/eth0");
        let node = eth.lookup("address").unwrap();
        let mut buf = [0u8; 64];
        let n = node.read_at(0, &mut buf).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&buf[..n]).trim(),
            "52:54:00:12:34:56"
        );
    }

    #[test]
    fn a_dev_attribute_reads_as_the_numbers_dev_nodes_are_made_of() {
        let fs = fs();
        let block = block_dir(&fs);
        for (name, _kind) in block.read_dir().unwrap() {
            let dev = resolve(&fs, &alloc::format!("/sys/class/block/{name}"))
                .lookup("dev")
                .unwrap();
            let mut buf = [0u8; 16];
            let n = dev.read_at(0, &mut buf).expect("read");
            let text = core::str::from_utf8(&buf[..n]).unwrap().trim();
            let (major, minor) = text.split_once(':').expect("major:minor");
            assert_eq!(major, "254", "virtio-blk is major 254");
            assert!(minor.parse::<u32>().is_ok());
        }
    }

    /// The block shape the tools read, verified against one of them.
    ///
    /// Measured, not derived: busybox 1.38's `lsblk` - which is what this image's
    /// `/bin/lsblk` is - was run against mockups of this tree on the host.
    ///
    /// * A partition's entry under its disk that is a **directory** holding its
    ///   own `dev` (and, for `lsblk` to print a size, its own `size`): the full
    ///   table, `vda`, `vda1`, `vda2` with the mount point of the one that is
    ///   mounted, `vda3`.
    /// * The same entry as a **symlink** to the class entry: `lsblk` printed
    ///   `vda` and no partitions at all, having opened
    ///   `/sys/block/vda/vda1/dev` and found nothing it accepted as a partition.
    ///   So the entry under the disk has to be a directory, which is Linux's
    ///   shape as well - on Linux `/sys/block/vda/vda1` is the partition's own
    ///   device directory, and it is `/sys/class/block/vda1` that is the link.
    ///
    /// Both facts hold at once here because each file has exactly *one* home:
    /// the directory lives inside the disk, and the class entry is a link to it,
    /// so `dev` is written once and read by both names.
    #[test]
    fn a_partition_is_a_directory_under_its_disk_and_a_link_beside_it() {
        let fs = fs();

        // The disk is a directory with its own attributes, and its partitions are
        // directories inside it - which is what a walk of `/sys/block/<disk>`
        // finds.
        let disk = resolve(&fs, "/sys/class/block/vda");
        assert_eq!(disk.metadata().kind, NodeKind::Dir);
        assert_eq!(at(&fs, "/sys/class/block/vda/dev"), "254:0\n");
        let disk_listing = disk
            .read_dir()
            .expect("a listing")
            .into_iter()
            .collect::<Vec<_>>();
        // The partitions are the *directories* in the disk's entry - its other
        // children are its own attributes - which is exactly the distinction a
        // walk looking for partitions makes.
        let partitions = disk_listing
            .iter()
            .filter(|(_, kind)| *kind == NodeKind::Dir)
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(partitions, ["vda1", "vda2"], "both of its partitions");

        // A partition's class entry is a link, and it resolves to the *same*
        // inode as the entry under the disk - one home, two names, which is how
        // a reader can be sure the two are one device.
        let beside = resolve(&fs, "/sys/class/block/vda1");
        let nested = resolve(&fs, "/sys/class/block/vda/vda1");
        assert_eq!(
            beside.metadata().ino,
            nested.metadata().ino,
            "the class entry and the nested one are one directory"
        );
        assert_eq!(beside.metadata().kind, NodeKind::Dir);

        // And the attributes a tool asks a partition for are all reachable
        // through either name: its numbers, its size in 512-byte sectors, which
        // partition it is, and - the one that tells it from a disk - the fact
        // that `partition` is there at all.
        assert_eq!(at(&fs, "/sys/class/block/vda1/dev"), "254:1\n");
        assert_eq!(at(&fs, "/sys/class/block/vda/vda1/dev"), "254:1\n");
        assert_eq!(at(&fs, "/sys/class/block/vda1/partition"), "1\n");
        assert_eq!(at(&fs, "/sys/class/block/vda2/partition"), "2\n");
        // `size` is in 512-byte sectors, which is sysfs's unit and the one the
        // numbering carries - so it is the fixture's `20 MiB less one KiB`
        // exactly, not a rounded or byte-scaled version of it.
        assert_eq!(at(&fs, "/sys/class/block/vda2/size"), "20970496\n");
        assert!(
            resolve(&fs, "/sys/class/block/vda")
                .lookup("partition")
                .is_err(),
            "a whole disk is not a partition: the attribute is absent, and its              absence is what says so"
        );

        // `/sys/block` holds the disk and only the disk - a partition is not
        // something the machine has storage on.
        let storage = resolve(&fs, "/sys/block").read_dir().expect("a listing");
        assert_eq!(
            storage
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            ["vda"],
            "the whole disks, and no partitions among them"
        );
        assert_eq!(at(&fs, "/sys/block/vda/dev"), "254:0\n");
        assert_eq!(at(&fs, "/sys/block/vda/vda1/dev"), "254:1\n");

        // And `/sys/dev/block/<maj>:<min>` reaches the same place, which is how
        // a tool that holds a device number gets to the device's directory.
        assert_eq!(at(&fs, "/sys/dev/block/254:2/dev"), "254:2\n");
        assert_eq!(at(&fs, "/sys/dev/block/254:2/partition"), "2\n");
    }

    /// `/sys/bus/usb/devices` exists and is empty.
    ///
    /// The counterfactual is the failure this fixed: busybox's `lsusb` opens
    /// this one path, and with it absent it printed
    /// `/sys/bus/usb/devices: No such file or directory` and exited 1. With it
    /// present and empty it prints nothing and exits 0 - which is what `lsusb`
    /// does on a Linux machine with no host controller, because the bus is
    /// registered whether or not anything is on it. A test that asserted the
    /// directory *has* something in it would be asserting a USB driver this
    /// kernel does not have.
    #[test]
    fn the_usb_bus_is_present_and_empty() {
        let fs = fs();
        let devices = resolve(&fs, "/sys/bus/usb/devices");
        assert_eq!(devices.metadata().kind, NodeKind::Dir);
        assert!(
            devices.read_dir().expect("a listing").is_empty(),
            "nothing is plugged into a bus this machine does not have"
        );
    }

    #[test]
    fn writing_uevent_announces_the_device_again() {
        let _bus = crate::uevent::test_bus::take();
        // The point of the attribute: a listener that started late writes
        // "add" and gets an event it would never have heard.
        let fs = fs();
        let watcher = crate::uevent::open();
        crate::uevent::bind(watcher, 0, 1, 0).expect("a fresh socket binds");
        let block = block_dir(&fs);
        let (name, _) = block.read_dir().unwrap().into_iter().next().unwrap();
        // The class entry is a link to the device's home under `/sys/devices`,
        // and the writable attribute is there - one home per file.
        let device = resolve(&fs, &alloc::format!("/sys/class/block/{name}"));
        let uevent = device.lookup("uevent").unwrap();
        assert_eq!(uevent.write_at(0, b"add").unwrap(), 3);

        let event = crate::uevent::recv(watcher)
            .expect("the re-announcement")
            .bytes;
        let text = String::from_utf8(event.to_vec()).unwrap();
        assert!(text.starts_with("add@"));
        assert!(text.contains(&alloc::format!("DEVNAME={}", name)));

        // An action the kernel does not speak is refused, and nothing goes out.
        assert!(uevent.write_at(0, b"frobnicate").is_err());
        assert!(!crate::uevent::ready(watcher));
        crate::uevent::close(watcher);
    }

    /// A DRM node's `uevent` **file** says what Linux's says - key for key, and
    /// this is the file rather than the message. `ACTION`, `DEVPATH` and
    /// `SUBSYSTEM` are the netlink prologue and appear in no `uevent` file on a
    /// real machine; measured on this host, `/sys/class/drm/card1/uevent` is
    /// `MAJOR`, `MINOR`, `DEVNAME` and `DEVTYPE=drm_minor` - four lines - while a
    /// PCI function's is its six `PCI_*` keys. The subsystem decides which keys a
    /// node has; what this attribute used to decide was the shape, and it had it
    /// backwards: the three words Linux never puts here were printed and
    /// `Event::extra` was dropped.
    #[test]
    fn a_drm_nodes_uevent_file_is_what_linux_prints_and_not_what_it_broadcasts() {
        let fs = fs();
        assert_eq!(
            at(&fs, "/sys/class/drm/card0/uevent"),
            "MAJOR=226\nMINOR=0\nDEVNAME=dri/card0\nDEVTYPE=drm_minor\n"
        );
        // The render node is a node of the same kind and says so the same way.
        assert_eq!(
            at(&fs, "/sys/class/drm/renderD128/uevent"),
            "MAJOR=226\nMINOR=128\nDEVNAME=dri/renderD128\nDEVTYPE=drm_minor\n"
        );
        // And the three words that must *not* be here.
        let text = at(&fs, "/sys/class/drm/card0/uevent");
        for word in ["ACTION=", "DEVPATH=", "SUBSYSTEM="] {
            assert!(!text.contains(word), "{word} is netlink-only: {text}");
        }
    }

    /// `DEVTYPE` is the half of that file that matters beyond its shape: it is
    /// what the udev rules giving a card its seat and its `by-path` link match
    /// on. The block half is the same word with the tree's own answer, which this
    /// builder already carries as `entry.whole`.
    #[test]
    fn a_nodes_uevent_file_carries_the_devtype_its_subsystem_has() {
        let fs = fs();
        let disk = at(&fs, "/sys/class/block/vda/uevent");
        assert!(disk.ends_with("DEVTYPE=disk\n"), "{disk}");
        let part = at(&fs, "/sys/class/block/vda/vda1/uevent");
        assert!(part.ends_with("DEVTYPE=partition\n"), "{part}");
        // No assertion for the third kind, and the reason is worth the line: an
        // input node on the measured host carries `MAJOR`/`MINOR`/`DEVNAME` and
        // **no** `DEVTYPE` at all, so this key is the subsystem's business rather
        // than one every node grows - which is why it comes from `Event::extra`
        // and a node that adds none cannot acquire one.
    }

    /// A device with no `/dev` node has no device number to announce either, and
    /// `MAJOR=0 MINOR=0` is not a missing answer: it is a listener creating
    /// something at a number that is nobody's - the same mistake the PCI test
    /// above refuses for an empty `DEVNAME`, in the other two keys.
    #[test]
    fn an_event_for_a_device_without_a_node_claims_no_node_number() {
        let _bus = crate::uevent::test_bus::take();
        let fs = pci_fs();
        let watcher = crate::uevent::open();
        crate::uevent::bind(watcher, 0, 1, 0).expect("a fresh socket binds");
        let uevent = resolve(&fs, "/sys/bus/pci/devices/0000:00:03.0/uevent");
        assert_eq!(uevent.write_at(0, b"add").unwrap(), 3);

        let event = crate::uevent::recv(watcher)
            .expect("the re-announcement")
            .bytes;
        let text = String::from_utf8(event.to_vec()).unwrap();
        for key in ["DEVNAME=", "MAJOR=", "MINOR="] {
            assert!(!text.contains(key), "{key} on a node-less device: {text}");
        }
        // And the shape it *does* have is the broadcast's own.
        assert!(text.contains("ACTION=add"), "{text}");
        assert!(text.contains("SUBSYSTEM=pci"), "{text}");
        crate::uevent::close(watcher);
    }

    /// A second disk is numbered under *its own* name, major and tree position.
    ///
    /// This is what the numbering being a list of the machine's disks buys, and
    /// the counterfactual is exact: the devpath used to be derived from the
    /// name - `/devices/virtio/block/<name>` in three files - so this fixture's
    /// SATA disk would have been filed under the virtio tree, and a device event
    /// would have pointed a listener at a bus the disk is not on.
    /// A partition's announcement names the partition's own directory.
    ///
    /// Measured on the desktop image (§7.9l): the listener that gets the event
    /// opens `<DEVPATH>/uevent`, and the announcement used to append the
    /// partition's name to the disk's path (`.../vda1`) while the tree filed
    /// the partition inside its disk (`.../vda/vda1`) - twelve ENOENTs per
    /// boot, and the device was never recorded. Linux's own `DEVPATH` for a
    /// partition is the nested one, because a partition is a child of its disk
    /// in the device tree.
    #[test]
    fn a_partition_announces_its_own_directory_inside_its_disk() {
        let _bus = crate::uevent::test_bus::take();
        let fs = fs();
        let watcher = crate::uevent::open();
        crate::uevent::bind(watcher, 0, 1, 0).expect("a fresh socket binds");
        let partition = resolve(&fs, "/sys/class/block/vda1");
        let uevent = partition.lookup("uevent").expect("uevent");
        assert_eq!(uevent.write_at(0, b"add").unwrap(), 3);
        let event = crate::uevent::recv(watcher).expect("the event").bytes;
        let text = String::from_utf8(event.to_vec()).unwrap();
        assert!(
            text.contains("DEVPATH=/devices/virtio/block/vda/vda1"),
            "the partition's own directory, not the disk's path with its name: {text}"
        );
        assert!(text.contains("DEVTYPE=partition"));
        crate::uevent::close(watcher);
    }

    #[test]
    fn a_second_disk_is_numbered_under_its_own_name_and_tree() {
        let _bus = crate::uevent::test_bus::take();
        let fs = SysFs::with_devices(Numbering {
            devices: alloc::vec![
                BlockEntry {
                    name: String::from("vda"),
                    major: 254,
                    minor: 0,
                    whole: true,
                    devpath: "/devices/virtio/block",
                    sectors: 20_971_520,
                },
                BlockEntry {
                    name: String::from("sda"),
                    major: 8,
                    minor: 0,
                    whole: true,
                    devpath: "/devices/ahci/block",
                    sectors: 4_194_304,
                },
            ],
        });
        // The class entry is a link to the disk's own home, which is filed
        // under the bus that found it - `/devices/ahci/block/sda` here, the
        // path its own event names.
        let sda = resolve(&fs, "/sys/class/block/sda");
        assert_eq!(
            sda.metadata().ino,
            resolve(&fs, "/sys/devices/ahci/block/sda").metadata().ino,
            "the class entry is the same directory the event names"
        );

        // The numbers, which is how userland tells the two disks apart: a
        // virtio disk is major 254 and a SATA one is major 8.
        let mut buf = [0u8; 16];
        let n = sda.lookup("dev").unwrap().read_at(0, &mut buf).unwrap();
        assert_eq!(core::str::from_utf8(&buf[..n]).unwrap().trim(), "8:0");

        // And the tree position, which is the part a name cannot say.
        let watcher = crate::uevent::open();
        crate::uevent::bind(watcher, 0, 1, 0).expect("a fresh socket binds");
        assert_eq!(
            sda.lookup("uevent").unwrap().write_at(0, b"add").unwrap(),
            3
        );
        let event = crate::uevent::recv(watcher).expect("the event").bytes;
        let text = String::from_utf8(event.to_vec()).unwrap();
        assert!(text.contains("DEVPATH=/devices/ahci/block/sda"), "{text}");
        assert!(text.contains("DEVNAME=sda"), "{text}");
        crate::uevent::close(watcher);
    }

    /// One PCI function, with nothing assigned to its BARs.
    fn a_function(bus: u8, dev: u8, func: u8) -> Device {
        Device::fixture(bus, dev, func)
    }

    /// A machine with a disk *and* a PCI bus: a virtio function on the root
    /// bus with a driver bound to it, and a second function behind a bridge -
    /// so the tree has both a flat level and a nested one to place, which is
    /// the difference the `driver` link's depth is made of.
    fn pci_fs() -> Arc<SysFs> {
        let mut disk = a_function(0, 3, 0);
        disk.driver = Some("virtio-pci");
        let mut bridge = a_function(0, 1, 2);
        bridge.vendor = 0x1b36;
        bridge.device = 0x000c;
        bridge.class = 0x06;
        bridge.subclass = 0x04;
        bridge.header_type = 0x01;
        bridge.bridge = Some(0x01);
        let mut behind = a_function(1, 0, 0);
        behind.cfg_size = crate::pci::CFG_EXT_SIZE;

        SysFs::with(
            Numbering {
                devices: alloc::vec![BlockEntry {
                    name: String::from("vda"),
                    major: 254,
                    minor: 0,
                    whole: true,
                    devpath: "/devices/virtio/block",
                    sectors: 20 * 1024 * 1024,
                }],
            },
            alloc::vec![disk, bridge, behind],
        )
    }

    /// A machine with a disk, a *display* function, and the firmware's own
    /// display adapter beside it - the shape a DRM card hangs from, and one
    /// `pci_fs` deliberately does not have: display functions there would
    /// change the device list that fixture's own test asserts, so the two
    /// machines stay separate.
    ///
    /// The two display functions are both class `0x03` and the VGA comes
    /// **first**, which is the whole point: this is a q35 machine, and the
    /// bug this fixture exists for was hanging the card off the VGA because
    /// it matched the class first.
    fn gpu_fs() -> Arc<SysFs> {
        let mut vga = a_function(0, 1, 0);
        vga.vendor = 0x1234;
        vga.device = 0x1111;
        vga.class = 0x03;
        vga.subclass = 0x00;
        vga.prog_if = 0x00;
        // No driver: this kernel has none for it, which is what tells the two
        // apart.

        let mut gpu = a_function(0, 2, 0);
        gpu.vendor = 0x1af4;
        gpu.device = 0x1050;
        gpu.class = 0x03;
        gpu.subclass = 0x00;
        gpu.prog_if = 0x00;
        gpu.driver = Some("virtio-pci");
        gpu.drm_card = true;

        SysFs::with(
            Numbering {
                devices: alloc::vec![BlockEntry {
                    name: String::from("vda"),
                    major: 254,
                    minor: 0,
                    whole: true,
                    devpath: "/devices/virtio/block",
                    sectors: 20 * 1024 * 1024,
                }],
            },
            alloc::vec![vga, gpu],
        )
    }

    /// Two display-class functions, *both* carrying a driver, enumerated with
    /// the unmarked one first. This is the shape the class-and-driver guess
    /// could not tell apart: it took the first display function that had a
    /// driver, so it hung the card off `other`. The card's real home is the
    /// function its own driver declared (`crate::pci::mark_drm_card`,
    /// `NOTES.md` §7.4), and only that one carries `drm_card`.
    fn declared_card_fs() -> Arc<SysFs> {
        let mut other = a_function(0, 1, 0);
        other.vendor = 0x10de;
        other.device = 0x0000;
        other.class = 0x03;
        other.driver = Some("nvfb"); // a bound display function that is not the card

        let mut gpu = a_function(0, 2, 0);
        gpu.vendor = 0x1af4;
        gpu.device = 0x1050;
        gpu.class = 0x03;
        gpu.driver = Some("virtio-pci");
        gpu.drm_card = true;

        SysFs::with(
            Numbering {
                devices: alloc::vec![BlockEntry {
                    name: String::from("vda"),
                    major: 254,
                    minor: 0,
                    whole: true,
                    devpath: "/devices/virtio/block",
                    sectors: 20 * 1024 * 1024,
                }],
            },
            alloc::vec![other, gpu],
        )
    }

    #[test]
    fn a_card_hangs_off_the_function_that_drives_it() {
        // What libdrm's device parse reads, measured on a working card and
        // recorded in `NOTES.md` §7.4: given the descriptor it holds, `vendor`
        // and `device` off the node's *parent*, the `subsystem` link resolved
        // to learn which bus it is looking at, the parent's `drm/` listing,
        // and the parent's `uevent`. This tree carried all of it except the
        // parent: `device` landed on `virtual/virtio-gpu`, a directory with one
        // child and no attributes at all, and a machine with 3D behind the card
        // still reported a software renderer because of it.
        // Built before the card's own tree, because the helper and the local
        // cannot both be called `fs`.
        let bare = fs();
        let fs = gpu_fs();

        for number in ["226:0", "226:128"] {
            let parent = resolve(&fs, &alloc::format!("/sys/dev/char/{number}/device"));
            assert_eq!(parent.metadata().kind, NodeKind::Dir, "a parent to ask");

            // The two attributes it opens, as the function spells them.
            assert_eq!(text(&parent.lookup("vendor").expect("vendor")), "0x1af4\n");
            assert_eq!(text(&parent.lookup("device").expect("device")), "0x1050\n");

            // And that it really is the function: the keys `lspci` reads are
            // the proof that this is not a directory that merely answers the
            // two names.
            let uevent = text(&parent.lookup("uevent").expect("uevent"));
            assert!(uevent.contains("PCI_ID=1AF4:1050"), "{uevent}");

            // The link it resolves before it parses anything else. A device
            // whose bus cannot be named is a device it refuses, which is what
            // happens when the parent is a `virtual` directory.
            assert_eq!(
                resolve(
                    &fs,
                    &alloc::format!("/sys/dev/char/{number}/device/subsystem")
                )
                .metadata()
                .kind,
                NodeKind::Dir,
                "the subsystem link resolves to the bus"
            );

            // And the listing that makes the two nodes siblings, which the
            // DRM crate reads to hand a compositor its render node. The
            // entries are *resolved*, not merely listed: the listing hangs
            // under the parent, so its links have one more level to climb than
            // the node's own, and a listing whose entries dangle is worse than
            // an empty one - a reader walking `/sys` (udev, at coldplug)
            // follows them into nothing, and the boot stalls on it. Names
            // alone passed a version of this test that shipped exactly that.
            for (name, expected) in [("card0", "226:0"), ("renderD128", "226:128")] {
                let node = resolve(
                    &fs,
                    &alloc::format!("/sys/dev/char/{number}/device/drm/{name}"),
                );
                assert_eq!(node.metadata().kind, NodeKind::Dir, "{name} resolves");
                assert_eq!(
                    text(&node.lookup("dev").expect("dev")),
                    alloc::format!("{expected}\n"),
                    "{name} is the node it names"
                );
            }
        }

        // A machine with no display function keeps the older shape rather than
        // pointing at nothing - there is no bus to name, and the card still has
        // to be a device. Its listing resolves too, with a different number of
        // levels to climb than the one above: the fallback parent is a name
        // under `virtual`, the function is a name under `pci0000:00`, and both
        // are two deep.
        assert_eq!(
            resolve(&bare, "/sys/dev/char/226:0/device").metadata().kind,
            NodeKind::Dir
        );
        let fallback = resolve(&bare, "/sys/dev/char/226:0/device/drm/renderD128");
        assert_eq!(fallback.metadata().kind, NodeKind::Dir);
        assert_eq!(
            text(&fallback.lookup("dev").expect("dev")),
            String::from("226:128\n")
        );
    }

    /// Resolve an absolute path the way a real reader does: `/sys` mounted on
    /// a root of its own, links and mount edge and all. The mount is not
    /// decoration - a reader's path crosses it, and the links inside the tree
    /// are relative to directories on the far side of it.
    fn resolve(fs: &Arc<SysFs>, path: &str) -> Arc<dyn Inode> {
        let vfs = crate::vfs::mount::MountTable::new();
        let root = crate::vfs::ramfs::RamFs::new();
        vfs.mount_root(root.clone());
        root.root().create("sys", NodeKind::Dir, None).unwrap();
        vfs.mount("/sys", fs.clone()).unwrap();
        vfs.resolve(path)
            .unwrap_or_else(|e| panic!("{path} did not resolve: {e:?}"))
    }

    /// The same walk on a root that has `fillers` other directories in it.
    ///
    /// Which is the difference between this tree and a machine: the guest's
    /// root filesystem carries 483 directories at depth four or less, so a walk
    /// that answers `..` by *searching* the tree for each parent spends its
    /// budget before it reaches anything this deep - and every relative link
    /// target in `/sys` names its parent with `..`.
    fn resolve_on_a_full_root(fs: &Arc<SysFs>, path: &str, fillers: usize) -> Arc<dyn Inode> {
        // Miri does not need the machine-sized 600 directories to pin the
        // relative climb; a smaller root exercises the same path walk.
        let fillers = if cfg!(miri) { fillers.min(32) } else { fillers };
        let vfs = crate::vfs::mount::MountTable::new();
        let root = crate::vfs::ramfs::RamFs::new();
        vfs.mount_root(root.clone());
        root.root().create("sys", NodeKind::Dir, None).unwrap();
        for i in 0..fillers {
            root.root()
                .create(&alloc::format!("d{i:04}"), NodeKind::Dir, None)
                .unwrap();
        }
        vfs.mount("/sys", fs.clone()).unwrap();
        vfs.resolve(path)
            .unwrap_or_else(|e| panic!("{path} did not resolve: {e:?}"))
    }

    /// The contents of the file at a `/sys` path, with any link on the way
    /// resolved - which is how every reader of this tree reads an attribute.
    fn at(fs: &Arc<SysFs>, path: &str) -> String {
        text(&resolve(fs, path))
    }

    fn text(node: &Arc<dyn Inode>) -> String {
        let mut buf = [0u8; 512];
        let n = node.read_at(0, &mut buf).expect("a read");
        String::from_utf8(buf[..n].to_vec()).expect("utf-8")
    }

    #[test]
    fn a_capability_bitmap_prints_as_linux_prints_one() {
        // udev's `input_id` reads these attributes with `strtoul(..., 16)`
        // per space-separated word, filling a `unsigned long` array - so the
        // words are 64 bits wide and the high word comes first. A keyboard's
        // event-type bitmap (EV_SYN|EV_KEY|EV_MSC|EV_LED|EV_REP) is one word,
        // and this is the value the kernel prints for it.
        assert_eq!(bitmap_attr(&[0x13, 0x00, 0x12, 0x00], 32), "120013");
        // A key bitmap is twelve words wide whatever the device implements,
        // and the *last* word is the low bits - `test_key` looks at word 0 for
        // the keys below BTN_MISC, so a bitmap printed the other way round
        // would have it read a bit of something else.
        let mut keys = [0u8; 96];
        keys[3] = 0xff; // KEY_24..KEY_31: the top of the low word
        let text = bitmap_attr(&keys, 0x300);
        let words: Vec<&str> = text.split(' ').collect();
        assert_eq!(words.len(), 12, "{text:?}");
        assert_eq!(words[11], "ff000000", "the low word prints last");
        assert_eq!(words[0], "0");
        // An empty bitmap is still the type's width, and prints as a zero.
        assert_eq!(bitmap_attr(&[], 32), "0");
    }

    #[test]
    fn the_pci_tree_is_walkable_the_way_lspci_walks_it() {
        // pciutils opens /sys/bus/pci (its detect), readdirs `devices`, and
        // parses each name as a bus address - which is the walk below.
        let fs = pci_fs();
        let devices = resolve(&fs, "/sys/bus/pci/devices");
        assert_eq!(devices.metadata().kind, NodeKind::Dir);

        let mut listed: Vec<String> = devices
            .read_dir()
            .expect("a listing")
            .into_iter()
            .map(|(name, kind)| {
                assert_eq!(kind, NodeKind::Symlink, "{name} is a link, as Linux's is");
                name
            })
            .collect();
        listed.sort();
        assert_eq!(
            listed,
            alloc::vec![
                String::from("0000:00:01.2"),
                String::from("0000:00:03.0"),
                String::from("0000:01:00.0"),
            ]
        );
    }

    #[test]
    fn a_device_link_resolves_to_its_real_home() {
        // The link is what carries the topology: a reader resolves
        // `<bdf>/..` and parses the name it lands on to find the parent.
        let fs = pci_fs();
        let devices = resolve(&fs, "/sys/bus/pci/devices");
        for (name, _) in devices.read_dir().unwrap() {
            let link = devices.lookup(&name).unwrap();
            let target = link.readlink().unwrap();
            assert!(
                target.starts_with("../../../devices/pci0000:00/"),
                "{target}"
            );
            assert!(target.ends_with(&name), "{target} names {name}");
            // And it really resolves: the attributes are behind it.
            assert_eq!(
                resolve(&fs, &alloc::format!("/sys/bus/pci/devices/{name}/vendor"))
                    .metadata()
                    .kind,
                NodeKind::File
            );
        }
        // A device behind the bridge hangs under the bridge, not beside it -
        // one level deeper, which is what its `driver` link's extra `../`
        // is for.
        assert_eq!(
            devices.lookup("0000:01:00.0").unwrap().readlink().unwrap(),
            "../../../devices/pci0000:00/0000:00:01.2/0000:01:00.0"
        );
        // And its parent really is the bridge: `realpath("<bdf>/..")` has to
        // land there, because that is the name `lspci -t` parses an edge out
        // of.
        let bridge = resolve(&fs, "/sys/devices/pci0000:00/0000:00:01.2");
        let parent = resolve(&fs, "/sys/devices/pci0000:00/0000:00:01.2/0000:01:00.0/..");
        assert!(Arc::ptr_eq(&bridge, &parent));
    }

    #[test]
    fn the_attributes_read_as_linux_spells_them() {
        let fs = pci_fs();
        let at = |name: &str| {
            text(&resolve(
                &fs,
                &alloc::format!("/sys/bus/pci/devices/0000:00:03.0/{name}"),
            ))
        };
        assert_eq!(at("vendor"), "0x1af4\n");
        assert_eq!(at("device"), "0x1001\n");
        assert_eq!(at("subsystem_vendor"), "0x1af4\n");
        assert_eq!(at("subsystem_device"), "0x0002\n");
        assert_eq!(at("class"), "0x010000\n");
        assert_eq!(at("revision"), "0x00\n");
        assert_eq!(at("irq"), "11\n");
        assert_eq!(
            at("modalias"),
            "pci:v00001AF4d00001001sv00001AF4sd00000002bc01sc00i00\n"
        );
        assert_eq!(at("resource").lines().count(), 7);
        assert!(at("uevent").contains("PCI_ID=1AF4:1001\n"));
        // busybox's `lspci` reads the uevent file and nothing else, so these
        // keys are the whole of what it knows about a device.
        assert!(at("uevent").contains("PCI_SLOT_NAME=0000:00:03.0\n"));
        assert!(at("uevent").contains("PCI_CLASS=10000\n"));
    }

    #[test]
    fn the_config_attribute_is_as_long_as_the_device_says() {
        // A conventional function publishes the standard 256 bytes; the
        // function behind the bridge answered for its extended space at boot,
        // and its file is the full 4 KiB (`Device::cfg_size`).
        let fs = pci_fs();
        let config = resolve(&fs, "/sys/bus/pci/devices/0000:00:03.0/config");
        assert_eq!(config.metadata().kind, NodeKind::File);
        assert_eq!(config.metadata().size, 256);
        let extended = resolve(&fs, "/sys/bus/pci/devices/0000:01:00.0/config");
        assert_eq!(extended.metadata().size, 4096);
    }

    #[test]
    fn a_claimed_device_has_a_driver_link_that_resolves() {
        let fs = pci_fs();
        let driver = resolve(&fs, "/sys/bus/pci/devices/0000:00:03.0/driver");
        // The link resolves to the driver's own directory, which is what
        // `lspci -k` takes the basename of.
        assert_eq!(driver.metadata().kind, NodeKind::Dir);
        assert!(driver.lookup("nonexistent").is_err());
        assert!(
            resolve(&fs, "/sys/bus/pci/drivers/virtio-pci")
                .metadata()
                .kind
                == NodeKind::Dir
        );
        // Three levels up from a device on the root bus.
        assert_eq!(
            resolve(&fs, "/sys/bus/pci/devices/0000:00:03.0")
                .lookup("driver")
                .unwrap()
                .readlink()
                .unwrap(),
            "../../../bus/pci/drivers/virtio-pci"
        );
        // An unclaimed device has no link at all, which is how `lspci -k`
        // tells "no driver" from "a driver named nothing".
        let unclaimed = resolve(&fs, "/sys/bus/pci/devices/0000:01:00.0");
        assert!(unclaimed.lookup("driver").is_err());
        assert!(unclaimed.lookup("vendor").is_ok());
    }

    #[test]
    fn a_device_number_resolves_back_to_its_device() {
        // `/sys/dev/<type>/<major>:<minor>` is the reverse index udev and
        // libdrm use: a number is all some callers ever have, and this is how
        // they turn it back into a device. `udevadm info
        // --device-id-of-file=/` - which the udev cold-plug runs to learn what
        // the root filesystem is mounted from - resolves the root's number
        // through `/sys/dev/block`.
        let fs = pci_fs();
        assert_eq!(resolve(&fs, "/sys/dev").metadata().kind, NodeKind::Dir);
        let blocks = resolve(&fs, "/sys/dev/block");
        let link = blocks.lookup("254:0").expect("the disk's number");
        assert_eq!(link.metadata().kind, NodeKind::Symlink);
        // Measured on the host: `/sys/dev/block/<m>:<n>` points at the
        // device's own directory (`../../devices/virtual/block/nbd0` there),
        // not at its class entry - the class entry is itself a link to the
        // same home, and a reader is expected to land on the device, not on
        // another link. Block devices are no longer this tree's exception.
        assert_eq!(link.readlink().unwrap(), "../../devices/virtio/block/vda");
        // And it resolves to the device itself, not to a link to nowhere.
        assert_eq!(
            resolve(&fs, "/sys/dev/block/254:0").metadata().kind,
            NodeKind::Dir
        );
        // A number nothing carries is not there: an index that invented an
        // entry would hand a caller a device that does not exist.
        assert!(blocks.lookup("254:9").is_err());
    }

    #[test]
    fn a_card_leads_to_the_node_names_the_drm_crate_reads() {
        // The identity chain the Rust `drm` crate walks from an open card, and
        // the one niri panicked on: `DrmNode::from_path("/dev/dri/card0")`
        // stats the node, is handed 226:0, and then has only sysfs left to ask
        // - whether `/sys/dev/char/226:0/device/drm` exists at all (its
        // `is_device_drm`), and which names it lists (its `dev_path`, matching
        // by prefix to find the sibling node). A tree with everything else
        // right and this directory missing answers the first question "no":
        // "the provided file descriptor does not refer to a DRM node".
        let fs = fs();
        for number in ["226:0", "226:128"] {
            let parent = resolve(&fs, &alloc::format!("/sys/dev/char/{number}/device"));
            assert_eq!(parent.metadata().kind, NodeKind::Dir);
            let nodes = resolve(&fs, &alloc::format!("/sys/dev/char/{number}/device/drm"));
            assert_eq!(nodes.metadata().kind, NodeKind::Dir);
            let names: Vec<String> = nodes
                .read_dir()
                .expect("a listing")
                .into_iter()
                .map(|(name, _kind)| name)
                .collect();
            // The rule `dev_path` applies: the first entry whose name starts
            // with the type's prefix, taken only if the `/dev` node it names
            // exists. `/dev/dri/card0` and `/dev/dri/renderD128` are the two
            // the device registry registers, so both prefixes must answer -
            // and answer with the name that node really has, since that name
            // is the path the crate hands back.
            assert_eq!(
                names
                    .iter()
                    .find(|name| name.starts_with("card"))
                    .map(String::as_str),
                Some("card0")
            );
            assert_eq!(
                names
                    .iter()
                    .find(|name| name.starts_with("renderD"))
                    .map(String::as_str),
                Some("renderD128")
            );
            // No third name: an entry whose `/dev` node does not exist is a
            // node the crate finds and then rejects, which reads to a
            // compositor as a GPU with no render node at all.
            assert_eq!(names.len(), 2, "one GPU, two names: {names:?}");
        }

        // One card under three names - the device tree's directory, the class
        // entry, and the number's index - and they have to be the same node: a
        // compositor picks the card up by class and then identifies it by
        // number, and two nodes would be two cards.
        assert_eq!(
            resolve(&fs, "/sys/dev/char/226:0").metadata().ino,
            resolve(&fs, "/sys/class/drm/card0").metadata().ino,
            "the class entry and the device number are one card"
        );
        // And one parent for both nodes, which is what makes them siblings: a
        // compositor asks the card it opened for the *name* of its render
        // node through exactly this directory.
        assert_eq!(
            resolve(&fs, "/sys/dev/char/226:0/device").metadata().ino,
            resolve(&fs, "/sys/dev/char/226:128/device").metadata().ino,
            "both nodes hang from the one GPU"
        );
    }

    /// The card's **devpath** runs through the function its driver declared.
    ///
    /// This is the fact `libudev` reads: its parent walk follows the devpath,
    /// not a `device` link, so a node parked under `/sys/devices/virtual/drm`
    /// described itself as a virtual device with no bus behind it - and Mesa's
    /// loader, which asks libdrm for the card's PCI ids to pick a DRI driver,
    /// gave up and chose the software rasteriser. A compositor that refuses a
    /// software EGL device then had no renderer at all (`docs/notes/` §7.4).
    ///
    /// `/sys/dev/char/226:N` is the index's link into the device tree, and its
    /// target *is* the devpath a uevent names (the `device` link *under* it is
    /// the node's own, one level up to the function). Two shapes are honest:
    /// a machine whose driver declared a function has the node under it, and a
    /// machine whose bus has no display function keeps the `virtual/virtio-gpu`
    /// stand-in - there is no parent to name then, and inventing one would be a
    /// claim about a bus nothing found.
    #[test]
    fn the_cards_devpath_runs_through_its_function() {
        let with_function = declared_card_fs();
        let char_dir = resolve(&with_function, "/sys/dev/char");
        for (number, node) in [("226:0", "card0"), ("226:128", "renderD128")] {
            // The *index entry itself*, not what it resolves to - `resolve`
            // would follow it into the node and lose the devpath.
            let index = char_dir.lookup(number).expect("the index entry");
            let target = index.readlink().expect("the index entry is a link");
            assert_eq!(
                target,
                alloc::format!("../../devices/pci0000:00/0000:00:02.0/drm/{node}"),
                "the card hangs off the function its driver declared"
            );
            assert!(
                !target.contains("virtual/"),
                "a card with a function behind it is not a virtual device: {target}"
            );
        }
        // And the machine with no display function keeps the older shape:
        // there is no parent to name, and inventing one would be a claim about
        // a bus nothing found.
        let bare = fs();
        let target = resolve(&bare, "/sys/dev/char")
            .lookup("226:0")
            .expect("the index entry")
            .readlink()
            .expect("the index entry is a link");
        assert_eq!(
            target, "../../devices/virtual/virtio-gpu/drm/card0",
            "a machine with no display function has no parent to name"
        );
    }

    #[test]
    fn the_card_hangs_off_the_function_its_driver_declared() {
        // A second *bound* display function is enumerated first. Choosing by
        // class-and-driver (`device.driver.is_some()`) would hang the card off
        // it; choosing by the driver's own declaration (`drm_card`,
        // `crate::pci::mark_drm_card`) hangs it off the virtio-gpu. This is red
        // against the kernel that guessed - the counterfactual `NOTES.md` §7.4
        // asked for.
        let fs = declared_card_fs();
        for number in ["226:0", "226:128"] {
            let parent = resolve(&fs, &alloc::format!("/sys/dev/char/{number}/device"));
            assert_eq!(
                text(&parent.lookup("vendor").expect("vendor")),
                "0x1af4\n",
                "the card's parent is the declared function, not the first display one"
            );
            assert_eq!(
                text(&parent.lookup("device").expect("device")),
                "0x1050\n",
                "the declared function is the GPU the driver made the card from"
            );
        }
    }

    #[test]
    fn the_cards_identity_chain_survives_a_full_root() {
        // The same chain, on a root with a machine's number of directories in
        // it. niri hit this one *after* the chain above existed: the `device`
        // link was in the kernel and the card was still refused as "the
        // provided file descriptor does not refer to a DRM node", because the
        // `..` in the link's own target could not be resolved on a tree this
        // size (see `a_links_target_climbs_the_chain_rather_than_searching_for_it`).
        // The 600 directories are the guest's 483 in miniature.
        let fs = fs();
        let drm = resolve_on_a_full_root(&fs, "/sys/dev/char/226:0/device/drm", 600);
        assert_eq!(drm.metadata().kind, NodeKind::Dir);
        // The names `dev_path` matches by prefix, read on the same full root:
        // this is what hands the compositor its sibling node, so a chain that
        // resolves to the wrong directory is as bad as one that does not.
        let names: Vec<String> = drm
            .read_dir()
            .expect("a listing")
            .into_iter()
            .map(|(name, _kind)| name)
            .collect();
        assert_eq!(
            names
                .iter()
                .find(|name| name.starts_with("renderD"))
                .map(String::as_str),
            Some("renderD128")
        );
        for number in ["226:0", "226:128"] {
            let parent =
                resolve_on_a_full_root(&fs, &alloc::format!("/sys/dev/char/{number}/device"), 600);
            assert_eq!(parent.metadata().kind, NodeKind::Dir);
        }
    }

    #[test]
    fn no_two_nodes_in_the_tree_share_an_inode_number() {
        // The numbers are handed out by a counter threaded through the whole
        // build, and a device carries a dozen attributes each - so the one
        // thing that can go wrong quietly is a second counter starting where
        // the first left off. Nothing else notices: `stat` reports the number,
        // and a reader that believed two nodes were one would be wrong.
        let fs = pci_fs();
        let mut seen: Vec<Ino> = Vec::new();
        let mut queue = alloc::vec![fs.root()];
        while let Some(dir) = queue.pop() {
            seen.push(dir.metadata().ino);
            for (name, kind) in dir.read_dir().unwrap_or_default() {
                // A link is not followed: its target is already in the walk,
                // and following one here would visit the same nodes twice.
                if kind == NodeKind::Symlink {
                    continue;
                }
                let child = dir.lookup(&name).expect("a listed name resolves");
                if kind == NodeKind::Dir {
                    queue.push(child);
                } else {
                    seen.push(child.metadata().ino);
                }
            }
        }
        let mut unique = seen.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(
            unique.len(),
            seen.len(),
            "{} nodes, {} distinct numbers",
            seen.len(),
            unique.len()
        );
        // And the walk reached the whole tree rather than a corner of it.
        assert!(seen.len() > 30, "only {} nodes walked", seen.len());
    }

    #[test]
    fn writing_the_pci_uevent_announces_the_device_again() {
        let _bus = crate::uevent::test_bus::take();
        let fs = pci_fs();
        let watcher = crate::uevent::open();
        crate::uevent::bind(watcher, 0, 1, 0).expect("a fresh socket binds");
        let uevent = resolve(&fs, "/sys/bus/pci/devices/0000:00:03.0/uevent");
        assert_eq!(uevent.write_at(0, b"add").unwrap(), 3);

        let event = crate::uevent::recv(watcher)
            .expect("the re-announcement")
            .bytes;
        let text = String::from_utf8(event.to_vec()).unwrap();
        assert!(text.starts_with("add@/devices/pci0000:00/0000:00:03.0"));
        assert!(text.contains("SUBSYSTEM=pci"));
        // No device node: a PCI function has none, and an event claiming one
        // would have a listener create it.
        assert!(!text.contains("DEVNAME="));

        assert!(uevent.write_at(0, b"frobnicate").is_err());
        assert!(!crate::uevent::ready(watcher));
        crate::uevent::close(watcher);
    }

    /// The CPU class is Linux's list shape, and the lists are **live**: the
    /// value a read answers is the machine's own set (`smp::online_mask`), not a
    /// word stored when the tree was built.
    ///
    /// Measured on a current host first: all four attributes are `0444`, and
    /// `online`/`present`/`possible` hold a Linux CPU list (`0-15` there) with
    /// `offline` empty. crashpad opens `online` before it can size its thread
    /// list, and a `ENOENT` there is the "no such file" it falls back from.
    ///
    /// The pin is a **movement**, not a constant: the registry is changed after
    /// the tree was built, and the very next read follows it - so a tree that
    /// stored `0` (or stored its boot-time word) reddens, and a tree that asks
    /// the registry passes on a one-core host and a four-core guest alike. A
    /// constant pin here would pass for the literal it is meant to catch.
    #[test]
    fn the_cpu_class_lists_the_cpus_the_scheduler_would_place_work_on() {
        let _held = crate::sched::test_lock::take();
        // A machine of four, because a one-CPU fixture cannot tell a live list
        // from a stored `0`: the registry is the host's stand-in for the
        // firmware's list, and it is put back empty at the end.
        crate::smp::reset();
        crate::smp::install(&[0, 1, 2, 3], 0);
        let fs = fs();
        let cpu = resolve(&fs, "/sys/devices/system/cpu");
        assert_eq!(cpu.metadata().kind, NodeKind::Dir, "the class directory");
        for name in ["online", "present", "possible", "offline"] {
            let node = cpu.lookup(name).expect(name);
            assert_eq!(node.mode(), SYS_RO_ATTR_MODE, "{name}'s word");
        }
        // The shape every read must have: a Linux CPU list and a newline, with
        // no spaces - `cpu_list` owns the spelling and pins it itself, so what
        // is checked here is that the file *uses* it.
        for name in ["online", "present", "possible"] {
            let body = text(&cpu.lookup(name).expect(name));
            assert!(body.ends_with('\n'), "{name} ends in a newline: {body:?}");
            assert!(!body.contains(' '), "{name} has no spaces: {body:?}");
            assert_eq!(body, "0-3\n", "{name} names the machine's four CPUs");
        }
        // `offline` is empty on this machine - nothing is parked - and an empty
        // list is a bare newline, not `0` and not an empty file.
        assert_eq!(text(&cpu.lookup("offline").expect("offline")), "\n");
        // The live half: the registry is narrowed *after* the tree was built,
        // and the next reads follow it. A tree that stored its word at build
        // time reddens here.
        crate::smp::reset();
        crate::smp::install(&[0, 1], 0);
        assert_eq!(
            text(&cpu.lookup("online").expect("online")),
            "0-1\n",
            "the read asks the registry, not the build"
        );
        assert_eq!(
            text(&cpu.lookup("possible").expect("possible")),
            "0-1\n",
            "possible follows the same list"
        );
        // `offline` is `possible & !online`, and this kernel starts every
        // processor it lists, so the difference is empty on both machines -
        // the honest answer, and the one Linux prints when nothing is parked.
        assert_eq!(text(&cpu.lookup("offline").expect("offline")), "\n");
        crate::smp::reset();
    }
}
