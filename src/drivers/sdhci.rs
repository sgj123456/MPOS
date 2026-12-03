//! The SDHCI host controller, driving an eMMC card as a block device.
//!
//! The third real-machine disk, after AHCI and NVMe, and the simplest of the
//! three: the controller is a flat register file with a 32-bit *buffer port*,
//! so a transfer is a command-word write followed by one word at a time in
//! or out of that port. There is no ring, no command table and no DMA page of
//! this driver's own - PIO is the whole data path, which is why this module is
//! short enough to sit beside the two that build structures.
//!
//! The shape follows the AHCI and NVMe drivers where the questions are the
//! same: **transfers are polled**, inside one critical section, with every
//! wait bounded (`WAIT_TRIES`); the card is spoken to in the eMMC dialect with
//! a 512-byte extended CSD; and a machine with no controller - or a controller
//! with no card in its slot - gets a log line and no device, because nothing
//! in the boot depends on this disk existing.
//!
//! The register vocabulary, the command words and the extended-CSD decode are
//! `crates/sdhci`'s - host-tested; this module is the mapped window and the
//! polls.

use alloc::sync::Arc;
use core::cell::RefCell;
use critical_section::Mutex;

use crate::sdhci::{self as sdhci, ExtCsd, ResponseType};
use sdhci::regs;

use sdhci::{clock, normal, present, reset};

/// The PCI class this driver claims: base class 0x08 (system peripheral),
/// subclass 0x05 (SD host controller).
const CLASS_BASE: u8 = 0x08;
const SUBCLASS_SD: u8 = 0x05;

/// The PCI driver name `claim` records - what `lspci -k` reads back.
const PCI_DRIVER: &str = "mpos-sdhci";

/// Every wait is bounded, in poll iterations. A controller with no card in
/// the slot is the ordinary reason one runs out.
const WAIT_TRIES: usize = 1_000_000;

/// The clock the card is initialised at, and the one it is moved to once it
/// is selected. The card's own maximum is not negotiated: 25 MHz is the
/// default-speed rate every eMMC answers.
const INIT_HZ: u32 = 400_000;
const DATA_HZ: u32 = 25_000_000;

fn rd32(base: usize, offset: u16) -> u32 {
    unsafe { core::ptr::read_volatile((base + offset as usize) as *const u32) }
}

fn wr32(base: usize, offset: u16, value: u32) {
    unsafe { core::ptr::write_volatile((base + offset as usize) as *mut u32, value) }
}

fn rd16(base: usize, offset: u16) -> u16 {
    unsafe { core::ptr::read_volatile((base + offset as usize) as *const u16) }
}

fn wr16(base: usize, offset: u16, value: u16) {
    unsafe { core::ptr::write_volatile((base + offset as usize) as *mut u16, value) }
}

fn rd8(base: usize, offset: u16) -> u8 {
    unsafe { core::ptr::read_volatile((base + offset as usize) as *const u8) }
}

fn wr8(base: usize, offset: u16, value: u8) {
    unsafe { core::ptr::write_volatile((base + offset as usize) as *mut u8, value) }
}

/// One brought-up card: the mapped window plus the card's own numbers.
struct Card {
    base: usize,
    rca: u16,
    sectors: u64,
    /// One page the SDMA engine reads from and writes to. A block transfer is
    /// one sector, so the whole request fits, and the engine names it by
    /// physical address - the card cannot be asked to reach a virtual one.
    bounce: usize,
    /// Whether a command's argument is a sector number or a byte offset. A
    /// high-capacity card (OCR bit 30) takes sectors; one that never set the
    /// bit takes a byte address, and the eMMC QEMU models is the second kind,
    /// so the same `CMD17`/`CMD24` argument means two different places
    /// depending on the card. The trace that caught it: a write of sector 100
    /// arrived at byte 100.
    byte_addressed: bool,
}

impl Card {
    /// Poll `PRESENT_STATE` until both inhibit bits are clear and, when asked,
    /// nothing else is being asked of the port.
    fn wait_idle(&self) -> bool {
        for _ in 0..WAIT_TRIES {
            let state = rd32(self.base, regs::PRESENT_STATE);
            if state & (present::COMMAND_INHIBIT | present::DATA_INHIBIT) == 0 {
                return true;
            }
        }
        false
    }

    /// Wait for the command path alone to drain. A data command holds
    /// `DATA_INHIBIT` for its whole transfer, so waiting for the *present
    /// state* to go idle after issuing one waits for the transfer the caller
    /// has not started feeding yet.
    fn wait_command_idle(&self) -> bool {
        for _ in 0..WAIT_TRIES {
            if rd32(self.base, regs::PRESENT_STATE) & present::COMMAND_INHIBIT == 0 {
                return true;
            }
        }
        false
    }

