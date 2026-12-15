//! Virtio drivers.
//!
//! Every device the `virtio-drivers` crate can drive for this kernel is
//! driven from here: the block device, the network adapter, and the six
//! that came with them - the entropy source, the console port, the GPU,
//! the input devices, the sound card, the 9p share and the vsock device.
//! The crate implements VirtIO 1.0 itself: the queues, the feature
//! negotiation, the configuration space. What is left to a driver here is
//! which device to open and what the rest of the kernel calls the result.
//!
//! [`hal`] is the one thing the crate cannot provide, and the one thing
//! this module has to: how to allocate memory a device can reach, and how
//! to turn an address the device gives back into a pointer the kernel can
//! use. [`hal::transport`] is the other shared piece - the probe-and-open
//! step every driver starts with, so the only part that differs between
//! them is the ID the device answers.

use alloc::string::String;
use alloc::vec::Vec;

use virtio_drivers::device::input::{AbsInfo, InputEvent, VirtIOInput};
use virtio_drivers::device::socket::{VsockAddr, VsockEvent};
use virtio_drivers::transport::Transport;

use self::hal::HalImpl;

// Every transport this module can speak is compiled on every machine, because
// which one a device is behind is a fact about the *machine* and not about the
// build's architecture: the block device and the network adapter are opened over
// a PCI BAR here and over a memory-mapped window there, and the caller that
// probes for them (`probe`) should not have to be two functions to say so. What
// is arch-bound is an optional capability: MSI-X needs an MSI controller
// (`mpos_msi`), so the module that arms it is gated on that word and a machine
// without the controller has no such module rather than a stub.
pub mod blk;
pub mod blk_irq;
pub mod console;
pub mod fs9p;
pub mod gpu;
pub mod gpu_ctrl;
pub mod hal;
/// The evdev registry, and the input device nodes it publishes. Gated on the
/// *capability* rather than on the architecture, which is the difference between
/// a switch a port can flip and one it has to edit: `mpos_input_registry` says
/// "this machine has a registry of input devices and nodes for them", and both
/// machines' sysfs, exit hooks and boot wiring read it. The module is written
/// over [`InputDevice`] and never over a transport, so a machine reaches the
/// registry with whatever its own bus answered: `input::init` enumerates
/// virtio-PCI, and the MMIO side hands over the window it opened (`NOTES.md`
/// §15.2).
#[cfg(mpos_input_registry)]
pub mod input;
/// The memory-mapped virtio transport: the path to a device whose firmware
/// describes it as a window rather than as a PCI function. Compiled on every
/// machine now - a machine with no such window simply has none to walk
/// (`mmio::windows` reads the record's device tree, which an ACPI machine does
/// not carry), and the probe below asks both transports on both machines
/// rather than the build deciding which one a device "must" be behind.
pub mod mmio;
/// The MSI-X arming for the PCI transports, on the machines that have an MSI
/// controller. A capability, not an architecture: a machine whose devices are
/// wired to a GIC has no message-signalled delivery to arm and no such module.
#[cfg(mpos_msi)]
pub mod msix;
pub mod net;
/// The one pass that finds this machine's devices and registers them, whichever
/// transport carries each: the boot's device step, and the reason it is one step
/// on both machines rather than one per machine.
pub mod probe;
pub mod rng;
pub mod sound;
pub mod vsock;

/// The claim/mailbox both block transports share: one transfer in flight per
/// device, and the completion flag its parked submitter waits on.
///
/// The state that looks like a pair of atomics is **not** one. `HOLDER` and
/// `HOLDER_GEN` used to be two independent words read separately by
/// `holder_exited`, and the claim itself was a check-then-swap inside a
/// per-core interrupt mask: two cores woken by one `finish_request` could both
/// see the old holder as gone, both reset the mailbox and both take the claim.
/// Both then submitted into the one used ring; the second transfer waited for
/// a token that could never reach a head the first one had already pinned, and
/// the bounded ring wait panicked `virtio-blk completion lost between the flag
/// and the ring` (`docs/notes/` §17, 2026-12-15).
///
/// The owner is now one packed 64-bit word (slot in its low 8 bits, generation
/// in the rest) so every lock-free liveness read names a tenant atomically, and
/// every claim transition - begin, finish, waiter publication, queue - runs
/// under one cross-core `Locked` section. The interrupt handler still touches
/// only atomics (`completed`, `waiter`, and the packed owner's load), never
/// that lock: an interrupt may not spin on state a preempted task holds
/// (`AGENTS.md` §3, rule 4).
pub(super) struct BlkMailbox {
    /// The device answered. Set by the interrupt handler, cleared under the
    /// claim lock by whoever submits the next request.
    completed: core::sync::atomic::AtomicBool,
    /// The parked submitter, or `usize::MAX` when none.
    waiter: core::sync::atomic::AtomicUsize,
    /// The packed claim owner, 0 when free, published under `state` so the
    /// interrupt handler can ask "is this waiter still the living holder?"
    /// without taking the lock.
    owner: core::sync::atomic::AtomicU64,
    /// The claim holder and the tasks waiting for it to go free.
    state: crate::sync::spin::Locked<MailboxState>,
}

