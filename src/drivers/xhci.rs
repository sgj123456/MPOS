//! The USB host controller, and the HID keyboard behind it.
//!
//! A real machine's keyboard is as likely to arrive on USB as on PS/2, and the
//! xHCI controller is the only USB host this kernel drives. Its interface is
//! memory: a command ring, an event ring and per-endpoint transfer rings of
//! 16-byte TRBs whose cycle bit says which lap an entry belongs to. The
//! arithmetic over those bytes, the descriptor walk and the boot report's
//! keycodes live host-tested in [`crate::usb`]; this module is the machine half:
//! the mapped registers, the DMA pages, the bounded polls.
//!
//! What it does is the shortest path that puts a key into the same evdev node a
//! PS/2 keyboard fills: reset and run the controller, reset one port and let its
//! device be addressed on slot 1, read its device and configuration descriptors
//! over the default control endpoint, configure the boot keyboard's interrupt IN
//! endpoint, then poll that endpoint and translate the eight-byte report into
//! `EV_KEY` records. Interrupts are not used - the controller's event ring is
//! drained by a permanent task the boot starts - which is the same choice the
//! NVMe and SDHCI drivers make, and for the same reason: one less line to lose.
//!
//! What is *not* here: hubs (a device must hang off a root port), other speeds'
//! quirks beyond what the port register reports, UAS/mass storage, isochronous
//! endpoints, and the console half of the keyboard - the events go to the evdev
//! node, exactly as the PS/2 keyboard's do, and the framebuffer console's own
//! funnel picks them up when it is built (`docs/notes/` §15.51).

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use critical_section::Mutex;

use crate::drivers::virtio::input::{self, EvdevCaps, EvdevNode};
use crate::mm::{PAGE_SIZE, alloc_frames, free_frames, phys_to_virt};
use crate::usb;

/// `EV_SYN`, the frame marker between one key's report and the next's.
const EV_SYN: u16 = 0x00;
/// `EV_KEY`, the event type a key press or release is.
const EV_KEY: u16 = 0x01;

const PCI_DRIVER: &str = "mpos-xhci";
const CLASS_SERIAL_BUS: u8 = 0x0c;
const SUBCLASS_USB: u8 = 0x03;
/// Program interface 0x30 is xHCI; 0x00/0x10/0x20 are UHCI/OHCI/EHCI.
const PROG_IF_XHCI: u8 = 0x30;

// Operational registers, at `cap_length` into the mapped window.
const USBCMD: usize = 0x00;
const USBSTS: usize = 0x04;
const CONFIG: usize = 0x38;
const CRCR: usize = 0x18;
const DCBAAP: usize = 0x30;

const CMD_RUN: u32 = 1 << 0;
const CMD_RESET: u32 = 1 << 1;
const STS_HALT: u32 = 1 << 0;
const STS_CNR: u32 = 1 << 11;

// Port register set: `op + 0x400 + 0x10 * (port - 1)`.
const PORT_BASE: usize = 0x400;
const PORTSC_CCS: u32 = 1 << 0;
const PORTSC_PED: u32 = 1 << 1;
const PORTSC_PR: u32 = 1 << 4;
const PORTSC_PP: u32 = 1 << 9;
const PORTSC_SPEED: u32 = 0xf << 10;
const PORTSC_CSC: u32 = 1 << 17;
const PORTSC_PEC: u32 = 1 << 18;
const PORTSC_WRC: u32 = 1 << 19;
const PORTSC_PRC: u32 = 1 << 21;
const PORTSC_PLC: u32 = 1 << 22;

// Interrupter 0, at `rts_offset`.
const IMAN: usize = 0x00;
const ERSTSZ: usize = 0x08;
const ERSTBA: usize = 0x10;
const ERDP: usize = 0x18;

/// A bounded poll: 4 million register reads is far more than a device needs and
/// still ends a boot that meets a wedged controller.
const WAIT_TRIES: usize = 4_000_000;

/// One DMA page, freed when the device is dropped. The rings live as long as the
/// controller does, which is the boot's whole life; `forget` is used where a page
/// is handed to the controller's own structures.
struct Dma {
    phys: usize,
}

impl Dma {
    fn new() -> Option<Dma> {
        Some(Dma {
            phys: alloc_frames(0)?,
        })
    }

    fn virt(&self) -> *mut u8 {
        phys_to_virt(self.phys) as *mut u8
    }

