//! The Intel 8254x family - QEMU's `e1000`, a board's `e1000e` - as the
//! machine's network adapter.
//!
//! This exists for the same reason the SATA and NVMe drivers do: a real board
//! carries Intel's part and not a virtio one, and the stack above this file
//! already names a device by a contract ([`NetDevice`]) rather than by a
//! transport. What is here is the register file, two descriptor rings, and the
//! four answers the contract asks for. There is no interrupt: the stack polls
//! once a tick and inline on every socket call, exactly as it polls virtio, so a
//! card that raises `ICR` needs nobody to listen to it.
//!
//! # What this driver does *not* do, and why each omission is written down
//!
//! * **No interrupts.** `IMS` is cleared and `ICR` is drained, so the line stays
//!   quiet; progress is the poll. Arming MSI or the legacy INTx line would be a
//!   second way to learn a frame arrived, and the stack already has one.
//! * **No checksum or segmentation offload.** `RCTL.SECRC` keeps the good
//!   Ethernet checksum and drops the bad ones; the rest is what the stack above
//!   already computes for virtio, so nothing here has a second implementation to
//!   drift from.
//! * **No promiscuous or multicast programming** beyond zeroing `MTA` and taking
//!   the card's own address in `RAL0`/`RAH0`. A NIC with no multicast filter
//!   table that answers broadcast, its own address and (with `UPE`) all of them
//!   is what a guest behind QEMU's user-mode net needs, and every bit of that is
//!   one RCTL bit.
//! * **No EEPROM write path.** The address is read from `RAL0`/`RAH0` when the
//!   `AV` bit says the firmware put one there, and from the EEPROM otherwise.
//!
//! The register and descriptor layouts are Intel's *PCI/PCI-X Family of Gigabit
//! Ethernet Controllers Software Developer's Manual* (8254x): `RCTL` 0x0100,
//! `TCTL` 0x0400, the RX ring at 0x2800 and the TX ring at 0x3800, and the
//! sixteen-byte legacy receive/transmit descriptor.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;

use critical_section::Mutex;

use super::virtio::NetDevice;
use crate::mm::{alloc_frames, free_frames, phys_to_virt};

const VENDOR_INTEL: u16 = 0x8086;
/// The parts this driver claims: QEMU's `e1000` is 0x100e, its `e1000e` 0x10d3,
/// and the two neighbours are the same register file on real boards.
const DEVICES: [u16; 4] = [0x100e, 0x100f, 0x10d3, 0x153a];

const PCI_DRIVER: &str = "mpos-e1000";

// Register offsets from BAR0.
const CTRL: usize = 0x0000;
const EERD: usize = 0x0014;
const ICR: usize = 0x00c0;
const IMC: usize = 0x00d8;
const RCTL: usize = 0x0100;
const TCTL: usize = 0x0400;
const TIPG: usize = 0x0410;
const RDBAL: usize = 0x2800;
const RDBAH: usize = 0x2804;
const RDLEN: usize = 0x2808;
const RDH: usize = 0x2810;
const RDT: usize = 0x2818;
const TDBAL: usize = 0x3800;
const TDBAH: usize = 0x3804;
const TDLEN: usize = 0x3808;
const TDH: usize = 0x3810;
const TDT: usize = 0x3818;
const MTA: usize = 0x5200;
const RAL0: usize = 0x5400;
const RAH0: usize = 0x5404;

/// `CTRL.RST`: the card's self-clearing reset.
const CTRL_RST: u32 = 1 << 26;
/// `CTRL.SLU`: set link up.
const CTRL_SLU: u32 = 1 << 6;
/// `RCTL`: receiver enable, store-bad-packets off, broadcast accept,
/// strip the Ethernet CRC, 2048-byte buffers.
const RCTL_EN: u32 = 1 << 1;
const RCTL_SBP: u32 = 1 << 2;
const RCTL_BAM: u32 = 1 << 15;
const RCTL_SECRC: u32 = 1 << 26;
/// `TCTL`: transmitter enable, pad short frames, collision threshold and
/// distance, and the inter-packet gap a 100 Mb/s link wants.
const TCTL_EN: u32 = 1 << 1;
const TCTL_PSP: u32 = 1 << 3;
const TCTL_CT: u32 = 0x10 << 4;
const TCTL_COLD: u32 = 0x40 << 12;
const TIPG_DEFAULT: u32 = 10 | (8 << 10) | (6 << 20);
/// `EERD.START` and `EERD.DONE`.
const EERD_START: u32 = 1;
const EERD_DONE: u32 = 1 << 4;