struct MailboxState {
    holder: Option<ClaimHolder>,
    /// Tasks waiting for the device to go free, in arrival order. Idempotent:
    /// a task re-arming its wait every poll period stays one entry, so the
    /// list's bound is the task table's own.
    queue: Vec<usize>,
}

#[derive(Clone, Copy)]
struct ClaimHolder {
    slot: usize,
    generation: Option<u64>,
}

/// The slot occupies the low bits of a packed owner word; `MAX_TASKS` is 256
/// (`src/sched/runtime/task.rs`), so eight bits name every slot.
const OWNER_SLOT_BITS: u32 = 8;
const OWNER_SLOT_MASK: u64 = (1 << OWNER_SLOT_BITS) - 1;
/// All-ones in the generation field means "no generation recorded": the boot
/// context answers `current_generation() == None`, and a real generation is
/// allocated sequentially from 1, so this value is unreachable in a boot.
const OWNER_GEN_UNKNOWN: u64 = (1u64 << (64 - OWNER_SLOT_BITS)) - 1;

fn packed_alive(word: u64) -> bool {
    if word == 0 {
        return false;
    }
    let slot = (word & OWNER_SLOT_MASK) as usize;
    let generation = word >> OWNER_SLOT_BITS;
    if generation == OWNER_GEN_UNKNOWN {
        crate::sched::task_alive(crate::sched::TaskId(slot))
    } else {
        matches!(
            crate::sched::slot_tenant(crate::sched::TaskId(slot)),
            Some((now, true)) if now == generation
        )
    }
}

impl ClaimHolder {
    fn alive(self) -> bool {
        match self.generation {
            Some(now) if now < OWNER_GEN_UNKNOWN => matches!(
                crate::sched::slot_tenant(crate::sched::TaskId(self.slot)),
                Some((generation, true)) if generation == now
            ),
            _ => crate::sched::task_alive(crate::sched::TaskId(self.slot)),
        }
    }

    fn pack(self) -> u64 {
        let generation = match self.generation {
            Some(now) if now < OWNER_GEN_UNKNOWN => now,
            _ => OWNER_GEN_UNKNOWN,
        };
        (generation << OWNER_SLOT_BITS) | (self.slot as u64 & OWNER_SLOT_MASK)
    }
}

impl BlkMailbox {
    pub(super) const fn new() -> Self {
        Self {
            completed: core::sync::atomic::AtomicBool::new(false),
            waiter: core::sync::atomic::AtomicUsize::new(usize::MAX),
            owner: core::sync::atomic::AtomicU64::new(0),
            state: crate::sync::spin::Locked::new(MailboxState {
                holder: None,
                queue: Vec::new(),
            }),
        }
    }

    /// Claim the device for one transfer and clear the mailbox for it, or
    /// report it taken by a living holder.
    ///
    /// The whole check-and-take is one cross-core critical section: two cores
    /// waking together cannot both pass a dead-holder test, and neither can
    /// clear the other's waiter or owner after it has claimed.
    pub(super) fn begin_request(&self, me: crate::sched::TaskId) -> bool {
        let generation = crate::sched::current_generation();
        self.state.with_mut(|state| {
            if state.holder.is_some_and(ClaimHolder::alive) {
                return false;
            }
            let holder = ClaimHolder {
                slot: me.0,
                generation,
            };
            state.holder = Some(holder);
            self.owner
                .store(holder.pack(), core::sync::atomic::Ordering::Release);
            self.completed
                .store(false, core::sync::atomic::Ordering::Release);
            self.waiter
                .store(me.0, core::sync::atomic::Ordering::Release);
            true
        })
    }

    /// Register `me` as waiting for the device to go free, answering whether
    /// it must wait at all. `false` means the device is free or its holder is
    /// gone, so the caller should retry `begin_request` immediately rather
    /// than park on a wake that may never come.
    pub(super) fn wait_for_device(&self, me: crate::sched::TaskId) -> bool {
        self.state.with_mut(|state| match state.holder {
            Some(holder) if holder.alive() => {
                if !state.queue.contains(&me.0) {
                    state.queue.push(me.0);
                }
                true
            }
            _ => false,
        })
    }

    /// Register `me` on the wait list idempotently (the MMIO claim wait arms
    /// this before every sleep; the list stays one entry per waiter).
    pub(super) fn register(&self, me: crate::sched::TaskId) {
        self.state.with_mut(|state| {
            if !state.queue.contains(&me.0) {
                state.queue.push(me.0);
            }
        })
    }

    /// Whether a transfer is in flight **with a living holder**.
    pub(super) fn busy(&self) -> bool {
        self.state
            .with(|state| state.holder.is_some_and(ClaimHolder::alive))
    }

    /// The task holding the device, or 0 when free.
    pub(super) fn holder_slot(&self) -> usize {
        self.state
            .with(|state| state.holder.map_or(0, |holder| holder.slot))
    }

    /// Whether the recorded holder has stopped being the tenant that claimed
    /// the device; read lock-free for the interrupt path. `false` when free.
    pub(super) fn holder_gone(&self) -> bool {
        let word = self.owner.load(core::sync::atomic::Ordering::Acquire);
        word != 0 && !packed_alive(word)
    }

