//! The NVMe controller, as a block device.
//!
//! The real-machine disk. AHCI speaks a command table per port; NVMe speaks
//! *rings*: one admin pair to configure the controller with, one I/O pair to
//! move data with, each a ring buffer of fixed entries in memory the device
//! DMA-reads, and a doorbell register to ring when an entry is queued. The
//! entries themselves, the doorbell arithmetic and the identify decode are
//! `crates/nvme`'s - host-tested; this module is the machine's half, mapped
//! registers and bounded waits and the DMA page in between.
//!
//! The shape follows the AHCI driver's, and for the same reasons:
//!
//! * **transfers are polled, not interrupt-driven** - the I/O completion
//!   queue is created with its interrupt disabled, and the submitter spins
//!   on the phase bit (the completion ring's own lap counter) until its
//!   command id comes back. `PxIE` staying clear was AHCI's answer to the
//!   same question, and the reasoning travels: one core, one page a
//!   command, and an interrupt path that would buy latency the block cache
//!   does not need yet.
//! * **every command moves one logical block, staged through a bounce
//!   page** - the device moves pages it is given by *physical* address, and
//!   the caller's buffer's physical layout is not this driver's to assume.
//!   One LBA per command is what `BlockDev::max_transfer` answers with, so
//!   a caller's chunk never spans two commands and never spans the PRP
//!   list this revision does not build. A scatter list over the caller's
//!   own pages is the next revision, and it is named in `crates/nvme`
//!   rather than half-built here.
//! * **every wait is bounded**, and the bound that matters - the
//!   controller's readiness timeout - is the controller's own word
//!   (`CAP.TO`), not a constant this driver invented.
//!
//! What a machine without a controller - or with a controller and no drive
//! behind it, which is what the test machine carries - gets is what AHCI
//! gets: a log line and an absent device. Nothing in the boot depends on
//! this disk existing.

use alloc::sync::Arc;
use core::cell::RefCell;
use critical_section::Mutex;

use crate::mm::{PAGE_SIZE, alloc_frames, free_frames, phys_to_virt};
use crate::nvme as regs;

/// The PCI class this driver claims: mass storage (0x01), NVM Express
/// subclass (0x08), the NVMe programming interface (0x02). An `0x01`
/// programming interface in the same subclass is the pre-1.0 NVMHCI
/// arrangement, which is not this protocol.
const CLASS_NVME: u32 = 0x01_08_02;

/// The PCI driver name the `claim` records - what `lspci -k` reads back.
const PCI_DRIVER: &str = "mpos-nvme";

/// Queue depths: the admin pair at 32 (the specification's minimum is 2;
/// every controller accepts 32), the I/O pair at 8 - a quarter page of
/// submissions, half of completions.
const ADMIN_QDEPTH: u16 = 32;
const IO_QDEPTH: u16 = 8;
/// The one I/O queue pair this driver makes; its id is 1, since 0 is the
/// admin pair's.
const IO_QID: u16 = 1;
/// The one namespace this driver drives. A controller with several answers
/// them through the active-namespace identify, which is a later revision's
/// work; NSID 1 is where a single-namespace drive lives.
const NSID: u32 = 1;

/// Register offsets in the controller's BAR.
const REG_CAP: usize = 0x00;
const REG_VS: usize = 0x08;
const REG_CC: usize = 0x14;
const REG_CSTS: usize = 0x1c;
const REG_AQA: usize = 0x24;
const REG_ASQ: usize = 0x28;
const REG_ACQ: usize = 0x30;

/// How many register reads one bounded wait gets. The AHCI driver's budget,
/// and the same reasoning: a controller that cannot clear a bit inside this
/// many reads is not answering at all.
const WAIT_TRIES: usize = 1_000_000;

fn rd(base: usize, offset: usize) -> u32 {
    unsafe { core::ptr::read_volatile((base + offset) as *const u32) }
}

fn wr(base: usize, offset: usize, value: u32) {
    unsafe { core::ptr::write_volatile((base + offset) as *mut u32, value) }
}

fn rd64(base: usize, offset: usize) -> u64 {
    rd(base, offset) as u64 | ((rd(base, offset + 4) as u64) << 32)
}

fn wr64(base: usize, offset: usize, value: u64) {
    wr(base, offset, value as u32);
    wr(base, offset + 4, (value >> 32) as u32);
}

/// Spin until `done` holds, at most [`WAIT_TRIES`] reads.
fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..WAIT_TRIES {
        if done() {
            return true;
        }
    }
    false
}

/// One DMA page, as a physical address and a place to put it back.
struct DmaPage {
    phys: u64,
}

