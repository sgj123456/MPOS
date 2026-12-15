//! virtio-blk, through the `virtio-drivers` crate.
//!
//! This used to be a hand-written legacy driver: an I/O-port BAR, three
//! descriptors per request, and a spin on the used ring. It is not any more -
//! the crate brings its own VirtIO 1.0 implementation, with the queue
//! machinery, the feature negotiation and the configuration parsing that a
//! driver has to get right before a single sector can move.
//!
//! What is left here is the part that could not be replaced: which device this
//! kernel talks to, and [`BlockDev`], the interface the rest of the kernel
//! reaches it through. Requests still go one at a time - the crate could queue
//! more, nothing above this asks, and a filesystem that sees a synchronous
//! device cannot tell the difference.

use alloc::sync::Arc;

use virtio_drivers::device::blk::{BlkReq, BlkResp, VirtIOBlk};
use virtio_drivers::transport::pci::PciTransport;
use virtio_drivers::transport::pci::bus::DeviceFunction;

use crate::blk::BlockDev;
use crate::drivers::pci;

use super::blk_irq;
use super::hal::{HalImpl, pci_root};

const VENDOR_VIRTIO: u16 = 0x1af4;
/// QEMU hands us the transitional device, which answers the legacy id and
/// carries the modern capabilities alongside the legacy registers - and it is
/// the capabilities the transport below reads.
const DEVICE_BLK: u16 = 0x1001;

/// A block, as the device counts them.
const SECTOR: u64 = 512;

/// Sectors a bounce buffer holds. Four of them - 2 KiB - which is what the
/// probing reads that land here actually ask for, and small enough to sit on a
/// 16 KiB kernel stack without a thought.
const BOUNCE_SECTORS: usize = 4;

/// The one thing read and write disagree on - who owns the buffer's
/// mutability - carried with the buffer, so the transfer path holds both
/// directions without casting away a `const` (which is undefined behavior,
/// not a shortcut).
enum Xfer<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}
/// Whether a completion interrupt was armed at bring-up.
static IRQ_ARMED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Whether a transfer to this driver will **park** rather than spin to its
/// completion.
///
/// Both halves are needed: a transport with no armed line has nothing to wake
/// a parked task, and the boot context (the self-test's `Arch` phase) has no
/// task to park at all. Where either is missing the driver takes the
/// synchronous call on purpose, so a mask measured there is the shape of the
/// call and not a defect — a case that measures the mask has to ask this
/// before it judges one (`src/drivers/kunit.rs`'s clock case does).
pub fn parks() -> bool {
    IRQ_ARMED.load(core::sync::atomic::Ordering::Acquire)
        && crate::sched::started()
        // A task is what a park *is*: the boot context and the scheduler's own
        // loop between two tasks have no task to put back on the queue, so the
        // wait degrades to a masked spin there. `started()` alone said yes for
        // both, which is why the self-test's boot-context read was judged
        // against a premise it did not meet (measured: `vda` held the machine
        // for 6 ticks with 28 ms masked, `docs/notes/` §10.5).
        && crate::sched::in_task()
}

/// How long a parked transfer waits for the wire before polling the ring
/// once: four milliseconds, one tick — a lost line, not a slow device. Named
/// against the clock the park answers (§6.24's rule), the same figure and
/// reason the MMIO driver's wait carries.
const WAIT_NS: u64 = 4_000_000;
/// How long the completion may take to reach the used ring after the mailbox
/// said it did. One second is generous for a device that has already started
/// the transfer; past that the wire is not slow, it is broken.
const LOST_NS: u64 = 1_000_000_000;

pub struct VirtioBlk {
    /// The device, behind a lock: a request needs the crate's `&mut`, and
    /// [`BlockDev`] hands out `&self` because a filesystem takes the whole
    /// device and shares it with everyone it mounts it for.
    device: crate::sync::spin::Locked<VirtIOBlk<HalImpl, PciTransport>>,
    sectors: u64,
}

