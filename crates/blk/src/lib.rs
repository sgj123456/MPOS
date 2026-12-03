#![no_std]

//! The block layer seam.
//!
//! This is its own leaf crate: the whole of it is a *contract*, and a contract
//! is worth a host test. [`BlockDev`] is all a filesystem gets to know about
//! its storage - read and write whole sectors at a byte offset - and everything
//! above it (ext2 now, and whatever filesystems follow) is written against the
//! trait and unit-tested on the host against an in-memory device, while
//! everything below it implements it over real hardware (virtio-pci on x86_64,
//! virtio-mmio on aarch64 later). The crate also holds the two facts that sit
//! at this seam rather than in any driver: the registry that names every disk
//! the kernel has, and the GPT/MBR decode that finds a filesystem on one
//! ([`part`]). As a leaf it cannot name the kernel, so the downward-only rule
//! is a compile error rather than a convention.
//!
//! The contract is deliberately narrow. Calls are synchronous; sector
//! boundaries are the caller's job; and a device error is a panic rather than
//! a return value, because on this kernel a failing disk means the run is over
//! - the milestone gate asserts on the panic message.

extern crate alloc;

pub mod part;

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;

use critical_section::Mutex;

/// The **default** transfer bound: [`BlockDev::max_transfer`] answers with this
/// until a driver says otherwise, and it is the bound the rest of the kernel was
/// written against.
///
/// It is the machine's 4 KiB page, written here rather than read from
/// `mm::PAGE_SIZE` because this crate is a leaf that cannot name the kernel - and
/// because the number belongs beside the contract it bounds, not to the frame
/// allocator that happens to size the same hardware fact.
///
/// A driver whose hardware moves more than a page answers [`BlockDev::max_transfer`]
/// with its own figure; this stays the *floor*, so a driver that says nothing is
/// honest by default. `src/drivers/ahci.rs` is the one that does: its bounce is a
/// list of pages behind a scatter-gather PRDT, so one command carries 128 KiB.
pub const PAGE_SIZE: usize = 4096;

/// One disk the kernel has, named the way userland will name it.
///
/// Everything here except the device itself is a *name*. The kernel's disks are
/// told apart by userland through `/dev`, `/proc/partitions` and
/// `/sys/class/block`, and all three agree on which of them is `vda` because
/// this record says so once.
pub struct Disk {
    /// The name under `/dev`: `vda`, `sda`.
    pub name: String,
    /// The major this name is numbered under - Linux's `VIRTIO_BLK_MAJOR` (254)
    /// for a virtio disk, `SCSI_DISK_MAJOR` (8) for a SATA one. A major is what
    /// tells two drivers' disks apart, so it is a fact about the *driver* and
    /// travels with the disk rather than being derived from the name.
    pub major: u32,
    /// The device-tree prefix this disk and its partitions hang under:
    /// `/devices/virtio/block`, `/devices/ahci/block`. Also a fact about the
    /// driver - a name does not say where its device came from, and a kernel
    /// that guessed would file a SATA disk under the virtio tree.
    pub devpath: &'static str,
    pub dev: Arc<dyn BlockDev>,
}

/// Every disk the kernel has brought up, in the order it found them. The first
/// is the boot disk, whose partitions the early userland mounts.
///
/// A list rather than one slot because this kernel can have more than one disk:
/// the paravirtual block device is what the image builder attaches, and a real
/// SATA controller is what a second driver is for. Nothing above this cares
/// which came first except the boot path, which asks for the boot disk by name.
static DISKS: Mutex<RefCell<Vec<Disk>>> = Mutex::new(RefCell::new(Vec::new()));