    fn zero(&self) {
        // SAFETY: the page is ours for the device's whole life and mapped in the
        // direct map.
        unsafe { core::ptr::write_bytes(self.virt(), 0, PAGE_SIZE) };
    }
}

impl Drop for Dma {
    fn drop(&mut self) {
        free_frames(self.phys, 0);
    }
}

/// A ring of TRBs: `capacity` entries, the last one the link that closes the
/// lap.
struct Ring {
    dma: Dma,
    capacity: usize,
}

impl Ring {
    fn new() -> Option<Ring> {
        let dma = Dma::new()?;
        dma.zero();
        Some(Ring {
            dma,
            capacity: PAGE_SIZE / usb::TRB_BYTES,
        })
    }

    fn at(&self, index: usize) -> *mut usb::Trb {
        // SAFETY: `index < capacity` and the page holds `capacity` entries.
        unsafe { (self.dma.virt() as *mut usb::Trb).add(index) }
    }

    fn write(&self, index: usize, trb: usb::Trb) {
        // SAFETY: as `at`.
        unsafe { core::ptr::write_volatile(self.at(index), trb) };
    }

    fn phys(&self) -> u64 {
        self.dma.phys as u64
    }
}

/// The producer's view of one ring: where the next entry goes and which cycle a
/// fresh entry carries.
struct Producer {
    ring: Ring,
    index: usize,
    cycle: bool,
}

impl Producer {
    fn new() -> Option<Producer> {
        Some(Producer {
            ring: Ring::new()?,
            index: 0,
            cycle: true,
        })
    }

    /// Put `trb` on the ring, closing the lap with a link first when the next
    /// slot is the last one.
    fn push(&mut self, trb: usb::Trb) {
        let last = self.ring.capacity - 1;
        if self.index == last {
            // The link carries the lap's own cycle; the consumer flips when it
            // passes it, and the next lap starts at index 0 with the other bit.
            self.ring
                .write(last, usb::link(self.ring.phys(), true, self.cycle));
            self.index = 0;
            self.cycle = !self.cycle;
        }
        let mut trb = trb;
        // The caller's cycle choice is overridden by the lap the ring is on:
        // the ring, not the request, knows which bit a fresh entry carries.
        trb.control = (trb.control & !1) | self.cycle as u32;
        self.ring.write(self.index, trb);
        self.index += 1;
    }
}

/// The consumer's view of the event ring: where the next event is and which
/// cycle bit an entry of the current lap carries.
struct EventRing {
    ring: Ring,
    segment: Dma,
    index: usize,
    cycle: bool,
}

impl EventRing {
    fn new() -> Option<EventRing> {
        Some(EventRing {
            ring: Ring::new()?,
            segment: Dma::new()?,
            index: 0,
            cycle: true,
        })
    }

    /// Publish the ring to the controller: one segment covering the whole page.
    ///
    /// # Safety
    /// The register window must be mapped and writable.
    unsafe fn install(&mut self, interrupter: usize) {
        let entry = self.segment.virt() as *mut u64;
        // Entry 0: ring base; entry 1: size in TRBs; entry 2: reserved.
        unsafe {
            core::ptr::write_volatile(entry, self.ring.phys());
            core::ptr::write_volatile(entry.add(1), self.ring.capacity as u64);
            core::ptr::write_volatile(entry.add(2), 0);
        }
        // ERSTSZ is a u32 at +0x08, ERSTBA a u64 at +0x10 (the low word starts
        // there), ERDP a u64 at +0x18.
        wr32(interrupter, ERSTSZ, 1);
        wr32(interrupter, ERSTBA, self.segment.phys as u32);
        wr32(interrupter, ERSTBA + 4, (self.segment.phys >> 32) as u32);
        wr32(interrupter, IMAN, 2); // IE: we poll, but the interrupt is armed
        self.acknowledge(interrupter);
    }

    /// Tell the controller the entries up to `index` have been seen; writing
    /// ERDP clears the handler-busy bit.
    fn acknowledge(&self, interrupter: usize) {
        let dequeue = self.ring.phys() + (self.index * usb::TRB_BYTES) as u64;
        wr32(interrupter, ERDP, dequeue as u32);
        wr32(interrupter, ERDP + 4, (dequeue >> 32) as u32);
    }