impl VirtioBlk {
    /// Whether the device can be handed the whole of `buf` as one descriptor.
    ///
    /// [`super::device_reaches`] is the walk; this is the driver asking it. What
    /// it replaced was `ptr >= mm::hhdm_offset()`, and that is a *necessary*
    /// condition rather than a sufficient one: an MMIO window or the kernel
    /// image is mapped in the kernel half and above the offset while *not* being
    /// at it, so `share`'s subtraction would have sent the device to an address
    /// computed from the wrong thing. One page of that class of mistake is a
    /// page; a 128 KiB run of it is a disk's worth of wrong bytes, which is why
    /// the answer is the page tables' and not the pointer's.
    fn reaches(buf: &[u8]) -> bool {
        super::device_reaches(buf)
    }

    /// Move `buf.len()` bytes at `offset` through the device, in pieces no
    /// larger than the bounce buffer, for a caller whose buffer it cannot be
    /// handed.
    ///
    /// The bounce is a kernel stack array, and that is what makes it a legal
    /// transfer at all: the stack is frames the direct map reaches, and one run
    /// of them for the same reason every other kernel buffer is (see
    /// [`super::device_reaches`]). The syscalls are the callers this exists for:
    /// `read`, `readv` and `pread64` pass the caller's pointer straight down, and
    /// a block *device* is read with no filesystem in between to break the fall -
    /// and the 2 KiB piece is small enough to sit on a 16 KiB kernel stack
    /// without a thought.
    fn read_at_bounced(&self, offset: u64, buf: &mut [u8]) {
        let mut bounce = [0u8; SECTOR as usize * BOUNCE_SECTORS];
        let mut done = 0;
        while done < buf.len() {
            let chunk = (buf.len() - done).min(bounce.len());
            self.read_dma(offset + done as u64, &mut bounce[..chunk]);
            buf[done..done + chunk].copy_from_slice(&bounce[..chunk]);
            done += chunk;
        }
    }

    /// The other direction of [`Self::read_at_bounced`], for the same callers and
    /// with the same bounce.
    fn write_at_bounced(&self, offset: u64, buf: &[u8]) {
        let mut bounce = [0u8; SECTOR as usize * BOUNCE_SECTORS];
        let mut done = 0;
        while done < buf.len() {
            let chunk = (buf.len() - done).min(bounce.len());
            bounce[..chunk].copy_from_slice(&buf[done..done + chunk]);
            self.write_dma(offset + done as u64, &bounce[..chunk]);
            done += chunk;
        }
    }

    fn read_dma(&self, offset: u64, buf: &mut [u8]) {
        self.transfer((offset / SECTOR) as usize, Xfer::Read(buf));
    }

    fn write_dma(&self, offset: u64, buf: &[u8]) {
        self.transfer((offset / SECTOR) as usize, Xfer::Write(buf));
    }

    /// Claim the device's one in-flight slot, parking on the claim until the
    /// living holder retires it. Used by transfers and by the synchronous
    /// `flush`, which submits its own descriptor chain to the same queue and
    /// therefore must not run beside a parked transfer.
    fn claim(&self) -> crate::sched::TaskId {
        let me = crate::sched::current();
        while !blk_irq::begin_request(me) {
            if blk_irq::wait_for_device(me) {
                let deadline = crate::hal::since_boot_nanos() + WAIT_NS;
                crate::sched::block_until_uninterruptible_until(11, || !blk_irq::busy(), deadline);
            }
        }
        me
    }