/// Record a disk the kernel has, under the name, number and tree position its
/// driver gives it. Called once per disk, by the driver that brought it up.
///
/// The name is asserted unique because it is what userland *opens*: two disks
/// answering to `/dev/vda` would be two devices behind one name, which is a
/// worse failure than a boot that stops.
pub fn add_disk(
    name: &str,
    major: u32,
    devpath: &'static str,
    dev: Arc<dyn BlockDev>,
    now_ms: fn() -> u64,
) {
    // The counting wrapper goes on at the door rather than inside any driver:
    // every path to storage passes through a registered `BlockDev`, so this is
    // the one place a count can be taken without touching a trait Linux owns.
    let counted = Counted::new(name, dev.clone(), now_ms);
    // Each partition gets a counter of its own as well, because Linux numbers a
    // partition as its own block device: a line in `/proc/diskstats` per name
    // is what a reader of that file parses, and the disk's total is not its
    // partition's answer. The window is made here so the devfs node and the
    // counter are the same object - a partition whose `/dev` node bypassed the
    // counter would show zeros for every read userland ever made.
    let windows: Vec<Arc<Counted>> = part::partitions(dev.as_ref())
        .iter()
        .enumerate()
        .map(|(index, &(start, sectors))| {
            let name = alloc::format!("{name}{}", index + 1);
            // The window reads through the *counted* disk, not the raw
            // device: a partition's transfer is the disk's transfer too, and
            // Linux's disk row counts it. A window over the raw device moved
            // only the partition's row, so a root mounted from `/dev/vda2`
            // left the disk's counters at zero (measured on the aarch64 arm:
            // `t-diskbench`'s boot-disk cold pass read 21 504 blocks and the
            // disk row said `bootcold=0`).
            Counted::new(
                &name,
                Arc::new(part::Window::new(counted.clone(), start, sectors)),
                now_ms,
            )
        })
        .collect();
    critical_section::with(|cs| {
        let mut disks = DISKS.borrow(cs).borrow_mut();
        assert!(
            !disks.iter().any(|disk| disk.name == name),
            "disk {name} was added twice"
        );
        disks.push(Disk {
            name: String::from(name),
            major,
            devpath,
            dev: counted.clone(),
        });
        COUNTED.borrow(cs).borrow_mut().push(counted);
        let mut parts = PARTITIONS.borrow(cs).borrow_mut();
        for (index, window) in windows.into_iter().enumerate() {
            parts.push((String::from(name), major, (index + 1) as u32, window));
        }
    });
}

/// One partition's counted window: the device `/dev/<disk><n>` must hand out so
/// the partition's counters are the ones userland's I/O moves.
pub fn partition_window(disk: &str, minor: u32) -> Option<Arc<dyn BlockDev>> {
    critical_section::with(|cs| {
        PARTITIONS
            .borrow(cs)
            .borrow()
            .iter()
            .find(|(owner, _, m, _)| owner == disk && *m == minor)
            .map(|(_, _, _, dev)| dev.clone() as Arc<dyn BlockDev>)
    })
}

// A `type` alias here would hide the `Mutex<RefCell<..>>` this tree's shared
// state is *always* spelled with (AGENTS.md §3, "Never `spin::Mutex`"), which
// is the one thing a reader of a `static` must not have to go and look up.
#[allow(clippy::type_complexity)]
/// Every partition's counter, in registration order: `(disk, major, minor,
/// counted)`.
static PARTITIONS: Mutex<RefCell<Vec<(String, u32, u32, Arc<Counted>)>>> =
    Mutex::new(RefCell::new(Vec::new()));

/// What one block device has done, in the numbers `/proc/diskstats` prints.
///
/// The unit is Linux's: calls, not bytes, for the call counters; 512-byte
/// sectors for the sector counters; milliseconds for the times. What is not
/// here is what this kernel cannot say: nothing merges requests (so the merged
/// columns are always zero) and nothing discards (so the discard group is),
/// which is a divergence a reader sees rather than a number invented for it.
pub struct Counters {
    pub reads: u64,
    pub sectors_read: u64,
    pub ms_reading: u64,
    pub writes: u64,
    pub sectors_written: u64,
    pub ms_writing: u64,
    pub in_flight: u64,
    pub ms_doing_io: u64,
    pub flushes: u64,
    pub ms_flushing: u64,
}

impl Counted {
    pub fn counters(&self) -> Counters {
        use core::sync::atomic::Ordering::Relaxed;
        Counters {
            reads: self.reads.load(Relaxed),
            sectors_read: self.sectors_read.load(Relaxed),
            ms_reading: self.ms_reading.load(Relaxed),
            writes: self.writes.load(Relaxed),
            sectors_written: self.sectors_written.load(Relaxed),
            ms_writing: self.ms_writing.load(Relaxed),
            in_flight: u64::from(self.inner.busy()),
            ms_doing_io: self.ms_doing_io.load(Relaxed),
            flushes: self.flushes.load(Relaxed),
            ms_flushing: self.ms_flushing.load(Relaxed),
        }
    }
}