    /// The retirer's half: the request is retired, the device is free, and
    /// the queued tasks are woken outside the lock. A claimant arriving after
    /// this release cannot have its waiter, owner or completed flag clobbered
    /// by the old holder's stores: every one of them happens under the same
    /// lock before the release.
    pub(super) fn finish_request(&self) {
        let queued = self.state.with_mut(|state| {
            state.holder = None;
            self.owner.store(0, core::sync::atomic::Ordering::Release);
            self.completed
                .store(false, core::sync::atomic::Ordering::Release);
            self.waiter
                .store(usize::MAX, core::sync::atomic::Ordering::Release);
            core::mem::take(&mut state.queue)
        });
        for id in queued {
            let _ = crate::sched::wake(crate::sched::TaskId(id));
        }
    }

    /// Read the completion flag.
    pub(super) fn completed(&self) -> bool {
        self.completed.load(core::sync::atomic::Ordering::Acquire)
    }

    /// Mark the request complete from a polling task (the wire lost its wake
    /// but the used ring already answers the token). The task is awake and
    /// holds the device, so the waiter is cleared rather than woken: a wake
    /// here would take the scheduler's table lock while the caller holds the
    /// device lock, the wrong side of the lock order.
    pub(super) fn note_completed(&self) {
        self.completed
            .store(true, core::sync::atomic::Ordering::Release);
        self.waiter
            .store(usize::MAX, core::sync::atomic::Ordering::Release);
    }

    /// The interrupt handler's half: set the flag, take the waiter, and answer
    /// the task to wake when its holder is still the living tenant that
    /// claimed the transfer. Interrupt context only touches atomics.
    pub(super) fn complete_irq(&self) -> Option<crate::sched::TaskId> {
        self.completed
            .store(true, core::sync::atomic::Ordering::Release);
        let waiter = self
            .waiter
            .swap(usize::MAX, core::sync::atomic::Ordering::AcqRel);
        if waiter != usize::MAX && !self.holder_gone() {
            Some(crate::sched::TaskId(waiter))
        } else {
            None
        }
    }

    /// The wait list's current contents, for the selftest's idempotence pin.
    #[cfg(all(target_os = "none", feature = "selftest"))]
    pub(super) fn queued_waiters(&self) -> Vec<usize> {
        self.state.with(|state| state.queue.clone())
    }
}

/// Bytes from this machine's virtio-rng device, or `None` when it has none.
///
/// One global now holds the source whichever transport installed it, so this
/// is a straight read rather than a per-machine fork (`NOTES.md` §15.2).
/// `crate::rand` folds in "the machine's rng device" and does not learn which
/// machine it is on (`NOTES.md` §14.3).
pub fn entropy() -> Option<[u8; 32]> {
    rng::entropy()
}

/// Register a virtio block device as the kernel's boot disk.
///
/// The name, the number and the tree position are the *device's* facts, not the
/// transport's: a virtio-blk disk is `vda` under major 254 hanging in the virtio
/// tree whichever bus carried it, and a program that follows `/sys/class/block/vda`
/// or matches an event's `DEVPATH` has to land in the same place on either
/// machine. Saying it here rather than at each machine's bring-up is what makes
/// that so, and it is a fix rather than a tidy-up: the second machine registered
/// the same disk with `/dev/vda` where the first writes
/// [`crate::uevent::VIRTIO_BLK_DEVPATH`], so its events announced a `DEVPATH`
/// that is not a device path at all (`NOTES.md` §15.10).
///
/// The boot disk, singular: a machine brings up one, and [`crate::blk::add_disk`]
/// refuses a second under the same name rather than letting two devices share it.
pub fn register_block_disk(dev: alloc::sync::Arc<dyn crate::blk::BlockDev>) {
    crate::blk::add_disk(
        "vda",
        crate::uevent::VIRTIO_BLK_MAJOR,
        crate::uevent::VIRTIO_BLK_DEVPATH,
        dev,
        crate::drivers::now_ms,
    );
}

/// The width both virtio block transports move in one transfer, whichever bus
/// carries them.
///
/// One answer rather than two, because the limit is the *crate's* and not the
/// transport's: `VirtIOBlk::read_blocks` describes a request's data with one
/// descriptor per buffer slice and never splits it further, so the buffer it is
/// handed is one request and one transfer however the machine reaches the
/// device. What bounds it, then, is what the callers will ask for - and the
/// figure matches the SATA disk's (`src/drivers/ahci.rs`'s `MAX_TRANSFER`, the
/// same 32 pages) so the two disks a machine can have answer one number. The
/// tighter bound at the caller is `vfs/ext4/cache.rs`'s `RUN_BLOCKS` (16 blocks
/// = 64 KiB), which is what decides how wide a run a mount actually asks for.
///
/// Answering this at all is what §10.5's demand run needed: `BlockDev::max_transfer`
/// was the page default, so the cache asked for one block per call on the root
/// disk while it asked for sixteen on the SATA one.
pub(crate) const BLK_MAX_TRANSFER: usize = 32 * crate::blk::PAGE_SIZE;