    /// Write the clock control for a target rate, computed from the
    /// controller's own base clock, and wait for the internal clock to lock.
    fn set_clock(&self, target_hz: u32) -> bool {
        let caps = rd32(self.base, regs::CAPABILITIES);
        let base_mhz = (caps >> 8) & 0xff;
        if base_mhz == 0 {
            return false;
        }
        let base_hz = base_mhz * 1_000_000;
        // SDCLK = base / (2 * divider), and the divider field is at least 1.
        let divider = (base_hz / (2 * target_hz)).clamp(1, 0xff) as u16;
        wr16(self.base, regs::CLOCK, 0);
        wr16(
            self.base,
            regs::CLOCK,
            clock::INTERNAL_ENABLE | (divider << clock::DIVIDER_SHIFT),
        );
        let mut stable = false;
        for _ in 0..WAIT_TRIES {
            if rd16(self.base, regs::CLOCK) & clock::INTERNAL_STABLE != 0 {
                stable = true;
                break;
            }
        }
        if !stable {
            return false;
        }
        wr16(
            self.base,
            regs::CLOCK,
            clock::INTERNAL_ENABLE
                | clock::INTERNAL_STABLE
                | clock::SD_CLOCK_ENABLE
                | (divider << clock::DIVIDER_SHIFT),
        );
        true
    }

    /// Clear every status bit this driver reads, returning what was there.
    fn take_status(&self) -> u16 {
        let normal = rd16(self.base, regs::NORMAL_INT_STATUS);
        let error = rd16(self.base, regs::ERROR_INT_STATUS);
        wr16(self.base, regs::NORMAL_INT_STATUS, normal);
        wr16(self.base, regs::ERROR_INT_STATUS, error);
        let _ = error;
        normal
    }

    fn wait_status(&self, bits: u16) -> bool {
        for _ in 0..WAIT_TRIES {
            if rd16(self.base, regs::NORMAL_INT_STATUS) & bits != 0 {
                return true;
            }
            if rd16(self.base, regs::ERROR_INT_STATUS) != 0 {
                return false;
            }
        }
        false
    }

    /// Issue a command with no data phase and answer its response registers.
    fn command(&self, index: u8, argument: u32, response: ResponseType) -> Option<[u32; 4]> {
        if !self.wait_idle() {
            return None;
        }
        let _ = self.take_status();
        wr32(self.base, regs::ARGUMENT, argument);
        wr16(self.base, regs::TRANSFER_MODE, 0);
        wr16(
            self.base,
            regs::COMMAND,
            sdhci::command_word(index, response, false),
        );
        if !self.wait_idle() {
            return None;
        }
        if response != ResponseType::None && !self.wait_status(normal::COMMAND_COMPLETE) {
            return None;
        }
        if rd16(self.base, regs::ERROR_INT_STATUS) != 0 {
            let _ = self.take_status();
            return None;
        }
        let mut out = [0u32; 4];
        for (slot, offset) in regs::RESPONSE.iter().enumerate() {
            out[slot] = rd32(self.base, *offset);
        }
        let _ = self.take_status();
        Some(out)
    }

    /// The argument a block command takes for `lba`: a sector number on a
    /// high-capacity card, a byte address on one that never claimed it.
    fn address(&self, lba: u64) -> u32 {
        if self.byte_addressed {
            (lba * 512) as u32
        } else {
            lba as u32
        }
    }

    /// Read `count` blocks of 512 bytes starting at `lba` into `buf`.
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> bool {
        let count = buf.len() / 512;
        let command = if count > 1 { 18 } else { 17 };
        self.read_transfer(command, self.address(lba), count, buf)
    }

    /// Write `count` blocks of 512 bytes starting at `lba` from `buf`.
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> bool {
        let count = buf.len() / 512;
        let command = if count > 1 { 25 } else { 24 };
        self.write_transfer(command, self.address(lba), count, buf)
    }