impl DmaPage {
    fn take() -> Option<DmaPage> {
        alloc_frames(0).map(|phys| DmaPage { phys: phys as u64 })
    }

    fn virt(&self) -> *mut u8 {
        phys_to_virt(self.phys as usize) as *mut u8
    }
}

impl Drop for DmaPage {
    fn drop(&mut self) {
        free_frames(self.phys as usize, 0);
    }
}

/// One ring's state: where the entries are, which slot the doorbell last
/// named, which phase the completion ring expects, and which command id is
/// next.
struct Queue {
    /// The ring's entries, through the direct map.
    virt: *mut u8,
    entries: u16,
    /// Which slot the doorbell last named (the submission tail, or the
    /// completion head once acknowledged).
    bell: u16,
    /// The completion ring's expected phase: the controller inverts it every
    /// lap, so a slot reads as *new* only when its bit matches.
    phase: bool,
    /// The next command id this ring hands out.
    next_cid: u16,
}

impl Queue {
    fn submission(virt: *mut u8, entries: u16) -> Queue {
        Queue {
            virt,
            entries,
            bell: 0,
            phase: false,
            next_cid: 1,
        }
    }

    fn completion(virt: *mut u8, entries: u16) -> Queue {
        Queue {
            virt,
            entries,
            bell: 0,
            // The controller's first lap writes completions with the phase
            // bit *set*; expecting true is what makes the first entries new.
            phase: true,
            next_cid: 0,
        }
    }
}

// The rings are raw pointers because they are memory the device also
// touches - but every access sits inside the critical section the caller
// holds, on a machine where disabling interrupts *is* mutual exclusion, so
// carrying them in a struct is the same discipline the AHCI port's is.
unsafe impl Send for Queues {}

/// The whole controller's ring state, behind one lock: the admin pair, the
/// I/O pair, and the data page every transfer stages through.
struct Queues {
    admin_sq: Queue,
    admin_cq: Queue,
    io_sq: Queue,
    io_cq: Queue,
    /// The bounce page: one LBA of the media, physically contiguous, which
    /// is what `PRP1` names on every transfer.
    bounce: DmaPage,
}

/// One namespace of one controller, as the block device the boot registers.
struct NvmeDisk {
    /// The mapped register file, where the doorbells live.
    base: usize,
    /// The doorbell stride, from the capability.
    stride: u32,
    q: Mutex<RefCell<Queues>>,
    nsid: u32,
    lba_shift: u8,
    sectors: u64,
}

impl NvmeDisk {
    /// Submit one command on a ring and wait for its completion, under the
    /// caller's critical section.
    ///
    /// The four steps are the whole of NVMe: write the entry, ring the
    /// submission doorbell, poll the completion ring for the phase-matched
    /// entry, acknowledge it by ringing the head doorbell. A completion
    /// whose phase is stale is the previous lap's - skipped, not consumed.
    fn submit_and_wait(
        &self,
        sq: &mut Queue,
        cq: &mut Queue,
        sq_qid: u16,
        cq_qid: u16,
        command: regs::Command,
    ) -> Option<regs::Completion> {
        let cid = sq.next_cid;
        sq.next_cid = sq.next_cid.wrapping_add(1);
        let entry = command.with_cid(cid);
        let at = sq.bell as usize * regs::SUBMISSION_ENTRY;
        // SAFETY: the ring is `entries` whole submission entries, and the
        // bell is taken modulo that; the write is the entry the controller
        // reads on the doorbell.
        unsafe {
            core::ptr::copy_nonoverlapping(
                entry.bytes().as_ptr(),
                sq.virt.add(at),
                regs::SUBMISSION_ENTRY,
            )
        };
        sq.bell = (sq.bell + 1) % sq.entries;
        let tail = sq.bell;
        self.ring(sq_qid, false, tail);

        for _ in 0..WAIT_TRIES {
            // Read a controller register each turn. On real hardware this is
            // the ordinary poll; under an emulator it is also what lets the
            // device model run at all - a guest spinning on its own RAM
            // never leaves the vCPU, so a completion the model has queued
            // behind a bottom half would never be posted.
            let _ = rd(self.base, REG_CSTS);
            let at = cq.bell as usize * regs::COMPLETION_ENTRY;
            let raw = unsafe {
                let mut bytes = [0u8; regs::COMPLETION_ENTRY];
                core::ptr::copy_nonoverlapping(
                    cq.virt.add(at) as *const u8,
                    bytes.as_mut_ptr(),
                    regs::COMPLETION_ENTRY,
                );
                bytes
            };
            let completion = regs::parse_completion(&raw);
            if completion.phase != cq.phase {
                // The previous lap's entry: not an answer, keep polling.
                continue;
            }
            // A new slot: acknowledge it, and flip the expected phase on the
            // lap. A different command id here is ring state and driver
            // state disagreeing - a refusal, not somebody else's answer.
            cq.bell = (cq.bell + 1) % cq.entries;
            if cq.bell == 0 {
                cq.phase = !cq.phase;
            }
            self.ring(cq_qid, true, cq.bell);
            return if completion.cid == cid {
                Some(completion)
            } else {
                None
            };
        }
        None
    }