/// Whether the device can be handed the whole of `buf` as one descriptor.
///
/// This is [`crate::blk::direct_map_run`] against the machine's own page tables
/// and the crate's own assumption, and the assumption is the reason it is a walk
/// rather than a comparison: [`HalImpl`]'s `share` answers the crate with
/// `mm::virt_to_phys`, which *subtracts* the direct-map offset. A buffer whose
/// pages are not at their own direct-map addresses would therefore be handed to
/// the device at an address computed from the wrong thing - and `ptr >= hhdm`
/// accepts exactly such a buffer (a kernel-image or MMIO-window one), which is
/// what the pointer test this replaced was.
///
/// A driver calls this before passing a buffer down, and [`blk`]/[`mmio`] do:
/// the fast path is taken exactly when it is true, and a driver that cannot
/// answer true has to stage the bytes somewhere it can.
pub(crate) fn device_reaches(buf: &[u8]) -> bool {
    crate::blk::direct_map_run(
        crate::mm::hhdm_offset(),
        buf.as_ptr() as usize,
        buf.len(),
        |va| {
            crate::hal::translate(va)
                .map(|(phys, flags)| (phys, flags.contains(crate::mm::MapFlags::USER)))
        },
    )
}

/// Which task submitted each in-flight ring token, for the abandoned-entry
/// drain to name. A token is a descriptor index, so the table is the queue's
/// own size; `usize::MAX` means "never submitted since boot".
static SUBMITTED_BY: [core::sync::atomic::AtomicUsize; BLK_QUEUE_SIZE] =
    [const { core::sync::atomic::AtomicUsize::new(usize::MAX) }; BLK_QUEUE_SIZE];

/// The ring size both block transports run. `virtio-drivers`' `VirtIOBlk` fixes
/// it at 16, and a token is a descriptor index under it, so this is the table's
/// bound and the drain's.
const BLK_QUEUE_SIZE: usize = 16;

/// Record the submitting task beside `token`, at the submit site, before the
/// first look that could lose it.
pub(super) fn note_blk_submit(token: u16, me: crate::sched::policy::TaskId) {
    let at = usize::from(token);
    if at < BLK_QUEUE_SIZE {
        SUBMITTED_BY[at].store(me.0, core::sync::atomic::Ordering::Release);
    }
}

/// How many requests this boot has submitted to the block device, and how many
/// it has retired.
///
/// R.9 leaves one block transfer "submitted and never retired" and names these
/// two numbers as the next measurement: a submit that no retirement follows is
/// a transfer the device accepted and nobody finished, and the pair separates
/// that from "the submit never happened" without a boot that hangs
/// (`docs/notes/` §7.9a). Both transports count through these two functions, so
/// the heartbeat's line covers whichever machine and whichever transport is in
/// the tree.
static BLK_SUBMITS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static BLK_RETIRES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Count a submitted request and mirror the pair for the heartbeat.
pub(super) fn note_count_submit() {
    let submits = BLK_SUBMITS.fetch_add(1, core::sync::atomic::Ordering::Relaxed) + 1;
    crate::sched::note_blk_counts(
        submits,
        BLK_RETIRES.load(core::sync::atomic::Ordering::Relaxed),
    );
}

/// Count a retired request and mirror the pair for the heartbeat.
pub(super) fn note_count_retire() {
    let retires = BLK_RETIRES.fetch_add(1, core::sync::atomic::Ordering::Relaxed) + 1;
    crate::sched::note_blk_counts(
        BLK_SUBMITS.load(core::sync::atomic::Ordering::Relaxed),
        retires,
    );
}

/// The boot's submit/retire pair, for the pin that reads it across a device call.
#[allow(dead_code)]
pub(crate) fn blk_counts() -> (u64, u64) {
    (
        BLK_SUBMITS.load(core::sync::atomic::Ordering::Relaxed),
        BLK_RETIRES.load(core::sync::atomic::Ordering::Relaxed),
    )
}

/// Clear a token's submitter once its own owner has retired it.
pub(super) fn note_blk_retire(token: u16) {
    let at = usize::from(token);
    if at < BLK_QUEUE_SIZE {
        SUBMITTED_BY[at].store(usize::MAX, core::sync::atomic::Ordering::Release);
    }
}