    /// The read half of a data command: `command` may be a block read
    /// (`17`) or the extended-CSD read (`8`), which names its argument
    /// differently but moves one block the same way.
    ///
    /// The transfer is one SDMA block: the card fills a page by physical
    /// address and the driver copies it out. The buffer port is not used - it
    /// is one word per read from a FIFO whose fill state the controller keeps
    /// across commands, so a path that is a few bytes out of step there reads
    /// its neighbour's bytes rather than its own, which is a corruption the
    /// pin below is written to catch.
    fn read_transfer(&self, command: u8, argument: u32, count: usize, buf: &mut [u8]) -> bool {
        if count != 1 || buf.len() < 512 {
            return false;
        }
        if !self.wait_idle() {
            return false;
        }
        let _ = self.take_status();
        let bounce = crate::mm::phys_to_virt(self.bounce);
        wr32(self.base, regs::SDMA, self.bounce as u32);
        wr16(self.base, regs::BLOCK_SIZE, sdhci::block_size(512));
        wr16(self.base, regs::BLOCK_COUNT, 1);
        wr16(
            self.base,
            regs::TRANSFER_MODE,
            sdhci::transfer_mode_dma(true),
        );
        wr32(self.base, regs::ARGUMENT, argument);
        wr16(
            self.base,
            regs::COMMAND,
            sdhci::command_word(command, ResponseType::Short, true),
        );
        if !self.wait_command_idle() {
            crate::println!("sdhci: the read command would not start");
            return false;
        }
        let done = self.wait_status(normal::TRANSFER_COMPLETE);
        let _ = self.take_status();
        if done {
            buf[..512]
                .copy_from_slice(unsafe { core::slice::from_raw_parts(bounce as *const u8, 512) });
        }
        done
    }

    /// Write `count` blocks of 512 bytes starting at `lba` from `buf`, the
    /// same one-block SDMA exchange the read path makes.
    fn write_transfer(&self, command: u8, argument: u32, count: usize, buf: &[u8]) -> bool {
        if count != 1 || buf.len() < 512 {
            return false;
        }
        if !self.wait_idle() {
            return false;
        }
        let _ = self.take_status();
        let bounce = crate::mm::phys_to_virt(self.bounce);
        unsafe {
            core::ptr::copy_nonoverlapping(buf.as_ptr(), bounce as *mut u8, 512);
        }
        wr32(self.base, regs::SDMA, self.bounce as u32);
        wr16(self.base, regs::BLOCK_SIZE, sdhci::block_size(512));
        wr16(self.base, regs::BLOCK_COUNT, 1);
        wr16(
            self.base,
            regs::TRANSFER_MODE,
            sdhci::transfer_mode_dma(false),
        );
        wr32(self.base, regs::ARGUMENT, argument);
        wr16(
            self.base,
            regs::COMMAND,
            sdhci::command_word(command, ResponseType::Short, true),
        );
        if !self.wait_command_idle() {
            crate::println!("sdhci: the write command would not start");
            return false;
        }
        let done = self.wait_status(normal::TRANSFER_COMPLETE);
        let _ = self.take_status();
        done
    }

    /// Bring the card up through its power-on handshake and read its extended
    /// CSD for the sector count.
    fn bring_up(&mut self) -> Option<ExtCsd> {
        // Reset the whole host controller, then power and time it out.
        wr8(self.base, regs::SOFTWARE_RESET, reset::ALL);
        for _ in 0..WAIT_TRIES {
            if rd8(self.base, regs::SOFTWARE_RESET) & reset::ALL == 0 {
                break;
            }
        }
        wr8(self.base, regs::TIMEOUT, 0x0e);
        wr8(self.base, regs::POWER, 0x0f);
        if !self.set_clock(INIT_HZ) {
            crate::println!("sdhci: the clock did not lock");
            return None;
        }
        // Status bits are gated by their enable registers; the driver polls
        // the status registers, so every bit it polls has to be enabled.
        wr16(self.base, regs::NORMAL_INT_ENABLE, 0xffff);
        wr16(self.base, regs::ERROR_INT_ENABLE, 0xffff);
        wr16(self.base, regs::NORMAL_INT_SIGNAL, 0);
        wr16(self.base, regs::ERROR_INT_SIGNAL, 0);

        // CMD0: go to idle. No response, no checks.
        if self.command(0, 0, ResponseType::None).is_none() {
            crate::println!("sdhci: CMD0 failed");
            return None;
        }

        // CMD1: ask for sector addressing at 3.3 V until the card's busy bit
        // says its power-up finished. The OCR it answers says whether the
        // card took the offer: bit 30 is the capacity, and a card that leaves
        // it clear is addressed in bytes.
        let mut powered = false;
        let mut byte_addressed = true;
        for _ in 0..100 {
            let response = self.command(
                1,
                sdhci::OCR_SECTOR_MODE | sdhci::OCR_VOLTAGE_3_3,
                ResponseType::Short,
            )?;
            if response[0] & sdhci::OCR_BUSY != 0 {
                powered = true;
                byte_addressed = response[0] & sdhci::OCR_SECTOR_MODE == 0;
                break;
            }
        }
        if !powered {
            crate::println!("sdhci: the card never left its power-up");
            return None;
        }
        self.byte_addressed = byte_addressed;

        // CMD2: send the CID (long response; the number is not needed).
        if self.command(2, 0, ResponseType::Long).is_none() {
            crate::println!("sdhci: CMD2 failed");
            return None;
        }

        // CMD3: the card answers with the relative address it will be known
        // by, in the high half of the response.
        let Some(response) = self.command(3, sdhci::rca_argument(1), ResponseType::Short) else {
            crate::println!("sdhci: CMD3 failed");
            return None;
        };
        self.rca = ((response[0] >> 16) & 0xffff) as u16;
        if self.rca == 0 {
            self.rca = 1;
        }

        // CMD7: select it. The busy line follows, hence ShortBusy.
        self.command(7, sdhci::rca_argument(self.rca), ResponseType::ShortBusy)?;

        // CMD8: read the 512-byte extended CSD through the buffer port.
        let mut page = [0u8; sdhci::EXT_CSD_BYTES];
        if !self.read_transfer(8, 0, 1, &mut page) {
            crate::println!("sdhci: the extended CSD would not read");
            return None;
        }
        let Some(csd) = sdhci::parse_ext_csd(&page) else {
            crate::println!("sdhci: the extended CSD named no media");
            return None;
        };

        // CMD16: fix the block length at 512 bytes.
        self.command(16, 512, ResponseType::Short)?;

        if !self.set_clock(DATA_HZ) {
            crate::println!("sdhci: the data clock did not lock");
        }
        Some(csd)
    }
}