    /// One transfer: claim the device, submit non-blocking, and **park the
    /// task** until the completion interrupt answers.
    ///
    /// The two earlier shapes are this file's history: the crate's synchronous
    /// call spun masked for the device's whole latency (§10.5's mask), and the
    /// first interrupt-driven cut waited by polling unmasked — because the
    /// block layer's callers held the ext4 cache's borrow across the call, and
    /// a parked task let a second walk into it (`RefCell already borrowed`,
    /// measured). The cache parks holding nothing now, so the wait is the
    /// scheduler's again: a parked transfer costs the machine nothing but the
    /// descriptors, and every other task runs for the device's latency.
    ///
    /// The park is [`block_until_uninterruptible`]: the request and response
    /// records sit on this frame and the device's descriptors name them, so a
    /// fatal signal must not end the wait from inside it. A deadline answers
    /// only a *lost wire* — one poll of the used ring per period, the old
    /// shape's recovery, not a slow device's clock. Boot context has no task
    /// to park, and a transport without a line has nothing to wait for: both
    /// keep the synchronous call.
    fn transfer(&self, block: usize, mut xfer: Xfer<'_>) {
        if !parks() {
            self.transfer_sync(block, xfer);
            return;
        }
        let me = self.claim();

        let mut req = BlkReq::default();
        let mut resp = BlkResp::default();
        // Submit under the device lock and the critical section, and leave
        // both before waiting: the interrupt that answers never needs the
        // device, so a parked reader holding neither is what lets the handler
        // run at all. The mailbox was cleared with the claim. The claim is
        // also what lets the drain below run: it proves any completed entry
        // already in the ring has no living owner, and ours is submitted
        // behind a clean head.
        let token = self.device.with_mut(|device| {
            super::drain_abandoned(device);
            // SAFETY: the buffers are borrowed by the device from here until
            // the matching `complete_*` below; this task parks inside the call
            // holding neither reference, which is the crate's own contract.
            let result = match &mut xfer {
                Xfer::Read(buf) => unsafe {
                    device.read_blocks_nb(block, &mut req, buf, &mut resp)
                },
                Xfer::Write(buf) => unsafe {
                    device.write_blocks_nb(block, &mut req, buf, &mut resp)
                },
            };
            result.ok()
        });
        let Some(token) = token else {
            // The ring was full: nothing is in flight, so the synchronous call
            // cannot collide with a parked one. It retires the request by
            // polling, the way this driver always did, and only then is the
            // claim worth releasing.
            self.transfer_sync(block, xfer);
            blk_irq::finish_request();
            return;
        };
        super::note_blk_submit(token, me);
        super::note_count_submit();
        // From here to the retire is this transfer's wait, and its duration is
        // what separates a wire that lost its wake (`WAIT_NS`, recovered by the
        // poll) from a stall (`docs/notes/` §7.9f's instrument).
        let wait_started = crate::hal::since_boot_nanos();

        // The wait: parked, uninterruptible, ended by the completion
        // interrupt — with one poll per period for a wire that lost the wake.
        let mut deadline = crate::hal::since_boot_nanos() + WAIT_NS;
        let mut foreign_spoken = false;
        while !blk_irq::completed() {
            // A timed park, not `block_until_uninterruptible`: the condition
            // carries a deadline and the park must end at it, or a completion
            // interrupt that never arrives is a task asleep for ever - which is
            // exactly what the poll below exists to recover from.
            crate::sched::block_until_uninterruptible_until(4, blk_irq::completed, deadline);
            if blk_irq::completed() {
                break;
            }
            let done = self.device.with_mut(|device| {
                match device.peek_used() {
                    // The wire lost the wake but the work is done: mark the
                    // mailbox and finish now.
                    Some(head) if head == token => {
                        blk_irq::note_polled_completion();
                        true
                    }
                    // A completed entry that is not ours cannot exist under the
                    // claim - the drain at submit cleared the ring, and nothing
                    // else submits while it is held. If one shows up anyway the
                    // invariant this driver rests on has broken, and the wire
                    // says so once rather than letting the transfer spin mute.
                    Some(head) => {
                        if !foreign_spoken {
                            foreign_spoken = true;
                            crate::hal::kernel::print_line(format_args!(
                                "mpos: blk foreign head: me={} token={token} head={head}\n",
                                me.0
                            ));
                        }
                        false
                    }
                    None => false,
                }
            });
            if done {
                break;
            }
            deadline = crate::hal::since_boot_nanos() + WAIT_NS;
        }

        // The flag said the request completed; the used ring has to say so too.
        // That is the same fact read through the same door, but the flag is a
        // mailbox a previous transfer's interrupt can leave behind, so a
        // completion that never reached the ring would otherwise spin here
        // with interrupts on and nothing to wake it - a core that looks alive
        // and is not (2026-12-10, `core 3 irq 3 stuck`, `docs/notes/`
        // §7.24). Waiting on the ring itself, bounded, turns that into a
        // diagnosis instead of a hang.
        let lost = crate::hal::since_boot_nanos() + LOST_NS;
        loop {
            let land = self
                .device
                .with_mut(|device| device.peek_used() == Some(token));
            if land {
                break;
            }
            if crate::hal::since_boot_nanos() > lost {
                crate::hal::kernel::print_line(format_args!(
                    "mpos: blk completion never reached the ring: me={} token={token}\n",
                    me.0
                ));
                panic!("virtio-blk completion lost between the flag and the ring");
            }
            crate::sched::yield_now();
        }
        self.device.with_mut(|device| {
            // SAFETY: the buffers were borrowed by the device at submit and
            // have not been touched since - this task parked inside the call -
            // and the token is this request's own.
            let done = match xfer {
                Xfer::Read(buf) => unsafe {
                    device
                        .complete_read_blocks(token, &req, buf, &mut resp)
                        .is_ok()
                },
                Xfer::Write(buf) => unsafe {
                    device
                        .complete_write_blocks(token, &req, buf, &mut resp)
                        .is_ok()
                },
            };
            if !done {
                panic!("virtio-blk reported a completion error");
            }
        });
        super::note_blk_retire(token);
        super::note_count_retire();
        crate::sched::note_blk_wait(crate::hal::since_boot_nanos().saturating_sub(wait_started));
        blk_irq::finish_request();
    }