/// Give back every completed ring entry whose submitter has abandoned it.
///
/// The mailbox's rule is one transfer in flight per device: the holder of a
/// claim is the only task with a chain in the ring, and it retires its own
/// token. So a completed entry at the ring's head that is not the current
/// claimant's token has **no owner by construction** - its submitter left it
/// behind (the shape the wire named: `blk stall: me=10 token=1 peek=Some(0)`,
/// the desktop boot's udev stall, 2026-10-26 - udevd parked at the transfer's
/// own 4 ms deadline forever, a dozen workers queued on the fill it held),
/// and nobody else will ever pop it. Left in place it wedges the device for
/// the rest of the boot: `peek_used` answers the head forever, so every later
/// transfer waits for a token that never reaches the head. The drain runs at
/// each submit site, under the claim that proves the head is abandoned.
///
/// The pop hands buffers back because the crate's contract returns them; for
/// an abandoned entry the originals are gone, so dummies stand in. That is
/// safe here and only here: [`hal::HalImpl::unshare`] moves nothing (no DMA
/// bounce, no cache flush), so the call is descriptor bookkeeping and touches
/// no buffer - and the shape handed back is the only one a parked transfer
/// can leave behind: three descriptors, `[req][data][resp]` whichever
/// direction the data runs. (`flush` is two, `[req][resp]`, but it runs
/// synchronously under the same claim and never parks, so no scheduling point
/// exists at which it could be abandoned; `device_id` is three.) A head that
/// refuses to pop under that shape is not a leak this rule describes, and is
/// left where the next boot's evidence can name it.
pub(super) fn drain_abandoned<H: virtio_drivers::Hal, T: Transport>(
    device: &mut virtio_drivers::device::blk::VirtIOBlk<H, T>,
) -> usize {
    use virtio_drivers::device::blk::{BlkReq, BlkResp};

    let req = BlkReq::default();
    let mut resp = BlkResp::default();
    // Any nonzero multiple of a sector: the crate never checks a returned
    // buffer's length against its descriptor, and our `unshare` copies
    // nothing into it.
    let mut data = [0u8; 512];
    let mut drained = 0;
    while let Some(head) = device.peek_used() {
        let submitter = usize::from(head);
        let submitter = if submitter < BLK_QUEUE_SIZE {
            SUBMITTED_BY[submitter].load(core::sync::atomic::Ordering::Acquire)
        } else {
            usize::MAX
        };
        // SAFETY: the entry at the head is completed and ownerless (the rule
        // above), so nobody else will pass it to a `complete_*`; the dummy
        // buffers are written by nothing (`HalImpl::unshare` is a no-op); and
        // the shape matches every chain this module submits.
        let popped = unsafe { device.complete_read_blocks(head, &req, &mut data, &mut resp) };
        if device.peek_used() == Some(head) {
            // The head did not move: not the shape the rule describes. Leave
            // it rather than spin - the wait above the caller reports a
            // transfer that never finishes, which is the honest failure.
            crate::hal::kernel::print_line(format_args!(
                "mpos: blk drain: head={head} submitter={submitter} resisted the pop\n"
            ));
            break;
        }
        drained += 1;
        let _ = popped;
        // The token's descriptor is recycled: the next submit that takes it
        // records itself, and clearing here keeps the table's answer "who has
        // this entry out" honest for a drain-time reader.
        note_blk_retire(head);
        crate::hal::kernel::print_line(format_args!(
            "mpos: blk drain: token={head} submitter={submitter} status={:?} drained={drained}\n",
            resp.status()
        ));
    }
    drained
}

/// The submit-and-abandon door the boot's drain suite drives, one method both
/// block transports implement. Test builds only: a production build carries
/// neither the trait object nor the static below.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) trait SelftestBlk: crate::blk::BlockDev {
    /// Submit one read of `block` into `buf` and stop before retiring it,
    /// releasing the mailbox the way a death mid-transfer leaves it - the
    /// abandoned shape the drain exists to recover from. `None` answers a
    /// device that never completed the submission.
    fn selftest_submit_and_abandon(&self, block: usize, buf: &mut [u8]) -> Option<u16>;
}

/// The recorded driver, for the self-test suite.
#[cfg(all(target_os = "none", feature = "selftest"))]
static SELFTEST_DEV: crate::sync::spin::Locked<Option<alloc::sync::Arc<dyn SelftestBlk>>> =
    crate::sync::spin::Locked::new(None);

/// Record a driver instance for the drain suite. Called by whichever block
/// transport this machine's boot probed.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) fn record_selftest_dev(dev: alloc::sync::Arc<dyn SelftestBlk>) {
    SELFTEST_DEV.with_mut(|d| *d = Some(dev));
}

/// The recorded driver, for the self-test suite.
#[cfg(all(target_os = "none", feature = "selftest"))]
pub(crate) fn selftest_device() -> Option<alloc::sync::Arc<dyn SelftestBlk>> {
    SELFTEST_DEV.with(|d| d.clone())
}

/// The name a virtio function's driver has in `/sys`, and the one `lspci -k`
/// prints as "Kernel driver in use".
///
/// One name for all of them, because that is what Linux has: `virtio-pci` is
/// the PCI driver, and the block device, the network adapter and the rest are
/// *children* of it. What a device's `driver` link names is the thing that
/// claimed the PCI function, not the thing that claimed the disk.
pub const PCI_DRIVER: &str = "virtio-pci";

/// The network adapter, as the network stack sees it: the machine supplies one
/// and *which transport carries it* is the machine's business.
///
/// The device family is the same on both machines - virtio-net - but the way it
/// is reached is not: x86_64 takes it over a PCI BAR (`drivers::virtio::net`),
/// while aarch64 takes it over a fixed MMIO window. `net` holds this contract and
/// never the transport, so the stack compiles for a machine whose card is MMIO
/// and the data path (`poll`/`transmit`/`ack_interrupt`) is the same code on
/// both. A machine with no card has no value to hand `net::init`, which is the
/// honest `ENETDOWN` rather than a device that pretends to answer.
pub trait NetDevice: Send + Sync {
    /// This adapter's hardware address - the address smoltcp's interface and
    /// any packet socket's frames carry as their source.
    fn mac(&self) -> [u8; 6];

