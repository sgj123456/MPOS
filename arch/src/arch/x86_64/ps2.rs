//! The i8042 keyboard controller, as registers and handshakes.
//!
//! Two ports and a config byte: status at `0x64`, data at `0x60`, and a
//! controller whose commands and the keyboard's are told apart by which port
//! a write lands in. The decode of what the keyboard says is not here - it is
//! pure arithmetic over the bytes, and lives host-tested in `crates/evdev`'s
//! `scan1`. What is here is everything a host test cannot argue with: the
//! self-test, the clocking, the translation bit, and the bounded waits a
//! 1980s controller answers at its own pace.
//!
//! Every wait is a bounded poll, and every bound is a refusal: a machine
//! without a working controller - a hypervisor that hides the pair, a board
//! whose firmware left it dead - is a machine this module reports `false`
//! for, not one it hangs the boot on. The same rule the AHCI driver keeps:
//! a device that did not answer is a log line and an absent node.

use x86_64::instructions::port::Port;

/// How many status polls a single handshake step may take before the
/// controller is declared not to be answering. The i8042 answers its
/// commands in microseconds; this bound is thousands of times that, and a
/// device that cannot clear a flag inside it is a device that will not clear
/// it at all.
const WAIT_LIMIT: usize = 100_000;

/// The controller's status port.
const STATUS_PORT: u16 = 0x64;
/// The data port - keyboard bytes out of it, keyboard commands into it; the
/// controller's own commands go through the status port.
const DATA_PORT: u16 = 0x60;

/// Status: an output byte is waiting in the data port.
const OBF: u8 = 1 << 0;
/// Status: the input buffer will take a write.
const IBF: u8 = 1 << 1;
/// Status: the waiting byte belongs to the second (mouse) port, not ours.
const MOUSE: u8 = 1 << 5;

/// Controller commands, written to the status port.
const CMD_DISABLE_KBD: u8 = 0xad;
const CMD_ENABLE_KBD: u8 = 0xae;
const CMD_SELF_TEST: u8 = 0xaa;
const CMD_READ_CONFIG: u8 = 0x20;
const CMD_WRITE_CONFIG: u8 = 0x60;
/// The controller self-test's answer: "I am present and my RAM passed".
const SELF_TEST_OK: u8 = 0x55;

/// Keyboard commands, written to the data port.
const KBD_ENABLE_SCANNING: u8 = 0xf4;
/// The keyboard's ACK, to every command it accepts.
const KBD_ACK: u8 = 0xfa;

/// Config byte: interrupt enable for the first port, translation to scan
/// code set 1 - the codes `crates/evdev`'s `scan1` decodes - and the first
/// port's clock *running* (the disable bit clear).
const CONFIG_KBD_IRQ: u8 = 1 << 0;
const CONFIG_XLATE: u8 = 1 << 6;
const CONFIG_KBD_CLOCK_DISABLE: u8 = 1 << 4;

fn status() -> u8 {
    unsafe { Port::new(STATUS_PORT).read() }
}

fn data() -> u8 {
    unsafe { Port::new(DATA_PORT).read() }
}

fn command(value: u8) {
    unsafe { Port::new(STATUS_PORT).write(value) }
}

/// Write to the keyboard, through the data port once the input buffer is free.
fn keyboard_write(value: u8) -> bool {
    for _ in 0..WAIT_LIMIT {
        if status() & IBF == 0 {
            unsafe { Port::new(DATA_PORT).write(value) };
            return true;
        }
    }
    false
}

/// Wait for a response byte, or report the controller silent.
fn wait_response() -> Option<u8> {
    for _ in 0..WAIT_LIMIT {
        if status() & OBF != 0 {
            return Some(data());
        }
    }
    None
}

/// Drain whatever is waiting, so a firmware-typed byte or a stale mouse
/// packet cannot be decoded as the first keystroke.
fn flush_output() {
    for _ in 0..WAIT_LIMIT {
        if status() & OBF == 0 {
            return;
        }
        let _ = data();
    }
}

/// Probe the controller and bring its keyboard port up.
///
/// The order is the controller's own: disable the port so its bytes stop
/// mid-configuration, prove the controller is alive with its self-test,
/// enable the port, set the config byte's interrupt and translate bits, ask
/// the keyboard to scan, and confirm the ACK. A step that times out stops
/// the bring-up - a half-enabled controller is not one to unmask a line on.
///
/// `true` is a keyboard that is scanning; the caller unmasks the line after.
pub fn enable_keyboard() -> bool {
    flush_output();
    command(CMD_DISABLE_KBD);
    flush_output();

    // The self-test is the presence question: a machine with no i8042 - a
    // hypervisor that hides the pair - answers nothing here, and everything
    // after would be talking to nothing.
    command(CMD_SELF_TEST);
    if wait_response() != Some(SELF_TEST_OK) {
        return false;
    }

    command(CMD_ENABLE_KBD);

    // The config byte, read back and rewritten rather than assumed: whatever
    // the firmware left is the baseline, and the two bits this kernel needs
    // - the keyboard's interrupt line and translation to set 1, whose codes
    // `scan1` decodes - are set onto it, with the keyboard's clock enabled
    // by clearing the disable bit.
    command(CMD_READ_CONFIG);
    let Some(config) = wait_response() else {
        return false;
    };
    let next = (config | CONFIG_KBD_IRQ | CONFIG_XLATE) & !CONFIG_KBD_CLOCK_DISABLE;
    command(CMD_WRITE_CONFIG);
    if !keyboard_write(next) {
        return false;
    }

    // Ask the keyboard itself to scan, and wait for its ACK - the one
    // exchange that proves the *device* behind the controller is talking.
    if !keyboard_write(KBD_ENABLE_SCANNING) {
        return false;
    }
    if wait_response() != Some(KBD_ACK) {
        return false;
    }
    // The ACK read may have raced a first keystroke in; nothing queued
    // before this line is a byte this kernel should decode.
    flush_output();
    true
}

/// Take one keyboard byte, if the controller holds one.
///
/// A mouse byte is consumed and swallowed - it is not this device's byte,
/// and leaving it in the buffer would jam the line and starve the keyboard
/// half. The loop is bounded by the buffer's own depth: the i8042 holds one
/// output byte, so two turns are the most a real drain needs and the limit
/// is armour against a controller whose status never clears.
pub fn take_byte() -> Option<u8> {
    for _ in 0..4 {
        let status = status();
        if status & OBF == 0 {
            return None;
        }
        let byte = data();
        if status & MOUSE == 0 {
            return Some(byte);
        }
    }
    None
}