/// One block device as `/proc/diskstats` sees it: a name, a number, and what it
/// has done.
pub struct DeviceStats {
    pub name: String,
    pub major: u32,
    pub minor: u32,
    pub counters: Counters,
}

/// Every block device the kernel counts - each disk, then each partition - with
/// its numbers taken at one moment.
pub fn stats() -> Vec<DeviceStats> {
    critical_section::with(|cs| {
        let mut out: Vec<DeviceStats> = DISKS
            .borrow(cs)
            .borrow()
            .iter()
            .zip(COUNTED.borrow(cs).borrow().iter())
            .map(|(disk, counted)| DeviceStats {
                name: disk.name.clone(),
                major: disk.major,
                minor: 0,
                counters: counted.counters(),
            })
            .collect();
        for (_, major, minor, counted) in PARTITIONS.borrow(cs).borrow().iter() {
            out.push(DeviceStats {
                name: counted.name.clone(),
                major: *major,
                minor: *minor,
                counters: counted.counters(),
            });
        }
        out
    })
}

/// Sectors in a transfer: the block layer's unit is 512 bytes, and a partial
/// tail counts as one (Linux's `bio_sectors` rounds up too).
fn sectors_of(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(512)
}

/// The disks the kernel has, for the callers that name them to userland: the
/// devfs builder, `/proc/partitions` and `/sys/class/block`.
pub fn disks() -> Vec<Disk> {
    critical_section::with(|cs| DISKS.borrow(cs).borrow().iter().map(clone_disk).collect())
}

fn clone_disk(disk: &Disk) -> Disk {
    Disk {
        name: disk.name.clone(),
        major: disk.major,
        devpath: disk.devpath,
        dev: disk.dev.clone(),
    }
}

/// The disk the kernel booted from: the first one brought up. The boot path
/// looking for its data partition asks here rather than keeping its own copy.
pub fn raw_disk() -> Option<Arc<dyn BlockDev>> {
    critical_section::with(|cs| {
        DISKS
            .borrow(cs)
            .borrow()
            .first()
            .map(|disk| disk.dev.clone())
    })
}

pub trait BlockDev: Send + Sync {
    /// Device capacity, in 512-byte sectors.
    fn capacity_sectors(&self) -> u64;

    /// Read whole sectors into `buf`. The offset and length are multiples of
    /// 512, and `buf` is at most [`BlockDev::max_transfer`] bytes.
    fn read_at(&self, offset: u64, buf: &mut [u8]);

    /// Write whole sectors from `buf`, under the same contract as [`read_at`].
    fn write_at(&self, offset: u64, buf: &[u8]);

    /// The largest buffer this device moves in **one transfer**: how wide a
    /// call may be and still be one command rather than several.
    ///
    /// The default is [`PAGE_SIZE`], which is the bound the rest of the kernel
    /// was written against and the one a driver that says nothing keeps - so a
    /// new driver is honest by default rather than flattered. A driver whose
    /// hardware really moves more answers with its own figure, and the number
    /// it answers is a promise about *one command*: a caller (the block cache,
    /// `vfs/ext4/cache.rs`) hands it a whole contiguous run of blocks precisely
    /// so the device does one transfer for the run, and a driver that split the
    /// run internally would make `Counted`'s "one call is one transfer" a lie.
    fn max_transfer(&self) -> usize {
        PAGE_SIZE
    }

    /// Whether a transfer on this device waits with interrupts **enabled**
    /// (parks on a completion line, say) instead of holding them off while it
    /// polls.
    ///
    /// This is the question `drivers::kunit`'s "what a read costs the clock"
    /// asks, and it is the *transport's* answer, not a caller's: the virtio
    /// transports wait by parking, while a polled transport (AHCI, NVMe) keeps
    /// its port inside one critical section for the command's whole latency -
    /// which is deliberate for their register sequences and is why a masked
    /// window on such a disk is reported rather than called a defect. A driver
    /// that says nothing is polled, so the claim is not made about it.
    fn waits_unmasked(&self) -> bool {
        false
    }