    /// How many frames the receive ring holds at once. The stack sizes its
    /// advertised TCP window from this, because it is the answer to the one
    /// question a window must not overstate: how much can arrive before
    /// something has to be dropped.
    fn rx_frames(&self) -> usize;

    /// Take one received frame, if the device has one - `None` when the ring
    /// is empty, never a claim of a frame that is not there.
    fn poll(&self) -> Option<alloc::vec::Vec<u8>>;

    /// Hand one frame to the device. `false` is a full or absent queue: the
    /// frame is gone, and TCP retransmits or a datagram is lost, as on the wire.
    fn transmit(&self, frame: &[u8]) -> bool;

    /// Acknowledge the device's interrupt, if it raised one. A no-op on a
    /// machine whose device is polled only.
    fn ack_interrupt(&self);
}

/// The virtio socket device, as the `AF_VSOCK` family sees it.
///
/// The same split as [`NetDevice`] and for the same reason: the family in
/// `src/net/vsock.rs` is protocol logic - phases, ports, the accept queue of
/// connections the host already believes in - while the transport that carries
/// its packets (PCI on x86_64, MMIO on aarch64) is the machine's. A machine
/// without the device has no value to hand `net::vsock::init`, and the family
/// answers `EAFNOSUPPORT` exactly as it does when no device probed.
pub trait VsockDevice: Send + Sync {
    /// The CID the hypervisor assigned this guest - the address a peer
    /// connects *to*, and the source address everything this guest sends
    /// carries.
    fn guest_cid(&self) -> u64;

    /// Start listening on `port`: connection requests the host sends to it are
    /// answered by the device, and the event is handed to the family for
    /// `accept`.
    fn listen(&self, port: u32);

    /// Stop listening: a port nobody serves has its requests refused the way a
    /// port with no listener is refused.
    fn unlisten(&self, port: u32);

    /// Ask the host for a connection to `peer` from local `port`. The request
    /// is sent and the call returns; the event that finishes the handshake
    /// arrives on a later [`poll_event`](Self::poll_event).
    fn connect(&self, peer: VsockAddr, port: u32) -> bool;

    /// Send one packet. `false` when the peer's receive window is full - the
    /// credit the protocol is named for - or the connection is gone.
    fn send(&self, peer: VsockAddr, port: u32, data: &[u8]) -> bool;

    /// Drain buffered bytes into `out`, answering the count. Zero is "nothing
    /// yet", not end of file; the end is a disconnect event.
    fn recv(&self, peer: VsockAddr, port: u32, out: &mut [u8]) -> usize;

    /// How many bytes are buffered on the connection - what `poll(2)` reads and
    /// a non-blocking `recv` sizes itself by.
    fn recv_available(&self, peer: VsockAddr, port: u32) -> usize;

    /// Take one event off the wire, if the host has one. The device's own
    /// bookkeeping has already run for it, so what comes back is the family's
    /// half of the news.
    fn poll_event(&self) -> Option<VsockEvent>;

    /// Ask the peer to stop sending and us to stop receiving - the protocol's
    /// clean shutdown.
    fn shutdown(&self, peer: VsockAddr, port: u32) -> bool;

    /// Close the connection now, without waiting for the peer: the reset a
    /// closing descriptor sends and a refused connection is answered with.
    fn force_close(&self, peer: VsockAddr, port: u32) -> bool;
}

/// The virtio 9p device, as the host share's filesystem sees it.
///
/// The same split as the four above. The family is one - 9P2000 over the crate's
/// request/answer wire - and everything above the transport is one copy already:
/// the fid table, the `Twalk`/`Tread` encoding and the mapping onto the `Inode`
/// contract are `src/vfs/p9.rs`'s whichever bus the device answered on. What a
/// machine supplies is the transport the crate's driver was built over, so the
/// device's type is erased here and the mount table, the boot's own mount and the
/// `mount -t 9p` factory are the same on both machines (`NOTES.md` §13.29).
///
/// Two methods, because they are the two the protocol client and the mount table
/// ask for. A machine with no share has no device to hand `p9::mount`, which
/// answers `ENOENT` through the same path a named-but-absent tag does.
pub trait P9Device: Send + Sync {
    /// The tag the host exported this share under - the name `mount -t 9p` is
    /// pointed at, and the `aname` a client that wants the host to take it
    /// seriously attaches with.
    fn mount_tag(&self) -> &str;

    /// One round trip: send `req`, wait, and answer how many bytes of `resp` the
    /// answer filled. The caller sizes `resp` for the largest answer it can
    /// accept, which is the whole of the flow control this transport has.
    fn request(&self, req: &[u8], resp: &mut [u8]) -> bool;
}

/// How much receive room this kernel advertises per vsock connection. The peer
/// may not send more than this before waiting for a credit update, so the number
/// is a window - and the device holds a buffer of the same size per connection,
/// so the window is one the kernel can actually honour.
///
/// It lives here rather than in the PCI driver because it is the *family's* one
/// real buffer number, not the transport's: `getsockopt(SO_SNDBUF/SO_RCVBUF)`
/// reports it, and that answer must not depend on which machine opened the
/// device.
pub const VSOCK_PER_CONNECTION_BUFFER: u32 = 8 * 1024;

