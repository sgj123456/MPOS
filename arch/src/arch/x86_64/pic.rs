//! 8259 PIC.
//!
//! The legacy PIC is what QEMU's q35 machine wires the PIT and keyboard to. It
//! remains the route for exactly two lines - the scheduler's tick (IRQ0) and
//! COM1's input (IRQ4) - because both work on every machine the kernel boots
//! and moving them buys nothing on one core. The wired lines after those
//! (PS/2, the RTC's alarm, further serial ports) route through the I/O APIC
//! (`ioapic.rs`), whose controllers the MADT names; message-signalled
//! interrupts bypass both and go to the local APIC directly. The remapped PIC
//! stays initialised on every boot, as the floor that keeps the tick arriving
//! on a machine whose firmware left nothing else working.

use x86_64::instructions::port::Port;

const PIC1_CMD: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_CMD: u16 = 0xa0;
const PIC2_DATA: u16 = 0xa1;

/// The edge/level control registers: bit N of `ELCR1` is IRQ N's trigger mode,
/// bit N of `ELCR2` is IRQ N+8's. Both come out of reset as edge on every line.
const ELCR1: u16 = 0x4d0;

const ICW1_INIT: u8 = 0x11;
const ICW4_8086: u8 = 0x01;

/// Vectors the two PICs are remapped onto. IRQ0..7 -> 32..39, IRQ8..15 -> 40..47.
pub const IRQ0_VECTOR: u8 = 32;
pub const IRQ8_VECTOR: u8 = 40;

pub fn remap() {
    unsafe {
        let mut cmd1: Port<u8> = Port::new(PIC1_CMD);
        let mut cmd2: Port<u8> = Port::new(PIC2_CMD);
        let mut data1: Port<u8> = Port::new(PIC1_DATA);
        let mut data2: Port<u8> = Port::new(PIC2_DATA);

        // Save masks so we can restore them after the init sequence clobbers them.
        let mask1 = data1.read();
        let mask2 = data2.read();

        cmd1.write(ICW1_INIT);
        cmd2.write(ICW1_INIT);
        data1.write(IRQ0_VECTOR);
        data2.write(IRQ8_VECTOR);
        data1.write(4); // PIC1 has slave on IRQ2
        data2.write(2); // slave identity
        data1.write(ICW4_8086);
        data2.write(ICW4_8086);

        data1.write(mask1);
        data2.write(mask2);
    }
}

/// Mask (disable) or unmask (enable) one IRQ line.
pub fn set_masked(irq: u8, masked: bool) {
    let (port, bit) = if irq < 8 {
        (PIC1_DATA, irq)
    } else {
        (PIC2_DATA, irq - 8)
    };
    unsafe {
        let mut p: Port<u8> = Port::new(port);
        let value = p.read();
        let next = if masked {
            value | (1 << bit)
        } else {
            value & !(1 << bit)
        };
        p.write(next);
    }
}

/// Make one line **level**-triggered (or put it back to edge).
///
/// An edge-triggered 8259 latches a line's pending bit on its rising edge and
/// will not latch it again while the line stays high. That is exactly what a
/// receiver wants *not* to hear: a 16550 asserts its interrupt while a byte
/// sits in the FIFO, so a drain that stops with the FIFO still non-empty
/// (a pasted burst arrives faster than one visit empties it) leaves the line
/// high, no edge ever comes again, and the rest of the burst waits forever.
/// Measured before this existed: 2000 bytes pasted, ~64 echoed by the one
/// drain, then the console was deaf to keys and to `Ctrl-A s` alike.
///
/// Linux gives the same answer when the 8250 asks for its interrupt
/// (`make_8259A_irq`): the line is level, so the pending bit follows the FIFO
/// and the EOI re-delivers the interrupt while any byte remains. The PIT and
/// the keyboard keep the edge lines they want, and every other line keeps the
/// reset mode.
pub fn set_level_triggered(irq: u8, level: bool) {
    let (port, bit) = if irq < 8 {
        (ELCR1, irq)
    } else {
        (ELCR1 + 1, irq - 8)
    };
    unsafe {
        let mut p: Port<u8> = Port::new(port);
        let value = p.read();
        let next = if level {
            value | (1 << bit)
        } else {
            value & !(1 << bit)
        };
        p.write(next);
    }
}

/// Whether `irq` is programmed level-triggered rather than edge.
///
/// The boot's console check reads COM1's line with this: an edge programme is
/// a receiver that goes deaf as soon as a burst outruns one drain
/// ([`set_level_triggered`]).
pub fn line_is_level_triggered(irq: u8) -> bool {
    let (port, bit) = if irq < 8 {
        (ELCR1, irq)
    } else {
        (ELCR1 + 1, irq - 8)
    };
    let mut p: Port<u8> = Port::new(port);
    // SAFETY: the register is the PIC's, and reading it has no side effect.
    let value = unsafe { p.read() };
    value & (1 << bit) != 0
}

/// Non-specific EOI. Fine for a uniprocessor kernel without priority nesting.
pub fn end_of_interrupt(irq: u8) {
    unsafe {
        if irq >= 8 {
            let mut slave: Port<u8> = Port::new(PIC2_CMD);
            slave.write(0x20);
        }
        let mut master: Port<u8> = Port::new(PIC1_CMD);
        master.write(0x20);
    }
}