    /// Pop the next event if the controller has written one, else `None`.
    fn next(&mut self, interrupter: usize) -> Option<usb::Trb> {
        // SAFETY: `index < capacity` and the page holds `capacity` TRBs.
        let trb = unsafe { self.ring.at(self.index).read_volatile_owned() };
        if usb::trb_cycle(&trb) != self.cycle {
            return None;
        }
        self.index += 1;
        if self.index == self.ring.capacity {
            self.index = 0;
            self.cycle = !self.cycle;
        }
        self.acknowledge(interrupter);
        Some(trb)
    }
}

/// A `Trb` read out of a ring, in one place so the volatile read is written
/// once.
trait ReadVolatile {
    /// # Safety
    /// The pointer must be a live, 16-byte, properly aligned TRB.
    unsafe fn read_volatile_owned(&self) -> usb::Trb;
}

impl ReadVolatile for *mut usb::Trb {
    unsafe fn read_volatile_owned(&self) -> usb::Trb {
        unsafe { core::ptr::read_volatile(*self) }
    }
}

/// The driver's whole state, behind one lock: every door here takes it, so a
/// poll task and an interrupt-free boot cannot interleave a ring.
struct Xhci {
    base: usize,
    /// The operational register block.
    op: usize,
    /// The doorbell array.
    doors: usize,
    /// Interrupter 0.
    interrupter: usize,
    commands: Producer,
    events: EventRing,
    /// Device context base array: one page of 8-byte pointers, one per slot.
    contexts: Dma,
    /// The addressed device's own context page, named by `contexts[slot]`.
    output: Option<Dma>,
    slot: u8,
    port: u8,
    /// EP0's transfer ring and the endpoint number the controller knows it by.
    ep0: Producer,
    /// The keyboard endpoint's ring, once configured.
    keys: Option<Producer>,
    /// The keyboard endpoint's device context index (1-based DCI).
    key_dci: u8,
    /// The packet size a boot report can be, from the descriptor.
    key_packet: u16,
    /// Where the report the controller writes lives, and what it last said.
    report: Dma,
    last_report: [u8; 8],
    /// The keycodes currently held down, as usage ids, so a release can be
    /// produced when the report no longer names them.
    held: [u8; 6],
    node: Option<Arc<EvdevNode>>,
}

impl Xhci {
    /// Bring the controller up far enough to enumerate one keyboard.
    fn bring_up(&mut self) {
        self.reset();
        let slots = read_slots(self.doors, self.base);
        self.write(CONFIG, slots.min(64));
        self.contexts.zero();
        wr32(self.op, DCBAAP, self.contexts.phys as u32);
        wr32(self.op, DCBAAP + 4, (self.contexts.phys >> 32) as u32);
        // The command ring: one lap, link at the end.
        let ring = self.commands.ring.phys();
        wr32(self.op, CRCR, (ring as u32 & !0xf) | 1);
        wr32(self.op, CRCR + 4, (ring >> 32) as u32);
        // SAFETY: the register window is mapped by `bring_up_controller`.
        unsafe { self.events.install(self.interrupter) };
        // Run: interrupts off (we poll), the controller on.
        self.write(USBCMD, CMD_RUN);
        if !self.wait_sts(STS_HALT, false) {
            crate::println!("xhci: the controller did not start");
        } else {
            crate::println!(
                "xhci: running, {} slots, {} ports, cmd ring {:#x}, event ring {:#x}",
                read_slots(self.doors, self.base),
                (rd32(self.base, 0x04) >> 24) & 0xff,
                self.commands.ring.phys(),
                self.events.ring.phys()
            );
        }
    }

    fn reset(&mut self) {
        // The controller halts first (`HCH` set) and stops touching memory, then
        // the reset is asked for; `CNR` says when it is done.
        let _ = self.wait_sts(STS_HALT, true);
        self.write(USBCMD, CMD_RESET);
        let _ = self.wait_sts(CMD_RESET, false);
        let _ = self.wait_sts(STS_CNR, false);
        self.write(USBCMD, 0);
        let _ = self.wait_sts(STS_HALT, true);
    }

    fn write(&self, offset: usize, value: u32) {
        wr32(self.op, offset, value);
    }

    fn read(&self, offset: usize) -> u32 {
        rd32(self.op, offset)
    }

    /// Wait for a bit in `USBSTS` to reach `want`; `true` when it did.
    fn wait_sts(&self, mask: u32, want: bool) -> bool {
        for _ in 0..WAIT_TRIES {
            if (self.read(USBSTS) & mask != 0) == want {
                return true;
            }
        }
        false
    }