    /// Ask the device to push whatever it has cached to stable media. A
    /// filesystem that promises a commit point - a journal, or even just
    /// "these bytes are on the disk" - says this between the writes whose
    /// order it needs remembered. `false` means the device has no such
    /// concept, and the caller keeps the ordering guarantees the transport
    /// happens to give it; `true` is the answer from a device that either
    /// caches nothing (RAM) or has now flushed what it cached.
    fn flush(&self) -> bool {
        true
    }

    /// Whether the device is **moving a request right now**, held by a tenant
    /// that is still alive.
    ///
    /// This is what `/proc/diskstats`'s in-flight field asks, and it is not a
    /// task-side count: a task killed between handing a request to its transport
    /// and collecting it never returns to decrement anything, and the sweep's
    /// `t-diskstats` read one such abandoned transfer as "something is in
    /// flight" for the rest of the boot (aarch64, 2026-12-01). A driver that
    /// parks on a mailbox answers with the mailbox's claim, which the claim
    /// reclaim turns false once its holder dies; a synchronous driver says
    /// nothing, and `false` is the truth about it at any moment a reader can
    /// look.
    fn busy(&self) -> bool {
        false
    }
}

/// Whether `va..va + len` is a **direct-map run**: one range of the machine's
/// direct map, which is the condition a driver has to meet before it hands a
/// whole buffer to its transport as a single descriptor.
///
/// The virtio transports are the caller, and the reason is theirs: the crate
/// describes a request's data with one descriptor per buffer slice and one
/// physical address per descriptor, and this kernel's `Hal::share` answers that
/// address with `va - hhdm` - a subtraction. So the buffer such a driver may
/// hand over whole is not merely "contiguous": every page of it has to be the
/// page the direct map puts at that address, or the subtraction points the
/// device at something else entirely.
///
/// That is a fact about the active page tables, so a walk answers it and a
/// pointer comparison cannot: `ptr >= hhdm_offset()` accepts a kernel-image or
/// MMIO-window address, which lives in the kernel half but *not* at the
/// direct-map offset. `translate` is the machine's own walk - the physical
/// address a page maps to and whether it is user-accessible - or `None` when
/// the page is not mapped at all. A user-accessible page is refused even when it
/// happens to translate to the right run: userland may write it while the device
/// does, which no caller of [`BlockDev::read_at`] promises against.
///
/// An empty range is trivially one, which is what the vacuous answer should be:
/// it is the transport's own business to refuse a zero-length request.
pub fn direct_map_run(
    hhdm: usize,
    va: usize,
    len: usize,
    mut translate: impl FnMut(usize) -> Option<(usize, bool)>,
) -> bool {
    let end = va.saturating_add(len);
    let mut page = va & !(PAGE_SIZE - 1);
    while page < end {
        match translate(page) {
            Some((phys, false)) if page.checked_sub(hhdm) == Some(phys) => {}
            _ => return false,
        }
        page = page.saturating_add(PAGE_SIZE);
    }
    true
}

/// Reads and writes counted, per disk.
///
/// §10.5's instrument needs one number the machine can answer: *how many
/// accesses did this workload make the device do*. The cache tests already
/// measure exactly that against a mock (`ext4/cache.rs`'s `Counting`), and a
/// mock cannot say anything about pipelining or a real driver's cost - so the
/// same count has to exist over the real device. The seam is where it goes:
/// every path to storage - ext4's cache miss, a partition window, a `dd` on
/// `/dev/sda` - passes through a `BlockDev`, so wrapping the registered device
/// counts everything above without any of them knowing.
///
/// The reads are **calls**, not bytes: one call is one transfer the driver
/// issues, which is the quantity a cache policy and a future readahead change
/// move. It is also why the unit is honest across the window - a partition's
/// counters are its own calls, and the disk's total stays the disk's because
/// the window wraps the *counted* device below it.
///
/// Plain `Relaxed` atomics: the count is read by a measurement, never used to
/// decide anything, and an access lost to a race between two cores' increments
/// would change a measured total by one - which is noise a uniprocessor kernel
/// does not even produce.
pub struct Counted {
    inner: Arc<dyn BlockDev>,
    reads: core::sync::atomic::AtomicU64,
    writes: core::sync::atomic::AtomicU64,
    sectors_read: core::sync::atomic::AtomicU64,
    sectors_written: core::sync::atomic::AtomicU64,
    ms_reading: core::sync::atomic::AtomicU64,
    ms_writing: core::sync::atomic::AtomicU64,
    ms_doing_io: core::sync::atomic::AtomicU64,
    flushes: core::sync::atomic::AtomicU64,
    ms_flushing: core::sync::atomic::AtomicU64,
    /// Milliseconds since boot, supplied by the kernel because a leaf crate
    /// cannot read a clock (the crate is host-testable and the clock is a
    /// machine's). A host test hands it a fake.
    now_ms: fn() -> u64,
    name: String,
}