/// The host-driven console port, as the kernel's `/dev/hvc0` sees it.
///
/// The same split as the three above. The family is one - a virtio console
/// port, a second serial line whose far end is whatever the host wired it to -
/// and everything above the transport is one copy already: the blocking read
/// that polls until bytes arrive, the write-through, and the device node the
/// devfs builder publishes are the same code whichever bus the port answered
/// on. The crate's own driver is the same one too; what a machine supplies is
/// its `Transport`.
///
/// A port whose far end has no reader is still a port: the host's socket
/// accepts bytes whether or not anyone is connected, and answers nothing
/// until somebody writes. That is the honest `send`, not a failure.
pub trait ConsolePort: Send + Sync {
    /// The port's size in characters - columns and rows - when the host's far
    /// end reports a shape. `None` is a port the host did not describe.
    fn size(&self) -> Option<(u16, u16)>;

    /// Drain whatever the host has written into the port, up to `buf`'s length,
    /// answering how many bytes landed. Zero is "nothing yet", not end of file:
    /// a console port has no end while the host holds it open.
    fn drain(&self, buf: &mut [u8]) -> usize;

    /// Hand `buf` to the host, answering whether the device took it - the
    /// queue's answer, not a reader's.
    fn send(&self, buf: &[u8]) -> bool;
}

/// The entropy pipe, as `/dev/hwrng` and the kernel seed see it: a request
/// for bytes and the device's answer of how many landed.
///
/// The same split as the console port and the sound card, and for the same
/// reason. The family is one - virtio-rng - and everything above the
/// transport was written twice: two wrapper types, two globals, two `fill`
/// bodies, two `entropy()` reads and two devfs node definitions that differed
/// only in which handle they closed over. What a machine supplies is the
/// transport the crate's driver is built over, so the device's type is erased
/// here and one copy of each of those answers serves both buses
/// (`NOTES.md` §15.2).
pub trait EntropySource: Send + Sync {
    /// Fill `out` with bytes the host generated, answering how many landed -
    /// the whole buffer for a healthy device, fewer or none for a quiet one.
    fn fill(&self, out: &mut [u8]) -> usize;
}

/// The sound card, as `/dev/dsp` sees it: the stream userland writes PCM frames
/// into, and the parameters that shape them.
///
/// The same split as the console port and for the same reason. The family is one
/// Virtio-sound - and everything above the transport is one copy already: the
/// OSS parameter ioctls, the period-sized staging buffer, the blocking hand-off
/// to the device. What a machine supplies is the transport the crate's driver is
/// built over, so the card's own type is erased here and the devfs node, the
/// ioctl vocabulary and the boot's probe line are the same on both
/// (`NOTES.md` §13.27).
///
/// Three methods, because they are the three the device face and the boot
/// actually ask for. The rest of the card - which rates it lists, which formats,
/// its channel range - is its own bookkeeping and stays behind them.
pub trait SoundCard: Send + Sync {
    /// What the stream is running at right now: `(rate Hz, channels)`. The
    /// sample format is always little-endian S16 - the one the driver requires
    /// at probe - so it needs no half here.
    fn format(&self) -> (u32, u8);

    /// Rebuild the stream at `rate` Hz and `channels`, rounding the rate onto
    /// the device's own list, and answer with what it actually settled on - the
    /// OSS contract, which reports rather than promises. `Err` is an errno.
    fn configure(&self, rate: u32, channels: u8) -> Result<(u32, u8), isize>;

    /// Hand `buf` to the output stream in period-sized pieces, answering how
    /// many bytes the device took. A short answer is a full ring, not a
    /// failure: the caller tries again for the rest.
    fn play(&self, buf: &[u8]) -> usize;
}

/// The virtio input device, as the evdev registry sees it: the capability
/// picture a reader asks for before any event has arrived, and the events
/// themselves.
///
/// The same split as [`NetDevice`] and [`VsockDevice`], and for the same
/// reason. The family is one - virtio-input, whose events are already Linux's
/// own input numbering - and everything above the transport is one copy
/// already: the `EvdevNode`s, the `/dev/input/eventN` numbering, the ioctl
/// vocabulary and the service task that harvests the rings are the same code
/// on a machine whose keyboard arrives over an MMIO window as on one whose
/// keyboard arrives over a BAR. What differs is only which bus answered, and a
/// driver says so by implementing this over its own transport rather than by
/// the registry naming one.
///
/// A question the device cannot answer - it reports no name, no property bits,
/// an axis it does not have - answers `None` or empty rather than inventing
/// one, which is the conservative picture the evdev ABI is written against.
pub trait InputDevice: Send + Sync {
    /// The device's own name, as `EVIOCGNAME` reports it.
    fn name(&self) -> Option<String>;

    /// `EVIOCGBIT(t)`: the supported-code bitmap for event type `t`, empty when
    /// the device does not answer for that type.
    fn ev_bits(&self, event_type: u8) -> Vec<u8>;

    /// `EVIOCGABS(axis)`: the geometry of one absolute axis, when the device has
    /// it.
    fn abs_info(&self, axis: u8) -> Option<AbsInfo>;

    /// `EVIOCGPROP`: the `INPUT_PROP_*` bitmap.
    fn prop_bits(&self) -> Vec<u8>;

