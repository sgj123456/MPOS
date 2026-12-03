//! The i8042 keyboard, as an evdev device.
//!
//! A real machine's keyboard does not arrive on a virtio ring: it arrives on
//! IRQ1, byte by byte, from a 1980s controller whose ports and handshakes
//! live behind [`crate::hal`] (`arch::x86_64::ps2`) and whose *decode* lives
//! host-tested in `crates/evdev`'s [`scan1`]. This module is the seam's
//! kernel half: probe the controller once at boot, publish the node the bus's
//! own devices publish beside, and drain the bytes on the line's interrupt.
//!
//! The node takes the next number after the bus's own (`event2` on a machine
//! whose keyboard and tablet are virtio's), carries the `EV_KEY` bitmap the
//! decoder's tables name - which is what makes libinput treat it as a
//! keyboard at all - and answers `EVIOCGID` with the bus type an AT
//! keyboard reports. What is not here yet is the console half of the virtio
//! keyboard's service task: routing keystrokes into the active virtual
//! console. That path exists for the framebuffer console, and this machine
//! has no framebuffer yet - when one lands, this keyboard's events join the
//! same funnel rather than growing a second one.
//!
//! What the controller's line rides on - the I/O APIC when the MADT named a
//! controller for its GSI, the remapped 8259 when it did not - is the
//! machine's decision behind `crate::hal::Line::Keyboard`, not this
//! driver's: the driver names the line, and the EOI in the handler lands on
//! whichever controller delivered.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use critical_section::Mutex;

use crate::drivers::virtio::input::{self, EvdevCaps, EvdevNode};
use crate::evdev::scan1;

/// `EV_SYN`, the frame marker between one key's report and the next's.
const EV_SYN: u16 = 0x00;
/// `EV_KEY`, the event type a key press or release is.
const EV_KEY: u16 = 0x01;

/// The keyboard's node, once the boot published it.
static NODE: Mutex<RefCell<Option<Arc<EvdevNode>>>> = Mutex::new(RefCell::new(None));

/// One keyboard's decode state, kept across interrupts: the `0xE0` escape
/// and the `Pause` sequence's tail are state of the *stream*, and a key
/// split across two interrupts decodes only if the state survived.
static DECODER: Mutex<RefCell<scan1::Decoder>> = Mutex::new(RefCell::new(scan1::Decoder::new()));

/// Probe the controller and publish its keyboard, if it answers.
///
/// `false` from the controller is an ordinary answer on a machine without
/// the port pair - the boot continues without the device, the same rule the
/// bus's own probes keep. The line is unmasked last, so nothing can arrive
/// before the node exists to carry it.
pub fn register() {
    if !crate::hal::ps2_enable_keyboard() {
        crate::println!("ps2: no i8042 answered; the machine's own keyboard stays absent");
        return;
    }
    // The capability picture a keyboard must present for libinput to treat
    // it as one: the EV_KEY bitmap of every key the decoder's tables carry,
    // and the bus/vendor identity an AT keyboard reports.
    let caps = EvdevCaps::synthetic(
        [0b11, 0, 0, 0],
        core::array::from_fn(|event_type| {
            if event_type == EV_KEY as usize {
                scan1::key_bitmap()
            } else {
                Vec::new()
            }
        }),
        Vec::new(),
        [scan1::BUS_I8042, 0x0001, 0x0001, 0x0000],
    );
    let index = input::next_wired_index();
    let node = EvdevNode::new(String::from("AT Translated Set 2 keyboard"), index, caps);
    input::register_wired(node.clone());
    critical_section::with(|cs| *NODE.borrow(cs).borrow_mut() = Some(node));
    crate::hal::unmask(crate::hal::Line::Keyboard);
    crate::println!("ps2: i8042 keyboard on irq 1, published as event{index}");
}

/// One i8042 interrupt's work: drain the controller, decode the bytes, queue
/// the keys.
///
/// Port reads and the decode sit in the critical section - the decoder is
/// one keyboard's state, and a second interrupt on a uniprocessor cannot
/// arrive inside it - and the node's injection waits until the section is
/// dropped, because each injected record wakes readers that re-check the
/// window at once. No allocation: the buffer is a fixed array, and a burst
/// the array cannot hold keeps the rest in the controller's own buffer for
/// the next interrupt, which is where it would be anyway.
pub fn service_irq() {
    let mut codes = [(0u16, false); 16];
    let mut count = 0usize;
    critical_section::with(|cs| {
        let mut decoder = DECODER.borrow(cs).borrow_mut();
        while count < codes.len() {
            let Some(byte) = crate::hal::ps2_take_byte() else {
                break;
            };
            let Some((code, pressed)) = decoder.step(byte) else {
                continue;
            };
            codes[count] = (code, pressed);
            count += 1;
        }
    });
    if count == 0 {
        return;
    }
    let node = critical_section::with(|cs| NODE.borrow(cs).borrow().clone());
    let Some(node) = node else {
        // A keystroke before the boot published the node: the line is
        // unmasked only after the node exists, so this is not a race this
        // machine can take - but dropping is the honest answer if it ever
        // does, not a queue nobody reads.
        return;
    };
    for (code, pressed) in &codes[..count] {
        node.inject(EV_KEY, *code, if *pressed { 1 } else { 0 });
        // `Pause` has no stable down state: the decoder reports its sequence
        // as one press, and the release is paired here.
        if *code == scan1::KEY_PAUSE {
            node.inject(EV_KEY, *code, 0);
        }
        node.inject(EV_SYN, 0, 0);
    }
}