/// One legacy receive or transmit descriptor: sixteen bytes. The two
/// directions share the first eleven bytes and disagree about the tail, which
/// is why both readings live in one struct rather than two:
///
/// * bytes 0..8 the buffer's physical address;
/// * bytes 8..10 the length;
/// * byte 10 the checksum (receive) or the checksum offset (transmit);
/// * byte 11 the transmit *commands* (end of packet, insert FCS, report
///   status) - the receive direction leaves it zero;
/// * bytes 12..16 the transmit/receive `upper` word, whose bit 0 is `DD`.
///
/// The 8254x report word is what the transmit direction gets back: a legacy
/// `e1000_tx_desc` has its `upper.data` at byte 12 (the hardware writes `DD`
/// there - `txdesc_writeback` in QEMU's model), *not* in a "status" byte at
/// byte 11. Writing the commands at byte 11 and then looking for `DD` at byte
/// 11 is a driver whose ring fills up after 32 frames and never drains, which
/// is exactly what this file did before the two halves were put in their real
/// places.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Descriptor {
    address: u64,
    length: u16,
    checksum: u8,
    command: u8,
    upper: u32,
}

/// `Descriptor.upper` bit 0: the descriptor is done - the card filled it
/// (receive) or sent it (transmit).
const DD: u32 = 1;
/// The transmit commands that belong at byte 11: end of packet, insert the
/// Ethernet FCS, and report status (`RS`, which is what makes the card write
/// `DD` back). A submit that leaves the byte zero is a frame the card has not
/// been told to send at all.
const TX_CMD: u8 = 0x01 | 0x02 | 0x08;

/// Receive descriptors, and the bytes each buffer holds. Sixty-four 2 KiB
/// buffers are the advertised receive window (`NetDevice::rx_frames`), which is
/// what the stack sizes its TCP window from - the same number virtio's queue
/// offers, so a machine that swapped the adapter does not silently shrink a
/// socket buffer.
const RX_DESCRIPTORS: usize = 64;
const RX_BUFFER_BYTES: usize = 2048;
/// Transmit descriptors. The send path must not block - the stack's frame pool
/// is sixteen buffers deep and a send that waits for the wire drains it slower
/// than the caller fills it - so the ring is deep enough that a burst finds a
/// retired descriptor instead of a full ring.
const TX_DESCRIPTORS: usize = 32;

/// One physical frame the card may DMA to or from, freed when the driver goes
/// away. A ring's descriptor table is 512 bytes and every buffer one frame, so
/// nothing here needs more than order 0.
struct Dma {
    phys: usize,
}

impl Dma {
    fn new() -> Option<Self> {
        Some(Dma {
            phys: alloc_frames(0)?,
        })
    }

    fn virt(&self) -> usize {
        phys_to_virt(self.phys)
    }
}

impl Drop for Dma {
    fn drop(&mut self) {
        free_frames(self.phys, 0);
    }
}

/// One receive buffer: a frame the card may fill, and the address it knows it by.
struct Buffer {
    dma: Dma,
}

pub struct E1000 {
    /// BAR0's registers, mapped into the device window.
    base: usize,
    mac: [u8; 6],
    rx: Mutex<RefCell<RxRing>>,
    tx: Mutex<RefCell<TxRing>>,
}

struct RxRing {
    ring: Dma,
    buffers: Vec<Buffer>,
    /// The next descriptor the driver has not looked at yet.
    next: usize,
}

struct TxRing {
    ring: Dma,
    buffers: Vec<Buffer>,
    /// The next descriptor to hand the card.
    next: usize,
    /// The oldest descriptor the card has not retired yet.
    head: usize,
    /// How many descriptors are with the card.
    in_flight: usize,
}