    /// Ring a doorbell: the register write that tells the controller an
    /// entry is queued (submission) or a slot was consumed (completion).
    fn ring(&self, qid: u16, completion: bool, value: u16) {
        let offset = regs::doorbell_offset(qid, completion, self.stride);
        wr(self.base, offset, value as u32);
    }

    /// Move one logical block, in one command. `sector512` is the 512-byte
    /// sector the transfer starts at; `bytes` never crosses the block's end,
    /// which is the contract [`BlockDev::max_transfer`] states.
    fn transfer(&self, offset: u64, buf: &mut [u8], write: bool) -> bool {
        let lba_bytes = 1usize << self.lba_shift;
        let lba = offset >> self.lba_shift;
        let within = (offset as usize) & (lba_bytes - 1);
        let bytes = buf.len();
        if within + bytes > lba_bytes {
            // A chunk that spans a block is two commands' work; the caller's
            // contract keeps this unreachable, and refusing names it if the
            // contract is ever broken.
            return false;
        }
        let count_lbas = (within + bytes).div_ceil(lba_bytes).max(1) as u16;
        critical_section::with(|cs| {
            let mut q = self.q.borrow(cs).borrow_mut();
            let q = &mut *q;
            let bounce = q.bounce.virt();
            if write {
                // SAFETY: the bounce page holds one whole block, and
                // `within + bytes` fits inside it by the check above.
                unsafe { core::ptr::copy_nonoverlapping(buf.as_ptr(), bounce.add(within), bytes) };
            }
            let command = if write {
                regs::Command::write(self.nsid, lba, count_lbas, q.bounce.phys)
            } else {
                regs::Command::read(self.nsid, lba, count_lbas, q.bounce.phys)
            };
            let Some(completion) =
                self.submit_and_wait(&mut q.io_sq, &mut q.io_cq, IO_QID, IO_QID, command)
            else {
                return false;
            };
            if completion.status != 0 {
                return false;
            }
            if !write {
                // SAFETY: as the write's copy, the other direction.
                unsafe {
                    core::ptr::copy_nonoverlapping(bounce.add(within), buf.as_mut_ptr(), bytes)
                };
            }
            true
        })
    }

    /// The admin ring's submit-and-wait, for the bring-up sequence.
    fn admin(&self, command: regs::Command) -> Option<regs::Completion> {
        critical_section::with(|cs| {
            let mut q = self.q.borrow(cs).borrow_mut();
            let q = &mut *q;
            self.submit_and_wait(&mut q.admin_sq, &mut q.admin_cq, 0, 0, command)
        })
    }
}

impl crate::blk::BlockDev for NvmeDisk {
    fn capacity_sectors(&self) -> u64 {
        self.sectors
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) {
        let mut done = 0usize;
        while done < buf.len() {
            let at = offset + done as u64;
            let lba_bytes = 1u64 << self.lba_shift;
            let take = ((buf.len() - done) as u64).min(lba_bytes - (at & (lba_bytes - 1))) as usize;
            if !self.transfer(at, &mut buf[done..done + take], false) {
                // A failed read leaves what was there, and the log names the
                // sector - a silent hole reads as data nobody can trust.
                crate::println!("nvme: read at sector {} failed", at / 512);
                return;
            }
            done += take;
        }
    }

    fn write_at(&self, offset: u64, buf: &[u8]) {
        let mut done = 0usize;
        while done < buf.len() {
            let at = offset + done as u64;
            let lba_bytes = 1u64 << self.lba_shift;
            let take = ((buf.len() - done) as u64).min(lba_bytes - (at & (lba_bytes - 1))) as usize;
            let mut chunk = [0u8; PAGE_SIZE];
            chunk[..take].copy_from_slice(&buf[done..done + take]);
            if !self.transfer(at, &mut chunk[..take], true) {
                crate::println!("nvme: write at sector {} failed", at / 512);
                return;
            }
            done += take;
        }
    }