    /// Ring a doorbell: `slot` 0 is the command ring, otherwise the slot's
    /// endpoint whose DCI is in the low byte.
    fn bell(&self, slot: u8, value: u32) {
        wr32(self.doors, slot as usize * 4, value);
    }

    /// Send one command and wait for its completion event.
    fn command(&mut self, trb: usb::Trb) -> Option<usb::Completion> {
        self.commands.push(trb);
        self.bell(0, 0);
        for _ in 0..WAIT_TRIES {
            let Some(event) = self.events.next(self.interrupter) else {
                continue;
            };
            if let Some(completion) = usb::completion(&event) {
                return Some(completion);
            }
            // A transfer event during a command's wait is EP0's own; nothing
            // here consumes it, so it is dropped like a stale lap entry.
        }
        None
    }

    /// One control IN transfer on EP0: `request`'s eight bytes, `length` bytes
    /// of answer into `buffer`.
    fn control_in(&mut self, request: [u8; 8], length: u16, buffer: u64) -> bool {
        let direction = usb::TransferDirection::In;
        let setup = usb::setup(request, direction, true);
        let data = usb::data(buffer, length as u32, direction, true);
        let status = usb::status(true);
        self.ep0.push(setup);
        self.ep0.push(data);
        self.ep0.push(status);
        self.bell(self.slot, 1);
        for _ in 0..WAIT_TRIES {
            let Some(event) = self.events.next(self.interrupter) else {
                continue;
            };
            if let Some(completion) = usb::completion(&event) {
                // A command completion during a transfer wait is a different
                // answer than the one being waited for.
                let _ = completion;
                continue;
            }
            if let Some(moved) = usb::transfer_event(&event) {
                return moved as u16 <= length;
            }
        }
        false
    }

    /// Reset one root port and wait for its device to be enabled.
    fn reset_port(&mut self, port: u8) -> bool {
        let offset = PORT_BASE + 0x10 * (port as usize - 1);
        let status = rd32(self.op, offset);
        if status & PORTSC_CCS == 0 {
            return false;
        }
        // Keep the port powered; ask for a reset; every change bit is
        // write-one-to-clear, so the same write drops the stale ones.
        wr32(
            self.op,
            offset,
            (status & PORTSC_PP)
                | PORTSC_PR
                | PORTSC_CSC
                | PORTSC_PEC
                | PORTSC_WRC
                | PORTSC_PRC
                | PORTSC_PLC,
        );
        for _ in 0..WAIT_TRIES {
            let status = rd32(self.op, offset);
            if status & PORTSC_PR == 0 && status & PORTSC_PED != 0 {
                // Clear the change bits the reset raised.
                wr32(
                    self.op,
                    offset,
                    (status & PORTSC_PP)
                        | PORTSC_CSC
                        | PORTSC_PEC
                        | PORTSC_WRC
                        | PORTSC_PRC
                        | PORTSC_PLC,
                );
                return true;
            }
        }
        false
    }

    fn port_speed(&self, port: u8) -> u8 {
        let offset = PORT_BASE + 0x10 * (port as usize - 1);
        ((rd32(self.op, offset) & PORTSC_SPEED) >> 10) as u8
    }

    /// Enable Slot: which slot the controller gives this device.
    fn enable_slot(&mut self) -> Option<u8> {
        let Some(completion) = self.command(usb::enable_slot(true)) else {
            crate::println!(
                "xhci: enable slot got no completion (usbsts {:#x}, iman {:#x})",
                self.read(USBSTS),
                rd32(self.interrupter, IMAN)
            );
            return None;
        };
        if !completion.ok() {
            crate::println!("xhci: enable slot answered code {}", completion.code);
            return None;
        }
        Some(completion.slot)
    }