/// The card as the block layer sees it.
pub struct SdDisk {
    card: Mutex<RefCell<Card>>,
}

impl SdDisk {
    fn with<T>(&self, f: impl FnOnce(&mut Card) -> T) -> T {
        critical_section::with(|cs| f(&mut self.card.borrow(cs).borrow_mut()))
    }
}

impl crate::blk::BlockDev for SdDisk {
    fn max_transfer(&self) -> usize {
        // QEMU's eMMC card answers the single-block commands (`CMD17`/`CMD24`)
        // and has no multi-block entry at all, and a real card's multi-block
        // form needs `CMD23` first; every request is therefore one sector.
        sdhci::EXT_CSD_BYTES
    }

    fn capacity_sectors(&self) -> u64 {
        self.with(|card| card.sectors)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) {
        let mut done = 0usize;
        for chunk in buf.chunks_mut(sdhci::EXT_CSD_BYTES) {
            let ok = self.with(|card| card.read_blocks((offset + done as u64) / 512, chunk));
            if !ok {
                crate::println!(
                    "sdhci: read at sector {} failed",
                    (offset + done as u64) / 512
                );
                return;
            }
            done += chunk.len();
        }
    }

    fn write_at(&self, offset: u64, buf: &[u8]) {
        let mut done = 0usize;
        for chunk in buf.chunks(sdhci::EXT_CSD_BYTES) {
            let ok = self.with(|card| card.write_blocks((offset + done as u64) / 512, chunk));
            if !ok {
                crate::println!(
                    "sdhci: write at sector {} failed",
                    (offset + done as u64) / 512
                );
                return;
            }
            done += chunk.len();
        }
    }
}

/// Probe the PCI bus for an SDHCI controller and bring up the card in it.
pub fn init() -> Option<Arc<dyn crate::blk::BlockDev>> {
    let mut saw_controller = false;
    for device in crate::pci::devices()
        .into_iter()
        .filter(|device| device.class == CLASS_BASE && device.subclass == SUBCLASS_SD)
    {
        saw_controller = true;
        if let Some(disk) = bring_up_controller(&device) {
            crate::pci::claim(device.bus, device.dev, device.func, PCI_DRIVER);
            return Some(disk);
        }
    }
    if !saw_controller {
        crate::println!("sdhci: no controller on the bus");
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
    let bar = device.bars[0];
    if bar.base == 0 || bar.size == 0 {
        crate::println!("sdhci: BAR0 decodes nothing");
        return None;
    }
    let base = crate::hal::map_mmio_window(bar.base as usize, bar.size as usize)?;
    // SDMA names the buffer by physical address, so the card gets one page of
    // its own to exchange a block through.
    let bounce = crate::mm::alloc_frames(0)?;
    let mut card = Card {
        base,
        rca: 1,
        sectors: 0,
        bounce,
        byte_addressed: true,
    };
    let csd = card.bring_up()?;
    card.sectors = csd.sector_count as u64;
    crate::println!(
        "sdhci: eMMC at {:#x}, {} sectors ({} MiB), bus width {}",
        base,
        card.sectors,
        card.sectors * 512 / (1024 * 1024),
        csd.bus_width + 1
    );
    Some(Arc::new(SdDisk {
        card: Mutex::new(RefCell::new(card)),
    }))
}