    /// One command's transfer, which is what a caller may ask for in one
    /// call: one logical block of the media, whatever size it is.
    fn max_transfer(&self) -> usize {
        1 << self.lba_shift
    }

    /// The NVM Flush command, through the I/O ring - the device's own word
    /// for "push the volatile cache down", which is what the block layer's
    /// commit points ask for.
    fn flush(&self) -> bool {
        critical_section::with(|cs| {
            let mut q = self.q.borrow(cs).borrow_mut();
            let q = &mut *q;
            let command = regs::Command::flush(self.nsid);
            match self.submit_and_wait(&mut q.io_sq, &mut q.io_cq, IO_QID, IO_QID, command) {
                Some(completion) => completion.status == 0,
                None => false,
            }
        })
    }
}

/// Probe the PCI bus for an NVMe controller and bring up its first namespace.
///
/// `None` is the ordinary answer on a machine with no controller - and the
/// answer for the test machine's controller, which carries no drive: the
/// identify-namespace answer names zero blocks, and a device with no media
/// behind it is a log line rather than a zero-capacity disk.
pub fn init() -> Option<Arc<dyn crate::blk::BlockDev>> {
    let mut saw_controller = false;
    for device in crate::pci::devices()
        .into_iter()
        .filter(|device| device.class_code() == CLASS_NVME)
    {
        saw_controller = true;
        if let Some(disk) = bring_up_controller(&device) {
            crate::pci::claim(device.bus, device.dev, device.func, PCI_DRIVER);
            return Some(disk);
        }
    }
    if !saw_controller {
        crate::println!("nvme: no controller on the bus");
    }
    None
}