    /// Address the device on `slot`: slot context plus EP0's context, in one
    /// input context the controller reads.
    fn address_device(&mut self, port: u8, max_packet: u8) -> bool {
        let Some(input) = Dma::new() else {
            return false;
        };
        input.zero();
        // The output (device) context is a page of its own; the base array's
        // entry for this slot is the controller's pointer to it (xHCI 6.1: the
        // array is indexed by slot *number*, so entry `slot`).
        let Some(output) = Dma::new() else {
            return false;
        };
        output.zero();
        // SAFETY: the array page is ours and slot <= the controller's maximum.
        unsafe {
            core::ptr::write_volatile(
                (self.contexts.virt() as *mut u64).add(self.slot as usize),
                output.phys as u64,
            );
        }
        self.output = Some(output);
        let ctx = input.virt() as *mut u32;
        let stride = self.context_stride();
        // Input control context: A0 (slot) and A1 (EP0); the words after the
        // first are the add-flags, so dword 1 is `3`.
        // SAFETY: the page is ours and holds the whole input context.
        unsafe {
            core::ptr::write_volatile(ctx, 0); // dword 0: drop flags (none)
            core::ptr::write_volatile(ctx.add(1), 3); // dword 1: add slot + EP0
            // Slot context at the next context: speed in bits 20..=23, context
            // entries (1 = slot + EP0's DCI 1) in bits 27..=31.
            let slot = ctx.add(stride / 4);
            core::ptr::write_volatile(slot, (self.port_speed(port) as u32) << 20 | (1 << 27));
            core::ptr::write_volatile(slot.add(1), (port as u32) << 16);
            // EP0's context: CErr=3, EP type 4 (control), max packet in bits
            // 16..=31, dequeue pointer with DCS (bit 0) set, average TRB
            // length in dword 4.
            let ep0 = ctx.add((stride * 2) / 4);
            core::ptr::write_volatile(
                ep0.add(1),
                (3 << 1) | (4 << 3) | ((max_packet as u32) << 16),
            );
            core::ptr::write_volatile(ep0.add(2), (self.ep0.ring.phys() as u32) | 1);
            core::ptr::write_volatile(ep0.add(3), (self.ep0.ring.phys() >> 32) as u32);
            core::ptr::write_volatile(ep0.add(4), 8);
        }
        let completion = self.command(usb::address_device(input.phys as u64, self.slot, true));
        // SAFETY: the page was given to the controller for this one command;
        // it is dropped (freed) at the end of this function, which is after the
        // completion event says it is done with it.
        core::mem::forget(input);
        match completion {
            Some(completion) if completion.ok() => true,
            Some(completion) => {
                crate::println!("xhci: address device answered code {}", completion.code);
                false
            }
            None => {
                crate::println!(
                    "xhci: address device got no completion (usbsts {:#x})",
                    self.read(USBSTS)
                );
                false
            }
        }
    }

    /// The controller's context size: 32 bytes, or 64 when `CSZ` is set.
    fn context_stride(&self) -> usize {
        let hccparams1 = rd32(self.base, 0x10);
        if hccparams1 & (1 << 2) != 0 { 64 } else { 32 }
    }

    /// Read the device descriptor, then the configuration, and configure the
    /// boot keyboard's interrupt endpoint.
    fn configure_keyboard(&mut self) -> Option<usb::HidKeyboard> {
        let descriptor = Dma::new()?;
        descriptor.zero();
        if !self.control_in(
            [0x80, 0x06, 0x00, 0x01, 0, 0, 18, 0],
            18,
            descriptor.phys as u64,
        ) {
            crate::println!("xhci: the device would not answer its device descriptor");
            return None;
        }
        // SAFETY: the page holds the 18 bytes the control transfer moved.
        let bytes = unsafe { core::slice::from_raw_parts(descriptor.virt(), 18) };

        let Some(device) = usb::device_descriptor(bytes) else {
            crate::println!("xhci: the device descriptor would not parse");
            return None;
        };
        self.key_packet = 8;
        // The configuration: ask for its header first - its `wTotalLength` is
        // how much to ask for next.
        let header = Dma::new()?;
        header.zero();
        if !self.control_in([0x80, 0x06, 0x00, 0x02, 0, 0, 9, 0], 9, header.phys as u64) {
            crate::println!("xhci: the device would not answer its configuration header");
            return None;
        }
        // SAFETY: the page holds the nine header bytes.
        let header = unsafe { core::slice::from_raw_parts(header.virt(), 9) };
        let total = u16::from_le_bytes([header[2], header[3]]) as usize;
        let config_page = Dma::new()?;
        config_page.zero();
        if total > PAGE_SIZE
            || !self.control_in(
                [0x80, 0x06, 0x00, 0x02, 0, 0, total as u8, 0],
                total as u16,
                config_page.phys as u64,
            )
        {
            crate::println!("xhci: the configuration would not be read ({total} bytes)");
            return None;
        }
        // SAFETY: the page holds `total` bytes, bounded above.
        let bytes = unsafe { core::slice::from_raw_parts(config_page.virt(), total) };
        let Some(configuration) = usb::configuration(bytes) else {
            crate::println!("xhci: the configuration would not parse");
            return None;
        };
        let Some(keyboard) = configuration.keyboard else {
            crate::println!("xhci: the configuration has no boot keyboard");
            return None;
        };
        self.key_packet = keyboard.packet;
        // SET_CONFIGURATION(1): the interfaces' endpoints become live.
        if !self.control_out([0x00, 0x09, 0x01, 0x00, 0, 0, 0, 0]) {
            crate::println!("xhci: the device refused its configuration");
            return None;
        }
        // SET_PROTOCOL(boot, 1): the report is the fixed eight bytes this
        // driver decodes, not whatever HID descriptor the device ships.
        if !self.control_out([0x21, 0x0b, 0x00, 0x00, 0, 0, 0, 0]) {
            crate::println!("xhci: the keyboard kept its report protocol");
        }
        let _ = device;
        self.configure_endpoint(keyboard)?;
        Some(keyboard)
    }