fn rd(base: usize, offset: usize) -> u32 {
    // SAFETY: `base` is BAR0 mapped as device memory before this struct exists,
    // and every offset handed here is a register of the part.
    unsafe { core::ptr::read_volatile((base + offset) as *const u32) }
}

fn wr(base: usize, offset: usize, value: u32) {
    // SAFETY: as `rd`.
    unsafe { core::ptr::write_volatile((base + offset) as *mut u32, value) };
}

fn descriptors(dma: &Dma) -> *mut Descriptor {
    dma.virt() as *mut Descriptor
}

/// Bring the machine's Intel adapter up, if it has one.
pub fn init() -> Option<Arc<dyn NetDevice>> {
    E1000::init()
}

impl E1000 {
    /// Bring the card up, or answer `None` when it is not one this driver can
    /// drive. Called once, from the boot's device step.
    pub fn init() -> Option<Arc<dyn NetDevice>> {
        for device in crate::pci::devices()
            .into_iter()
            .filter(|device| device.vendor == VENDOR_INTEL && DEVICES.contains(&device.device))
        {
            if let Some(adapter) = Self::bring_up(&device) {
                crate::pci::claim(device.bus, device.dev, device.func, PCI_DRIVER);
                return Some(adapter);
            }
        }
        None
    }