    /// The synchronous transfer, exactly as this driver shipped: one masked
    /// spin until the ring answers. Kept for the two callers that cannot park
    /// (boot context, an unarmed line) and for the ring-full fallback.
    ///
    /// The crate's synchronous call waits for *any* used entry and then pops
    /// its own token - so a completed entry already at the head answers
    /// `WrongToken`, and the call leaks its own entry behind it. Under this
    /// caller's claim any head it finds is abandoned by the same proof the
    /// drain carries, so the drain runs first and the pop lands on a clean
    /// ring.
    fn transfer_sync(&self, block: usize, xfer: Xfer<'_>) {
        self.device.with_mut(|device| {
            super::drain_abandoned(device);
            let result = match xfer {
                Xfer::Read(buf) => device.read_blocks(block, buf),
                Xfer::Write(buf) => device.write_blocks(block, buf),
            };
            result.expect("virtio-blk reported a transfer error");
        });
    }
}

impl BlockDev for VirtioBlk {
    fn capacity_sectors(&self) -> u64 {
        self.sectors
    }

    fn busy(&self) -> bool {
        blk_irq::busy()
    }

    /// The width the two virtio transports answer, and why the crate's
    /// one-descriptor-per-buffer shape does not narrow it.
    ///
    /// A descriptor carries a single physical address, and `HalImpl::share`
    /// answers the crate with `virt_to_phys` - a subtraction against the direct
    /// map. So what a wide buffer needs is not contiguity in the abstract but
    /// membership of the direct map, and a kernel buffer is in it by
    /// construction: the direct map is affine, so a range of it is one physical
    /// run, and the heap hands every allocation past the slab's largest class out
    /// as a contiguous frame block (`mm::heap`'s `alloc_pages`) - which is what
    /// `vfs/ext4/cache.rs`'s run scratch is. §10.5 first named a driver-owned
    /// *contiguous bounce* as the prerequisite for this disk; the scratch and the
    /// walk [`Self::reaches`] makes showed the prerequisite was already met, and a
    /// bounce would have copied every read of the busiest disk for nothing.
    fn max_transfer(&self) -> usize {
        super::BLK_MAX_TRANSFER
    }