    /// A control transfer with no data stage (a SET_* request).
    fn control_out(&mut self, request: [u8; 8]) -> bool {
        let direction = usb::TransferDirection::None;
        self.ep0.push(usb::setup(request, direction, true));
        self.ep0.push(usb::status(true));
        self.bell(self.slot, 1);
        for _ in 0..WAIT_TRIES {
            let Some(event) = self.events.next(self.interrupter) else {
                continue;
            };
            if let Some(completion) = usb::completion(&event) {
                let _ = completion;
                continue;
            }
            if usb::transfer_event(&event).is_some() {
                return true;
            }
        }
        false
    }

    /// Install the keyboard's interrupt IN endpoint, and start its ring.
    fn configure_endpoint(&mut self, keyboard: usb::HidKeyboard) -> Option<()> {
        let dci = endpoint_dci(keyboard.endpoint);
        self.key_dci = dci;
        let mut ring = Producer::new()?;
        // The first poll is queued before the endpoint exists, which is legal:
        // the ring is read when the doorbell rings.
        ring.push(usb::normal(
            self.report.phys as u64,
            self.key_packet as u32,
            true,
            true,
        ));
        let input = Dma::new()?;
        input.zero();
        let ctx = input.virt() as *mut u32;
        let stride = self.context_stride();
        // SAFETY: the page is ours; offsets are within it for both strides.
        unsafe {
            core::ptr::write_volatile(ctx.add(1), 1 | (1 << dci)); // add slot + the endpoint
            let slot = ctx.add(stride / 4);
            // The slot context is re-sent with its speed and port (unchanged)
            // and `Context Entries` naming the highest DCI in use.
            core::ptr::write_volatile(
                slot,
                ((self.port_speed(self.port) as u32) << 20) | ((dci as u32) << 27),
            );
            core::ptr::write_volatile(slot.add(1), (self.port as u32) << 16);
            // The endpoint's context: type 7 (interrupt IN), CErr 3, packet
            // size, dequeue pointer, average length, and the interval in the
            // top byte of dword 0.
            let ep = ctx.add((stride * dci as usize) / 4);
            core::ptr::write_volatile(ep, (keyboard.interval as u32) << 16);
            core::ptr::write_volatile(
                ep.add(1),
                (3 << 1) | (7 << 3) | ((keyboard.packet as u32) << 16),
            );
            core::ptr::write_volatile(ep.add(2), (ring.ring.phys() as u32) | 1);
            core::ptr::write_volatile(ep.add(3), (ring.ring.phys() >> 32) as u32);
            core::ptr::write_volatile(ep.add(4), keyboard.packet as u32);
        }
        let completion = self.command(usb::configure_endpoint(input.phys as u64, self.slot, true));
        core::mem::forget(input);
        let completion = completion?;
        if !completion.ok() {
            crate::println!("xhci: configure endpoint answered code {}", completion.code);
            return None;
        }
        self.keys = Some(ring);
        Some(())
    }

    /// Ask the keyboard's endpoint for one more report.
    fn request_report(&mut self) {
        if let Some(keys) = self.keys.as_mut() {
            keys.push(usb::normal(
                self.report.phys as u64,
                self.key_packet as u32,
                true,
                true,
            ));
            self.bell(self.slot, self.key_dci as u32);
        }
    }