    /// `EVIOCGID`: bus / vendor / product / version, in the struct's order.
    fn ids(&self) -> Option<[u16; 4]>;

    /// Take one event the device has reported, if it has one - `None` when its
    /// ring is empty, never a claim of an event that is not there.
    fn pop_pending_event(&self) -> Option<InputEvent>;
}

/// A `virtio-input` device behind the kernel's lock, generic over the transport
/// the crate's driver was built on - `PciTransport` on x86_64, the MMIO
/// transport on aarch64.
///
/// The crate's every method needs `&mut self` and the registry holds its devices
/// by `Arc`, so the lock is what turns the two into the `&self` methods
/// [`InputDevice`] promises. The six of them are one implementation over the one
/// crate driver, which is the point: a second transport does not get a second
/// copy of them, it gets its own `Transport` and nothing else. A machine's
/// driver module opens its transport, builds one of these, and the registry
/// above never learns which one it was.
///
/// `T: Send` is the whole of what the two `unsafe impl`s in the crate require
/// for the device to be shareable (`VirtQueue` is `Send + Sync` whatever the
/// `Hal`), which is what lets `VirtioInputDev<T>` satisfy the contract's own
/// `Send + Sync`.
pub struct VirtioInputDev<T: Transport> {
    device: crate::sync::spin::Locked<VirtIOInput<HalImpl, T>>,
}

impl<T: Transport> VirtioInputDev<T> {
    /// The device, parked behind the lock the contract's methods take.
    pub fn new(device: VirtIOInput<HalImpl, T>) -> Self {
        VirtioInputDev {
            device: crate::sync::spin::Locked::new(device),
        }
    }
}

impl<T: Transport + Send> InputDevice for VirtioInputDev<T> {
    fn name(&self) -> Option<String> {
        self.device.with_mut(|__v| __v.name().ok())
    }

    fn ev_bits(&self, event_type: u8) -> Vec<u8> {
        self.device.with_mut(|device| {
            device
                .ev_bits(event_type)
                .map(|bits| bits.into_vec())
                .unwrap_or_default()
        })
    }

    fn abs_info(&self, axis: u8) -> Option<AbsInfo> {
        self.device.with_mut(|__v| __v.abs_info(axis).ok())
    }

    fn prop_bits(&self) -> Vec<u8> {
        self.device.with_mut(|device| {
            device
                .prop_bits()
                .map(|bits| bits.into_vec())
                .unwrap_or_default()
        })
    }

    fn ids(&self) -> Option<[u16; 4]> {
        self.device.with_mut(|device| {
            device
                .ids()
                .ok()
                .map(|ids| [ids.bustype, ids.vendor, ids.product, ids.version])
        })
    }

    fn pop_pending_event(&self) -> Option<InputEvent> {
        self.device.with_mut(|__v| __v.pop_pending_event())
    }
}

/// The task that keeps the polled devices moving between userland calls.
///
/// The input devices need it - their events arrive whether or not anyone is
/// reading - and so do the vsock family, whose handshakes and buffers advance
/// while nobody is parked on them, and the display's own events. One task polls
/// them once a tick - the same arrangement the network stack's service task keeps
/// with its interface - because a reader blocked on any of them is waiting on a
/// device nobody else is going to ask.
///
/// All three halves are the *contract's*, not a machine's: a machine that declares
/// `mpos_input_registry` has input devices and needs this pump, and both machines
/// have had a vsock device and a GPU card since §13.28/§13.26 - whichever bus they
/// arrived on. So this function is gated on the capability rather than on an
/// architecture, and each half is honest when its device is absent: `input::service`
/// walks an empty registry, `net::vsock::service` finds no family and returns, and
/// `gpu::take_display_event` finds no configuration window (`CONFIG` is 0) and
/// answers `false`. A machine with none of the three pays one predicate per tick
/// and nothing else.
#[cfg(mpos_input_registry)]
pub fn spawn_service() {
    // Permanent: a listener parked in `accept` and a reader waiting on an
    // input event both depend on this task for as long as the machine runs.
    // The boot code's `drain` waits for every task a check started to be
    // reaped; this one never will be, which is what `spawn_permanent` is
    // for.
    crate::sched::spawn_permanent(
        || loop {
            input::service();
            // The vsock family's half. A machine whose vsock device never probed
            // has no family to poll and this returns without touching a device -
            // the same honesty the input half keeps on an empty registry.
            crate::net::vsock::service();
            // The host's own events for the display. A window resize or a
            // fullscreen toggle arrives as `VIRTIO_GPU_EVENT_DISPLAY` in the
            // GPU's device configuration, and one word read a tick is what
            // notices it - the same cheap poll as the two above, and the
            // reason a display resize needs no interrupt. The *size* is not
            // read here and the screen is not rebuilt here: the render task
            // owns the device, re-reads the size and advertises it as a hotplug
            // uevent, and the scanout only follows a compositor's commit.
            if crate::drivers::video::render::running() && gpu::take_display_event() {
                crate::drivers::video::render::request_display_probe();
            }
            crate::sched::sleep_ticks(1);
        },
        crate::sched::Priority::NORMAL,
    );
}