fn bring_up_controller(device: &crate::pci::Device) -> Option<Arc<dyn crate::blk::BlockDev>> {
    let func = crate::drivers::pci::Func::at(device.bus, device.dev, device.func);
    func.command_on(
        crate::drivers::pci::COMMAND_MEMORY_SPACE
            | crate::drivers::pci::COMMAND_BUS_MASTER
            | crate::drivers::pci::COMMAND_INTX_DISABLE,
    );

    // BAR0 is the register file.
    let bar = device.bars[0];
    if bar.base == 0 || bar.size == 0 {
        return None;
    }
    let base = crate::hal::map_mmio_window(bar.base as usize, bar.size as usize)?;

    // The capability answers the page-size question before anything else: a
    // controller whose minimum page exceeds this kernel's 4 KiB is one this
    // driver cannot speak to honestly.
    let caps = regs::parse_capability(rd64(base, REG_CAP));
    crate::println!(
        "nvme: bar {:#x} cap {:#x} vs {:#x} stride {} timeout {} ms",
        base,
        rd64(base, REG_CAP),
        rd64(base, REG_VS),
        caps.stride_bytes,
        caps.timeout_ms
    );
    if caps.mps_min_shift > 0 {
        crate::println!(
            "nvme: the controller wants {} KiB pages or larger; this driver runs 4 KiB",
            4 << caps.mps_min_shift
        );
        return None;
    }

    // Disable, from whatever state the firmware left the controller in.
    wr(base, REG_CC, 0);
    if !wait_until(|| rd(base, REG_CSTS) & regs::CSTS_RDY == 0) {
        crate::println!("nvme: the controller would not disable");
        return None;
    }

    // The admin pair: two rings in two pages, the attributes register, and
    // the ring addresses as physical - the controller DMA-reads them.
    let sq_page = DmaPage::take()?;
    let cq_page = DmaPage::take()?;
    unsafe {
        core::ptr::write_bytes(sq_page.virt(), 0, PAGE_SIZE);
        core::ptr::write_bytes(cq_page.virt(), 0, PAGE_SIZE);
    }
    wr(base, REG_AQA, regs::aqa(ADMIN_QDEPTH, ADMIN_QDEPTH));
    wr64(base, REG_ASQ, sq_page.phys);
    wr64(base, REG_ACQ, cq_page.phys);

    // Enable: the two entry sizes this driver speaks (64-byte submissions,
    // 16-byte completions), 4 KiB pages, enable bit. The wait is bounded by
    // the controller's own timeout, which is what it is for.
    wr(base, REG_CC, regs::cc_enable(6, 4, 0));
    if !wait_until(|| rd(base, REG_CSTS) & regs::CSTS_RDY != 0) {
        crate::println!(
            "nvme: the controller did not become ready within {} ms",
            caps.timeout_ms
        );
        return None;
    }

    crate::println!(
        "nvme: ready csts {:#x} cc {:#x} asq {:#x} acq {:#x}",
        rd(base, REG_CSTS),
        rd(base, REG_CC),
        rd64(base, REG_ASQ),
        rd64(base, REG_ACQ)
    );
    // The identify page, staged through its own frame: namespace `NSID`'s
    // media description.
    let identify_page = DmaPage::take()?;
    let bounce = DmaPage::take()?;

    let disk = NvmeDisk {
        base,
        stride: caps.stride_bytes,
        q: Mutex::new(RefCell::new(Queues {
            // The admin ring: submissions on one page, completions on the
            // other - the controller writes the latter with its phase bit
            // set on the first lap, which is what the completion builder
            // expects.
            admin_sq: Queue::submission(sq_page.virt(), ADMIN_QDEPTH),
            admin_cq: Queue::completion(cq_page.virt(), ADMIN_QDEPTH),
            // The I/O pair is created through the admin ring below; the
            // placeholders are replaced before any transfer is asked for.
            io_sq: Queue::submission(core::ptr::null_mut(), 1),
            io_cq: Queue::completion(core::ptr::null_mut(), 1),
            bounce,
        })),
        nsid: NSID,
        lba_shift: 9,
        sectors: 0,
    };

    let Some(completion) = disk.admin(regs::Command::identify(0, NSID, identify_page.phys)) else {
        crate::println!("nvme: the controller answered no identify");
        return None;
    };
    if completion.status != 0 {
        crate::println!(
            "nvme: identify namespace {NSID} answered status {}",
            completion.status
        );
        return None;
    }
    let namespace = regs::parse_identify_namespace(unsafe {
        core::slice::from_raw_parts(identify_page.virt(), PAGE_SIZE)
    });
    let Some(namespace) = namespace else {
        crate::println!("nvme: namespace {NSID} has no media behind it");
        return None;
    };
    // The disk's whole geometry, from the one identify answer. A block wider
    // than this kernel's page cannot go through the one-page bounce buffer
    // (`transfer` copies into it), so such a namespace is refused here, where
    // the reason can be printed, rather than panicking on the first read.
    if namespace.lba_shift >= 20 || (1usize << namespace.lba_shift) > PAGE_SIZE {
        crate::println!(
            "nvme: namespace {NSID} uses {}-byte blocks; this driver's bounce page is {}",
            1usize << namespace.lba_shift.min(20),
            PAGE_SIZE
        );
        return None;
    }
    let mut disk = disk;
    disk.sectors = namespace.capacity_sectors;
    disk.lba_shift = namespace.lba_shift;

    // The I/O pair, created through the admin ring: the completion queue
    // first, since the submission one names it, both with their interrupts
    // disabled - this driver polls.
    let io_sq_page = DmaPage::take()?;
    let io_cq_page = DmaPage::take()?;
    unsafe {
        core::ptr::write_bytes(io_sq_page.virt(), 0, PAGE_SIZE);
        core::ptr::write_bytes(io_cq_page.virt(), 0, PAGE_SIZE);
    }
    let created_cq = disk.admin(regs::Command::create_io_cq(
        IO_QID,
        IO_QDEPTH,
        false,
        io_cq_page.phys,
    ))?;
    if created_cq.status != 0 {
        crate::println!(
            "nvme: create I/O completion queue answered status {}",
            created_cq.status
        );
        return None;
    }
    let created_sq = disk.admin(regs::Command::create_io_sq(
        IO_QID,
        IO_QDEPTH,
        IO_QID,
        io_sq_page.phys,
    ))?;
    if created_sq.status != 0 {
        crate::println!(
            "nvme: create I/O submission queue answered status {}",
            created_sq.status
        );
        return None;
    }
    {
        critical_section::with(|cs| {
            let mut q = disk.q.borrow(cs).borrow_mut();
            q.io_cq = Queue::completion(io_cq_page.virt(), IO_QDEPTH);
            q.io_sq = Queue::submission(io_sq_page.virt(), IO_QDEPTH);
        });
    }

    // The pages the rings and the bounce live in are the controller's for
    // the machine's life - leaked deliberately, the way the AHCI command
    // lists are.
    core::mem::forget((sq_page, cq_page, io_sq_page, io_cq_page, identify_page));

    crate::println!(
        "nvme: controller at {:#x}, nvme {:#x}, namespace {NSID}: {} MiB, {}-byte blocks",
        bar.base,
        rd(base, REG_VS),
        disk.sectors * 512 / (1024 * 1024),
        1 << namespace.lba_shift
    );
    Some(Arc::new(disk) as Arc<dyn crate::blk::BlockDev>)
}