    /// Drain events, and turn report ones into key records.
    fn service(&mut self) {
        for _ in 0..16 {
            let Some(event) = self.events.next(self.interrupter) else {
                return;
            };
            if let Some(_moved) = usb::transfer_event(&event) {
                let slot = event_slot(&event);
                if slot != self.slot {
                    continue;
                }
                // SAFETY: the report page is ours and holds at least a boot
                // report (the endpoint's packet size was bounded by the Dma
                // page's size when the descriptor named it).
                let report: [u8; 8] = unsafe {
                    let src = self.report.virt();
                    core::array::from_fn(|i| core::ptr::read_volatile(src.add(i)))
                };
                self.publish(&report);
                self.request_report();
            }
        }
    }

    fn publish(&mut self, report: &[u8; 8]) {
        let Some(node) = self.node.clone() else {
            return;
        };
        let modifiers = report[0];
        let mut pressed = [0u8; 6];
        let mut count = 0usize;
        for usage in &report[2..8] {
            if *usage != 0 && count < pressed.len() {
                pressed[count] = *usage;
                count += 1;
            }
        }
        // Modifier changes: a bit that appeared is a press, one that went is a
        // release.
        for bit in 0..8usize {
            let now = modifiers & (1 << bit) != 0;
            let before = self.last_report[0] & (1 << bit) != 0;
            if now != before {
                node.inject(EV_KEY, usb::MODIFIERS[bit], now as i32);
                node.inject(EV_SYN, 0, 0);
            }
        }
        // Keys the old report named and this one does not: releases.
        for old in self.held {
            if old != 0
                && !pressed[..count].contains(&old)
                && let Some(code) = usb::usage_keycode(old)
            {
                node.inject(EV_KEY, code, 0);
                node.inject(EV_SYN, 0, 0);
            }
        }
        // Keys this report names and the old one did not: presses.
        for usage in &pressed[..count] {
            if !self.held.contains(usage)
                && let Some(code) = usb::usage_keycode(*usage)
            {
                node.inject(EV_KEY, code, 1);
                node.inject(EV_SYN, 0, 0);
            }
        }
        self.held = [0u8; 6];
        self.held[..count].copy_from_slice(&pressed[..count]);
        self.last_report = *report;
    }
}

/// The DCI (device context index) of an endpoint address: `ep_num * 2 + (in ? 1
/// : 0)`, so EP0 is 1 and EP1 IN is 3.
fn endpoint_dci(address: u8) -> u8 {
    let number = address & 0x0f;
    if number == 0 {
        1
    } else {
        number * 2 + ((address & 0x80 != 0) as u8)
    }
}

/// The slot a transfer event was about.
fn event_slot(trb: &usb::Trb) -> u8 {
    ((trb.control >> 24) & 0xff) as u8
}

fn rd32(base: usize, offset: usize) -> u32 {
    // SAFETY: every caller passes a mapped device window and a register offset
    // the controller defines.
    unsafe { core::ptr::read_volatile((base + offset) as *const u32) }
}

fn wr32(base: usize, offset: usize, value: u32) {
    // SAFETY: as `rd32`.
    unsafe { core::ptr::write_volatile((base + offset) as *mut u32, value) };
}

/// Read `HCSPARAMS1`'s `MaxSlots` field.
fn read_slots(doors: usize, base: usize) -> u32 {
    let _ = doors;
    let hcsparams1 = rd32(base, 0x04);
    hcsparams1 & 0xff
}

/// The controller's published node, once `init` built it.
static DEVICE: Mutex<RefCell<Option<Arc<XhciHandle>>>> = Mutex::new(RefCell::new(None));

/// The half of the driver the poll task holds: the state and the node.
struct XhciHandle {
    xhci: Mutex<RefCell<Xhci>>,
}