    fn waits_unmasked(&self) -> bool {
        true
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) {
        assert!(
            offset.is_multiple_of(SECTOR) && buf.len().is_multiple_of(SECTOR as usize),
            "virtio-blk read {offset:#x}+{} breaks the sector contract",
            buf.len()
        );
        // The device answers an out-of-range request with a bare I/O error
        // that says nothing about which part of it was wrong. Refuse it here,
        // where the window is still visible.
        let first = offset / SECTOR;
        let count = buf.len() as u64 / SECTOR;
        assert!(
            first + count <= self.sectors,
            "virtio-blk read of {count} sectors at {first} runs past the {}-sector device",
            self.sectors
        );
        // One request carries what the queue can hold, and `max_transfer` is
        // that size. A caller that hands a larger window (the self-test's
        // 64 MiB read is one) gets it split here rather than one `QueueFull`
        // falling back to the synchronous path - which held the machine for
        // the whole window and is what `block.what_a_read_costs_the_clock`
        // caught (`docs/notes/` §10.5).
        let step = self.max_transfer().max(SECTOR as usize);
        let mut done = 0usize;
        while done < buf.len() {
            let n = step.min(buf.len() - done);
            let part = &mut buf[done..done + n];
            if !Self::reaches(part) {
                self.read_at_bounced(offset + done as u64, part);
            } else {
                self.read_dma(offset + done as u64, part);
            }
            done += n;
        }
    }

    fn write_at(&self, offset: u64, buf: &[u8]) {
        assert!(
            offset.is_multiple_of(SECTOR) && buf.len().is_multiple_of(SECTOR as usize),
            "virtio-blk write {offset:#x}+{} breaks the sector contract",
            buf.len()
        );
        let step = self.max_transfer().max(SECTOR as usize);
        let mut done = 0usize;
        while done < buf.len() {
            let n = step.min(buf.len() - done);
            let part = &buf[done..done + n];
            if !Self::reaches(part) {
                self.write_at_bounced(offset + done as u64, part);
            } else {
                self.write_dma(offset + done as u64, part);
            }
            done += n;
        }
    }

    fn flush(&self) -> bool {
        // The Flush request carries no data; an error answer (or a device
        // that never advertised VIRTIO_BLK_F_FLUSH) says the transport
        // promises no ordering beyond what it already gave the writes.
        //
        // It must still take the mailbox claim: the crate's synchronous
        // `flush` adds a two-descriptor chain to the same queue and pops the
        // used head, so beside a parked read/write it could see another
        // request's entry, return `WrongToken`, and leave its own chain in
        // the ring for the next submitter's drain to mistake for a three-
        // descriptor transfer (`queue.rs:459`, left 2 right 3).
        let flush_sync = || {
            self.device.with_mut(|device| {
                super::drain_abandoned(device);
                device.flush().is_ok()
            })
        };
        if !parks() {
            return flush_sync();
        }
        let _me = self.claim();
        let ok = flush_sync();
        blk_irq::finish_request();
        ok
    }
}