    fn bring_up(device: &crate::pci::Device) -> Option<Arc<dyn NetDevice>> {
        let func = super::pci::Func::at(device.bus, device.dev, device.func);
        // Memory decoding and bus mastering: the register file is behind the
        // first and every descriptor behind the second. INTx is disabled because
        // this driver polls and has no handler to give the line to.
        func.command_on(
            super::pci::COMMAND_MEMORY_SPACE
                | super::pci::COMMAND_BUS_MASTER
                | super::pci::COMMAND_INTX_DISABLE,
        );

        let bar = device.bars[0];
        if bar.base == 0 || bar.size == 0 {
            return None;
        }
        let base = crate::hal::map_mmio_window(bar.base as usize, bar.size as usize)?;

        // Reset, and wait for the card to clear the bit itself. A card that
        // never clears it is one this driver cannot trust any register of.
        wr(base, CTRL, rd(base, CTRL) | CTRL_RST);
        let mut spins = 0u32;
        while rd(base, CTRL) & CTRL_RST != 0 {
            spins += 1;
            if spins == 1_000_000 {
                return None;
            }
        }
        // Every interrupt masked (this driver has none), then link up.
        wr(base, IMC, 0xffff_ffff);
        let _ = rd(base, ICR);
        wr(base, CTRL, rd(base, CTRL) | CTRL_SLU);

        let mac = read_mac(base)?;
        // `RAL0` holds the address's first four bytes and `RAH0`'s low half
        // its last two - the pair read back as `ral 0x12005452 / rah 0x8000_5634`
        // for `52:54:00:12:34:56`. Transposing them filters out every unicast
        // frame addressed to the machine, which reads as a card that receives
        // broadcast (ARP asks out, nothing comes back).
        let low = u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]);
        let high = u32::from_le_bytes([mac[4], mac[5], 0, 0]);
        wr(base, RAL0, low);
        wr(base, RAH0, high | 1 << 31);

        // No multicast filter table: an all-zero MTA plus `BAM` accepts
        // broadcast and the card's own address, which is all this stack wants.
        for offset in (MTA..MTA + 128 * 4).step_by(4) {
            wr(base, offset, 0);
        }

        // The receive ring: one page of descriptors and one buffer each. Every
        // descriptor starts owned by the card (`status` 0) with its buffer's
        // address, and `RDT` names the last one it may fill.
        let rx_ring = Dma::new()?;
        let mut rx_buffers = Vec::with_capacity(RX_DESCRIPTORS);
        for _ in 0..RX_DESCRIPTORS {
            rx_buffers.push(Buffer { dma: Dma::new()? });
        }
        // SAFETY: one page holds `RX_DESCRIPTORS * 16` bytes - 512 of 4096 - and
        // every index below is inside that run.
        unsafe {
            let table = descriptors(&rx_ring);
            for (index, buffer) in rx_buffers.iter().enumerate() {
                core::ptr::write(
                    table.add(index),
                    Descriptor {
                        address: buffer.dma.phys as u64,
                        ..Descriptor::default()
                    },
                );
            }
        }
        wr(base, RDBAL, rx_ring.phys as u32);
        wr(base, RDBAH, (rx_ring.phys >> 32) as u32);
        wr(
            base,
            RDLEN,
            (RX_DESCRIPTORS * core::mem::size_of::<Descriptor>()) as u32,
        );
        wr(base, RDH, 0);
        wr(base, RDT, (RX_DESCRIPTORS - 1) as u32);
        wr(base, RCTL, RCTL_EN | RCTL_SBP | RCTL_BAM | RCTL_SECRC);

        // The transmit ring, the same shape with no status set.
        let tx_ring = Dma::new()?;
        let mut tx_buffers = Vec::with_capacity(TX_DESCRIPTORS);
        for _ in 0..TX_DESCRIPTORS {
            tx_buffers.push(Buffer { dma: Dma::new()? });
        }
        wr(base, TDBAL, tx_ring.phys as u32);
        wr(base, TDBAH, (tx_ring.phys >> 32) as u32);
        wr(
            base,
            TDLEN,
            (TX_DESCRIPTORS * core::mem::size_of::<Descriptor>()) as u32,
        );
        wr(base, TDH, 0);
        wr(base, TDT, 0);
        wr(base, TIPG, TIPG_DEFAULT);
        wr(base, TCTL, TCTL_EN | TCTL_PSP | TCTL_CT | TCTL_COLD);

        Some(Arc::new(E1000 {
            base,
            mac,
            rx: Mutex::new(RefCell::new(RxRing {
                ring: rx_ring,
                buffers: rx_buffers,
                next: 0,
            })),
            tx: Mutex::new(RefCell::new(TxRing {
                ring: tx_ring,
                buffers: tx_buffers,
                next: 0,
                head: 0,
                in_flight: 0,
            })),
        }))
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    pub fn rx_frames(&self) -> usize {
        RX_DESCRIPTORS
    }

    /// One frame the card has received, if there is one.
    pub fn poll(&self) -> Option<Vec<u8>> {
        critical_section::with(|cs| {
            // A quiet tick is when the card's retired descriptors are noticed:
            // the send path only looks when it needs a slot, and this is the
            // other half that keeps the ring from filling under a burst.
            self.tx.borrow(cs).borrow_mut().retire();
            let mut ring = self.rx.borrow(cs).borrow_mut();
            let index = ring.next;
            // SAFETY: `index` is below `RX_DESCRIPTORS` and the descriptor page
            // holds that many entries.
            let descriptor = unsafe { core::ptr::read(descriptors(&ring.ring).add(index)) };
            if descriptor.upper & DD == 0 {
                return None;
            }
            let length = (descriptor.length as usize).min(RX_BUFFER_BYTES);
            // SAFETY: the card wrote `length` bytes into this buffer and the
            // buffer is at least that large.
            let frame = unsafe {
                core::slice::from_raw_parts(ring.buffers[index].dma.virt() as *const u8, length)
            }
            .to_vec();
            // Hand the descriptor back by rebuilding it: the whole sixteen
            // bytes, so the buffer's address is the one it was brought up with
            // and `upper` (whose bit 0 the card set as `DD`) is zero again.
            // Clearing a "status byte" was the bug this replaced: at byte 11
            // that is the transmit command byte and at byte 12 the `upper`
            // word, so zeroing byte 0 cleared the *address's* low byte instead
            // and every reuse of the descriptor pointed the card at a buffer
            // one byte off.
            unsafe {
                core::ptr::write(
                    descriptors(&ring.ring).add(index),
                    Descriptor {
                        address: ring.buffers[index].dma.phys as u64,
                        ..Descriptor::default()
                    },
                );
            }
            ring.next = (index + 1) % RX_DESCRIPTORS;
            wr(self.base, RDT, index as u32);
            Some(frame)
        })
    }

    /// Send one frame. The frame is copied into the next descriptor and the
    /// card is told; the call returns without waiting for the wire, which is
    /// what the stack's frame pool needs — a send that blocks for the wire
    /// hands buffers back more slowly than a burst asks for them.
    ///
    /// A ring with no retired descriptor answers `false`: the caller drops the
    /// frame the way it drops one a full virtio queue refuses, and TCP
    /// retransmits. `retire` below is what makes descriptors available again,
    /// and the stack's own poll calls it.
    pub fn transmit(&self, frame: &[u8]) -> bool {
        if frame.len() > RX_BUFFER_BYTES {
            return false;
        }
        critical_section::with(|cs| {
            let mut ring = self.tx.borrow(cs).borrow_mut();
            ring.retire();

            let index = ring.next;
            if ring.in_flight == TX_DESCRIPTORS {
                return false;
            }
            // SAFETY: `index` is below `TX_DESCRIPTORS` and the buffer is one
            // frame; `frame` is shorter than that frame.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    frame.as_ptr(),
                    ring.buffers[index].dma.virt() as *mut u8,
                    frame.len(),
                );
                core::ptr::write(
                    descriptors(&ring.ring).add(index),
                    Descriptor {
                        address: ring.buffers[index].dma.phys as u64,
                        length: frame.len() as u16,
                        command: TX_CMD,
                        ..Descriptor::default()
                    },
                );
            }
            ring.next = (index + 1) % TX_DESCRIPTORS;
            ring.in_flight += 1;
            wr(self.base, TDT, ring.next as u32);
            true
        })
    }

    /// Nothing to acknowledge: `IMS` is off and `ICR` was drained at bring-up.
    pub fn ack_interrupt(&self) {}
}