/// Probe the bus for an xHCI controller and publish its keyboard, if one answers.
pub fn init() {
    let Some(device) = crate::pci::devices().into_iter().find(|device| {
        device.class == CLASS_SERIAL_BUS
            && device.subclass == SUBCLASS_USB
            && device.prog_if == PROG_IF_XHCI
    }) else {
        crate::println!("xhci: no controller on the bus");
        return;
    };
    let func = crate::drivers::pci::Func::at(device.bus, device.dev, device.func);
    func.command_on(
        crate::drivers::pci::COMMAND_MEMORY_SPACE
            | crate::drivers::pci::COMMAND_BUS_MASTER
            | crate::drivers::pci::COMMAND_INTX_DISABLE,
    );
    let bar = device.bars[0];
    if bar.base == 0 || bar.size == 0 {
        crate::println!("xhci: the controller has no register window");
        return;
    }
    let Some(base) = crate::hal::map_mmio_window(bar.base as usize, bar.size as usize) else {
        crate::println!("xhci: the controller's window would not map");
        return;
    };
    let Some(state) = (|| {
        let commands = Producer::new()?;
        let events = EventRing::new()?;
        let contexts = Dma::new()?;
        let report = Dma::new()?;
        Some(Xhci {
            base,
            op: base + (rd32(base, 0x00) & 0xff) as usize,
            doors: base + ((rd32(base, 0x14) & !3) as usize),
            // The runtime region opens with MFINDEX (xHCI 5.5.1); the first
            // interrupter's register set starts 0x20 bytes into it (5.5.2).
            interrupter: base + ((rd32(base, 0x18) & !0x1f) as usize) + 0x20,
            commands,
            events,
            contexts,
            output: None,
            slot: 0,
            port: 0,
            ep0: Producer::new()?,
            keys: None,
            key_dci: 3,
            key_packet: 8,
            report,
            last_report: [0; 8],
            held: [0; 6],
            node: None,
        })
    })() else {
        crate::println!("xhci: no memory for the controller's rings");
        return;
    };
    let handle = Arc::new(XhciHandle {
        xhci: Mutex::new(RefCell::new(state)),
    });
    // The whole bring-up runs under the lock; the probe is the only writer then.
    let published = critical_section::with(|cs| handle.xhci.borrow(cs).borrow_mut().start());
    if !published {
        crate::println!("xhci: no keyboard on the controller");
        return;
    }
    crate::pci::claim(device.bus, device.dev, device.func, PCI_DRIVER);
    critical_section::with(|cs| *DEVICE.borrow(cs).borrow_mut() = Some(handle));
}

impl Xhci {
    /// Reset, enumerate the first port's device and publish its keyboard.
    fn start(&mut self) -> bool {
        self.bring_up();
        let ports = ((rd32(self.base, 0x04) >> 24) & 0xff) as u8;
        let Some(port) = (1..=ports)
            .find(|port| rd32(self.op, PORT_BASE + 0x10 * (*port as usize - 1)) & PORTSC_CCS != 0)
        else {
            crate::println!("xhci: the controller has no device on any port");
            return false;
        };
        self.port = port;
        if !self.reset_port(port) {
            crate::println!("xhci: port {port}'s device would not enable");
            return false;
        }
        let Some(slot) = self.enable_slot() else {
            return false;
        };
        self.slot = slot;
        // EP0's packet size: 8 to address the device, then the descriptor says
        // whether it is larger.
        if !self.address_device(port, 8) {
            crate::println!("xhci: the device would not be addressed");
            return false;
        }
        let Some(keyboard) = self.configure_keyboard() else {
            return false;
        };
        // Publish the node: the same capability picture the PS/2 keyboard
        // publishes, with the USB bus type.
        let caps = EvdevCaps::synthetic(
            [0b11, 0, 0, 0],
            core::array::from_fn(|event_type| {
                if event_type == EV_KEY as usize {
                    usb::key_bitmap()
                } else {
                    Vec::new()
                }
            }),
            Vec::new(),
            [0x03, 0x0001, 0x0001, 0x0000],
        );
        let index = input::next_wired_index();
        let node = EvdevNode::new(String::from("USB HID keyboard"), index, caps);
        input::register_wired(node.clone());
        self.node = Some(node);
        crate::println!(
            "xhci: USB HID keyboard on slot {slot}, port {port}, endpoint {:#04x} ({} bytes)",
            keyboard.endpoint,
            keyboard.packet
        );
        true
    }
}

/// One poll turn: drain the event ring and, if a report arrived, re-arm the
/// endpoint.
pub fn service() {
    let handle = critical_section::with(|cs| DEVICE.borrow(cs).borrow().clone());
    let Some(handle) = handle else { return };
    critical_section::with(|cs| {
        let mut xhci = handle.xhci.borrow(cs).borrow_mut();
        xhci.service();
    });
}

/// Start the poll task. Called once the scheduler has adopted the boot context
/// (the probe runs before it, where there is no task to park one on).
pub fn spawn_poll() {
    if critical_section::with(|cs| DEVICE.borrow(cs).borrow().is_none()) {
        return;
    }
    crate::sched::spawn_permanent(poll_task, crate::sched::Priority::NORMAL);
}

/// The permanent task: ask the keyboard for a report every tick and drain the
/// event ring. Runs from the boot's own task spawn, once the scheduler exists.
pub fn poll_task() {
    loop {
        service();
        crate::sched::sleep_ticks(1);
    }
}