impl VirtioBlk {
    /// Probe the PCI bus and bring up the first virtio-blk device, if any.
    pub fn init() -> Option<Arc<dyn BlockDev>> {
        let func = pci::find(VENDOR_VIRTIO, DEVICE_BLK)?;
        // Decode memory and let the device reach main memory. The transport
        // talks to the device through an MMIO BAR, so memory decoding is not
        // optional the way it was for the port-based driver this replaced.
        func.command_on(
            pci::COMMAND_IO_SPACE
                | pci::COMMAND_MEMORY_SPACE
                | pci::COMMAND_BUS_MASTER
                | pci::COMMAND_INTX_DISABLE,
        );

        let (bus, device, function) = func.bdf();
        let mut root = pci_root();
        let transport = PciTransport::new::<HalImpl, _>(
            &mut root,
            DeviceFunction {
                bus,
                device,
                function,
            },
        )
        .ok()?;

        let device = VirtIOBlk::<HalImpl, _>::new(transport).ok()?;
        let sectors = device.capacity();
        assert!(sectors > 0, "virtio-blk reports a zero-capacity disk");

        // The device is this driver's from here, which is what `lspci -k`
        // reads back. Recorded after the transport and the device both came
        // up, so a claim means a driver really bound rather than merely
        // matched.
        pci::claim(&func, super::PCI_DRIVER);

        // The completion interrupt: MSI-X entry 0 pointed at the block
        // vector, every queue bound to it - the same two steps the network
        // adapter runs (`msix`), and the same failure shape: `false` from
        // either leaves the flag down and this driver keeps the synchronous
        // call, which is what it shipped with. The command register above
        // disabled INTX on purpose - a line this driver never asked for - so
        // MSI-X is the only wire a completion could travel on.
        #[cfg(mpos_msi)]
        let armed = {
            crate::hal::init_message_signalled();
            super::msix::enable(&func, crate::hal::blk_msi_vector())
                && super::msix::set_queue_vectors(&func)
        };
        #[cfg(not(mpos_msi))]
        let armed = false;
        IRQ_ARMED.store(armed, core::sync::atomic::Ordering::Release);
        if armed {
            blk_irq::arm();
        }

        let dev = Arc::new(VirtioBlk {
            device: crate::sync::spin::Locked::new(device),
            sectors,
        });
        // The boot self-test drives the concrete driver - the trait's shape
        // cannot submit and deliberately not retire, which is exactly the
        // shape the drain exists for. A production build carries neither the
        // record nor the door below.
        #[cfg(all(target_os = "none", feature = "selftest"))]
        super::record_selftest_dev(dev.clone());
        Some(dev)
    }
}

#[cfg(all(target_os = "none", feature = "selftest"))]
impl super::SelftestBlk for VirtioBlk {
    /// Submit one read of `block` into `buf` and **stop before retiring it**,
    /// releasing the mailbox the way a death mid-transfer leaves it: claim
    /// given back, ring entry completed and unpopped. This is the shape the
    /// drain exists to recover from, and the suite's way to build one without
    /// waiting for a real task to die in the transfer arm.
    fn selftest_submit_and_abandon(&self, block: usize, buf: &mut [u8]) -> Option<u16> {
        let me = self.claim();
        let mut req = BlkReq::default();
        let mut resp = BlkResp::default();
        let token = self.device.with_mut(|device| {
            super::drain_abandoned(device);
            // SAFETY: the buffers are lent to the device for the transfer, and
            // the suite's buf outlives this call.
            unsafe { device.read_blocks_nb(block, &mut req, buf, &mut resp) }.ok()
        });
        let Some(token) = token else {
            blk_irq::finish_request();
            return None;
        };
        super::note_blk_submit(token, me);
        // Wait for the device's answer by polling the ring - no park, no
        // mailbox look - and then walk away from the entry. Two seconds is an
        // order past any real latency; `None` is the suite's "report it".
        let deadline = crate::hal::since_boot_nanos() + 2_000_000_000;
        while crate::hal::since_boot_nanos() < deadline {
            let done = self
                .device
                .with_mut(|device| device.peek_used() == Some(token));
            if done {
                // The abandoned half: the claim goes back, the entry stays.
                blk_irq::finish_request();
                return Some(token);
            }
            core::hint::spin_loop();
        }
        blk_irq::finish_request();
        None
    }
}