impl Counted {
    pub fn new(name: &str, inner: Arc<dyn BlockDev>, now_ms: fn() -> u64) -> Arc<Counted> {
        use core::sync::atomic::AtomicU64;
        Arc::new(Counted {
            inner,
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            sectors_read: AtomicU64::new(0),
            sectors_written: AtomicU64::new(0),
            ms_reading: AtomicU64::new(0),
            ms_writing: AtomicU64::new(0),
            ms_doing_io: AtomicU64::new(0),
            flushes: AtomicU64::new(0),
            ms_flushing: AtomicU64::new(0),
            now_ms,
            name: String::from(name),
        })
    }

    pub fn reads(&self) -> u64 {
        self.reads.load(core::sync::atomic::Ordering::Relaxed)
    }

    pub fn writes(&self) -> u64 {
        self.writes.load(core::sync::atomic::Ordering::Relaxed)
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl BlockDev for Counted {
    fn capacity_sectors(&self) -> u64 {
        self.inner.capacity_sectors()
    }

    fn busy(&self) -> bool {
        self.inner.busy()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) {
        use core::sync::atomic::Ordering::Relaxed;
        self.reads.fetch_add(1, Relaxed);
        self.sectors_read.fetch_add(sectors_of(buf.len()), Relaxed);
        let start = (self.now_ms)();
        self.inner.read_at(offset, buf);
        self.ms_reading
            .fetch_add((self.now_ms)().saturating_sub(start), Relaxed);
        self.ms_doing_io
            .fetch_add((self.now_ms)().saturating_sub(start), Relaxed);
    }

    fn write_at(&self, offset: u64, buf: &[u8]) {
        use core::sync::atomic::Ordering::Relaxed;
        self.writes.fetch_add(1, Relaxed);
        self.sectors_written
            .fetch_add(sectors_of(buf.len()), Relaxed);
        let start = (self.now_ms)();
        self.inner.write_at(offset, buf);
        self.ms_writing
            .fetch_add((self.now_ms)().saturating_sub(start), Relaxed);
        self.ms_doing_io
            .fetch_add((self.now_ms)().saturating_sub(start), Relaxed);
    }

    fn flush(&self) -> bool {
        use core::sync::atomic::Ordering::Relaxed;
        self.flushes.fetch_add(1, Relaxed);
        let start = (self.now_ms)();
        let ok = self.inner.flush();
        self.ms_flushing
            .fetch_add((self.now_ms)().saturating_sub(start), Relaxed);
        ok
    }

    /// Forwarded, and **this wrapper is the one that hid the width**: the first
    /// gate run of §10.5's wide transfer measured nothing at all, because the
    /// chain a mounted filesystem sees is `Window → Counted → driver` and only
    /// the window was forwarding. The counter is a wrapper like any other and a
    /// wrapper that answers the default narrows the disk behind it - which for
    /// this instrument is the whole measurement, since the counted device *is*
    /// the one the numbers come from.
    fn max_transfer(&self) -> usize {
        self.inner.max_transfer()
    }

    fn waits_unmasked(&self) -> bool {
        self.inner.waits_unmasked()
    }
}

/// Every registered disk's counting wrapper, in registration order.
///
/// [`add_disk`] wraps each device on the way in, so this always covers the
/// whole set, and the only readers are the door that reports the counts
/// (`uname(2)`'s private `release` word - see `abi::DISKSTAT_OSRELEASE_MAGIC`)
/// and a host test checking the shape.
static COUNTED: Mutex<RefCell<Vec<Arc<Counted>>>> = Mutex::new(RefCell::new(Vec::new()));

/// The disks the kernel has, with their counters: `(name, reads, writes)`, in
/// registration order.
pub fn io_stats() -> Vec<(String, u64, u64)> {
    critical_section::with(|cs| {
        COUNTED
            .borrow(cs)
            .borrow()
            .iter()
            .map(|disk| (disk.name.clone(), disk.reads(), disk.writes()))
            .collect()
    })
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;

    /// A clock that never moves: the shape tests do not claim any time passed.
    fn zero_ms() -> u64 {
        0
    }

    /// A clock that moves ten milliseconds per look, so a test can say the
    /// millisecond columns are the clock's and not a constant.
    fn stepping_ms() -> u64 {
        static STEP: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
        STEP.fetch_add(10, core::sync::atomic::Ordering::Relaxed)
    }

    /// A partition's transfer is the disk's transfer: a window built over the
    /// *counted* wrapper moves both rows, which is what makes a root mounted
    /// from `/dev/vda2` visible in `/dev/vda`'s line. The counterfactual this
    /// pins was measured on the aarch64 sweep arm - a window over the raw device
    /// left the disk's line reading zero while 21 504 blocks crossed it.
    #[test]
    fn a_partitions_transfer_is_the_disks_transfer_too() {
        let plain: Arc<dyn BlockDev> = Plain::new(4096);
        let disk = Counted::new("partda", plain, zero_ms);
        let window: Arc<dyn BlockDev> = Arc::new(part::Window::new(disk.clone(), 8, 16));
        let partition = Counted::new("partda1", window, zero_ms);
        let mut buf = [0u8; 1024];
        partition.read_at(0, &mut buf);
        assert_eq!(partition.counters().reads, 1);
        assert_eq!(partition.counters().sectors_read, 2);
        assert_eq!(
            disk.counters().reads,
            1,
            "the disk's line did not see its partition's read"
        );
        assert_eq!(disk.counters().sectors_read, 2);
    }

    /// In flight is the device's own answer, not a counter the caller keeps.
    ///
    /// The counterfactual is the aarch64 sweep of 2026-12-01: a task killed
    /// between submitting a transfer and collecting it left a task-side count at
    /// one for the rest of the boot, so `/proc/diskstats` told `t-diskstats`
    /// "something is in flight at rest". The device that is still moving a
    /// request says so; the one that has finished says so.
    #[test]
    fn a_device_still_moving_a_request_reports_one_in_flight() {
        struct Moving(core::sync::atomic::AtomicBool);
        impl BlockDev for Moving {
            fn capacity_sectors(&self) -> u64 {
                8
            }
            fn read_at(&self, _offset: u64, _buf: &mut [u8]) {
                self.0.store(true, core::sync::atomic::Ordering::Relaxed);
            }
            fn write_at(&self, _offset: u64, _buf: &[u8]) {}
            fn busy(&self) -> bool {
                self.0.load(core::sync::atomic::Ordering::Relaxed)
            }
        }
        let dev = Arc::new(Moving(core::sync::atomic::AtomicBool::new(false)));
        let counted = Counted::new("movedb", dev.clone(), zero_ms);
        assert_eq!(counted.counters().in_flight, 0, "a quiet device has none");
        let mut buf = [0u8; 512];
        counted.read_at(0, &mut buf);
        assert_eq!(
            counted.counters().in_flight,
            1,
            "the device says it is still moving the request"
        );
        dev.0.store(false, core::sync::atomic::Ordering::Relaxed);
        assert_eq!(counted.counters().in_flight, 0, "and it lets go");
    }

    /// The numbering `/proc/diskstats` reads: calls, sectors, ms, in-flight and
    /// flushes, each moved by a real transfer and each equal to what the wrapper
    /// counted rather than to what a mock said.
    #[test]
    fn a_transfer_moves_the_numbers_diskstats_prints() {
        let plain = Plain::new(4096);
        let plain_dev: Arc<dyn BlockDev> = plain.clone();
        let counted = Counted::new("statdb", plain_dev, stepping_ms);
        let mut buf = [0u8; 1024];
        counted.read_at(0, &mut buf);
        let after_read = counted.counters();
        assert_eq!(after_read.reads, 1);
        assert_eq!(after_read.sectors_read, 2, "1024 bytes is two sectors");
        assert_eq!(after_read.in_flight, 0, "a finished read is not in flight");
        assert!(after_read.ms_reading > 0, "the clock moved while it ran");
        counted.write_at(0, &buf);
        let after_write = counted.counters();
        assert_eq!(after_write.writes, 1);
        assert_eq!(after_write.sectors_written, 2);
        assert_eq!(
            after_write.merges(),
            0,
            "nothing here merges two requests into one"
        );
        counted.flush();
        assert_eq!(counted.counters().flushes, 1);
    }

    impl Counters {
        /// The merged columns are always zero here: nothing in this block layer
        /// merges two requests, which is a fact the file reports rather than an
        /// untracked number.
        fn merges(&self) -> u64 {
            0
        }
    }

    /// A device that remembers nothing and counts nothing of its own - the
    /// thing under the wrapper, so every count asserted below is the
    /// wrapper's and none of it is inherited from a mock that agrees to be
    /// measured.
    struct Plain {
        sectors: u64,
        touched: core::sync::atomic::AtomicU64,
    }

    impl BlockDev for Plain {
        fn capacity_sectors(&self) -> u64 {
            self.sectors
        }
        fn read_at(&self, _offset: u64, buf: &mut [u8]) {
            self.touched
                .fetch_add(buf.len() as u64, core::sync::atomic::Ordering::Relaxed);
        }
        fn write_at(&self, _offset: u64, buf: &[u8]) {
            self.touched
                .fetch_add(buf.len() as u64, core::sync::atomic::Ordering::Relaxed);
        }
    }

    impl Plain {
        fn new(sectors: u64) -> Arc<Plain> {
            Arc::new(Plain {
                sectors,
                touched: core::sync::atomic::AtomicU64::new(0),
            })
        }
        fn touched(&self) -> u64 {
            self.touched.load(core::sync::atomic::Ordering::Relaxed)
        }
    }

    /// The counterfactual for §10.5's instrument: without the wrapper, no
    /// count moves; with it, each call moves exactly one, and the bytes still
    /// reach the device underneath. A `Counted` that forgot to forward, or
    /// counted the *bytes* instead of the calls, fails here - and a sweep that
    /// reported a constant zero would otherwise pass every claim t-diskbench
    /// makes about "the warm pass reads less than the cold one", because zero
    /// is less than everything.
    #[test]
    fn the_wrapper_counts_calls_and_forwards_every_access() {
        let plain = Plain::new(2048);
        let counted = Counted::new("testda", plain.clone(), zero_ms);

        counted.read_at(0, &mut [0u8; 512]);
        counted.read_at(512, &mut [0u8; 512]);
        counted.write_at(1024, &[7u8; 512]);

        assert_eq!(counted.reads(), 2, "two reads counted");
        assert_eq!(counted.writes(), 1, "one write counted");
        assert_eq!(plain.touched(), 1536, "the device underneath saw the bytes");
        assert_eq!(counted.capacity_sectors(), 2048, "capacity forwarded");
    }

    /// A driver that says nothing moves one page per call, and that default is a
    /// promise the callers rest on: `vfs/ext4/cache.rs` asks the device how wide
    /// a run it will load in one transfer, and a driver that never overrode
    /// [`BlockDev::max_transfer`] must be answered with the bound the kernel was
    /// written against rather than with an optimistic figure.
    #[test]
    fn a_driver_that_says_nothing_moves_one_page() {
        let plain = Plain::new(2048);
        assert_eq!(plain.max_transfer(), PAGE_SIZE);
        assert_eq!(
            Counted::new("testdb", plain, zero_ms).max_transfer(),
            PAGE_SIZE
        );
    }

    /// ...and a driver that *does* say something has it forwarded through both
    /// wrappers a mounted filesystem stands behind. This is the pin for the
    /// mistake the first measurement found: `Counted` did not forward, so the
    /// chain `Window → Counted → driver` answered the default for a disk that had
    /// promised 128 KiB, and §10.5's wide transfer changed no number at all.
    #[test]
    fn the_wrappers_forward_the_width_the_driver_promised() {
        struct Wide;
        impl BlockDev for Wide {
            fn capacity_sectors(&self) -> u64 {
                2048
            }
            fn read_at(&self, _offset: u64, buf: &mut [u8]) {
                buf.fill(0);
            }
            fn write_at(&self, _offset: u64, _buf: &[u8]) {}
            fn max_transfer(&self) -> usize {
                4 * PAGE_SIZE
            }
        }
        assert_eq!(Wide.max_transfer(), 4 * PAGE_SIZE);
        assert_eq!(
            Counted::new("testdc", Arc::new(Wide), zero_ms).max_transfer(),
            4 * PAGE_SIZE
        );
    }

    /// A window over a counted device does not double-count and does not
    /// hide: the partition's own accesses are the disk's accesses, which is
    /// what keeps the disk total honest when userland opens `/dev/sda1`.
    #[test]
    fn a_window_over_a_counted_device_shares_the_count() {
        let counted = Counted::new("testdb", Plain::new(4096), zero_ms);
        let win = part::Window::new(counted.clone(), 8, 16);
        win.read_at(0, &mut [0u8; 512]);
        assert_eq!(counted.reads(), 1, "the window's read reached the disk");
    }

    /// The direct-map run test, in the shape the virtio transports use it: a
    /// page table that is *only* the direct map answers yes for any range, and
    /// the walk reads every page of it rather than the first.
    #[test]
    fn a_direct_map_range_is_one_run_the_device_can_be_handed() {
        const HHDM: usize = 0xffff_8000_0000_0000;
        // The identity the direct map is: every page maps to itself minus the
        // offset. Counted, so "it read the whole buffer" is an assertion and
        // not a hope.
        let walked = core::cell::Cell::new(0usize);
        let direct = |va: usize| {
            walked.set(walked.get() + 1);
            va.checked_sub(HHDM).map(|phys| (phys, false))
        };

        assert!(direct_map_run(HHDM, HHDM, 512, direct));
        assert_eq!(walked.get(), 1, "a 512-byte buffer is one page");

        // Four pages, starting mid-page: the walk covers page boundaries from
        // the buffer's own first page, and the offset inside it does not change
        // which pages those are.
        walked.set(0);
        assert!(direct_map_run(
            HHDM,
            HHDM + 3 * PAGE_SIZE + 100,
            4 * PAGE_SIZE,
            direct
        ));
        assert_eq!(
            walked.get(),
            5,
            "the pages the range touches, not its length"
        );

        assert!(direct_map_run(HHDM, HHDM, 0, |_| unreachable!()));
    }

    /// ...and each of the three ways a range can fail, because each is a real
    /// caller: a kernel-half mapping that is *not* the direct map (the address
    /// the old `ptr >= hhdm_offset()` test accepted), a page userland can write,
    /// and a hole. The last one is why the walk may not stop at the first page.
    #[test]
    fn a_range_that_is_not_the_direct_map_is_refused() {
        const HHDM: usize = 0xffff_8000_0000_0000;
        let direct = |va: usize| va.checked_sub(HHDM).map(|phys| (phys, false));

        // An MMIO window or the kernel image: mapped in the kernel half, above
        // the offset, and at a physical address the subtraction would get wrong.
        let elsewhere = HHDM + 2 * PAGE_SIZE;
        assert!(elsewhere >= HHDM, "the old test called this DMA-safe");
        assert!(!direct_map_run(HHDM, elsewhere, 512, |_| Some((
            0x4000_0000,
            false
        ))));

        // A user page: reachable, right run, and refused - userland may write it
        // while the device does.
        assert!(!direct_map_run(HHDM, HHDM, 512, |_| Some((0, true))));

        // The hole in the *last* page of a four-page buffer: the first three
        // answer, and the fourth must still be read.
        assert!(!direct_map_run(HHDM, HHDM, 4 * PAGE_SIZE, |va| {
            if va == HHDM + 3 * PAGE_SIZE {
                None
            } else {
                direct(va)
            }
        }));
    }
}