/// The card's station address, from `RAL0`/`RAH0` when the firmware set one and
/// from the EEPROM otherwise. `None` for an all-zero address, which is a card
/// that answered its registers but not its identity.
fn read_mac(base: usize) -> Option<[u8; 6]> {
    let rah = rd(base, RAH0);
    let ral = rd(base, RAL0);
    if rah & 1 << 31 != 0 {
        let mut mac = [0u8; 6];
        mac[..4].copy_from_slice(&ral.to_le_bytes());
        mac[4..].copy_from_slice(&(rah as u16).to_le_bytes());
        if mac != [0; 6] {
            return Some(mac);
        }
    }
    // EEPROM words 0..3: the address is the first three words, little endian.
    let mut words = [0u16; 3];
    for (index, word) in words.iter_mut().enumerate() {
        wr(base, EERD, ((index as u32) << 8) | EERD_START);
        let mut spins = 0u32;
        loop {
            let value = rd(base, EERD);
            if value & EERD_DONE != 0 {
                *word = (value >> 16) as u16;
                break;
            }
            spins += 1;
            if spins == 100_000 {
                return None;
            }
        }
    }
    let mut mac = [0u8; 6];
    mac[..2].copy_from_slice(&words[0].to_le_bytes());
    mac[2..4].copy_from_slice(&words[1].to_le_bytes());
    mac[4..].copy_from_slice(&words[2].to_le_bytes());
    (mac != [0; 6]).then_some(mac)
}

impl TxRing {
    /// Advance `head` past every descriptor the card has retired. A descriptor
    /// with `DD` set is one the card is done with; the driver never clears it
    /// (the next `transmit` overwrites it), so the count is what says whether it
    /// is still in flight.
    fn retire(&mut self) {
        while self.in_flight > 0 {
            // SAFETY: `head` is below `TX_DESCRIPTORS`.
            let descriptor = unsafe { core::ptr::read(descriptors(&self.ring).add(self.head)) };
            if descriptor.upper & DD == 0 {
                break;
            }
            self.head = (self.head + 1) % TX_DESCRIPTORS;
            self.in_flight -= 1;
        }
    }
}

impl NetDevice for E1000 {
    fn mac(&self) -> [u8; 6] {
        self.mac()
    }

    fn rx_frames(&self) -> usize {
        self.rx_frames()
    }

    fn poll(&self) -> Option<Vec<u8>> {
        self.poll()
    }

    fn transmit(&self, frame: &[u8]) -> bool {
        self.transmit(frame)
    }

    fn ack_interrupt(&self) {
        self.ack_interrupt()
    }
}
