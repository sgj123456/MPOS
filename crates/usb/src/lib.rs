#![no_std]

//! USB's pure half: TRBs, descriptors and the boot keyboard's report.
//!
//! An xHCI controller's interface is memory: a command ring, an event ring and
//! per-endpoint transfer rings, each a ring of fixed 16-byte **TRBs** with a
//! cycle bit that says which lap an entry belongs to. Nearly every decision a
//! driver makes is arithmetic over those 16 bytes - which bits carry the type,
//! where a completion's code and slot live, how a control transfer's three
//! stages differ - and arithmetic is worth a test.
//!
//! The second half is what a device *answers*: the device descriptor, the
//! configuration walk that finds a HID boot keyboard's interrupt endpoint, and
//! the eight-byte boot report turned into Linux keycodes. Those are the same
//! rules a host build can argue with, which is why they live here and not in
//! the driver beside the mapped registers (`docs/notes/` §15.51).

extern crate alloc;

use alloc::vec::Vec;

/// One transfer request block: 16 bytes the controller reads (rings) or
/// writes (event ring).
pub const TRB_BYTES: usize = 16;

/// The TRB types this kernel builds or reads, from xHCI 1.1 table 6-91.
pub const TYPE_NORMAL: u32 = 1;
pub const TYPE_SETUP_STAGE: u32 = 2;
pub const TYPE_DATA_STAGE: u32 = 3;
pub const TYPE_STATUS_STAGE: u32 = 4;
pub const TYPE_LINK: u32 = 6;
pub const TYPE_ENABLE_SLOT: u32 = 9;
pub const TYPE_ADDRESS_DEVICE: u32 = 11;
pub const TYPE_CONFIGURE_ENDPOINT: u32 = 12;
pub const TYPE_TRANSFER_EVENT: u32 = 32;
pub const TYPE_COMMAND_COMPLETION: u32 = 33;
pub const TYPE_PORT_STATUS_CHANGE: u32 = 34;

/// One entry of a ring, as the controller sees it: a 64-bit parameter, a
/// 32-bit status and a 32-bit control word (xHCI 1.1 §4.11.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Trb {
    pub parameter: u64,
    pub status: u32,
    pub control: u32,
}

impl Trb {
    pub fn to_bytes(self) -> [u8; TRB_BYTES] {
        let mut raw = [0u8; TRB_BYTES];
        raw[0..8].copy_from_slice(&self.parameter.to_le_bytes());
        raw[8..12].copy_from_slice(&self.status.to_le_bytes());
        raw[12..16].copy_from_slice(&self.control.to_le_bytes());
        raw
    }

    pub fn from_bytes(raw: &[u8]) -> Option<Trb> {
        if raw.len() < TRB_BYTES {
            return None;
        }
        Some(Trb {
            parameter: u64::from_le_bytes(raw[0..8].try_into().ok()?),
            status: u32::from_le_bytes(raw[8..12].try_into().ok()?),
            control: u32::from_le_bytes(raw[12..16].try_into().ok()?),
        })
    }
}

/// The control word's type field (bits 10..=15).
pub fn trb_type(trb: &Trb) -> u32 {
    (trb.control >> 10) & 0x3f
}

/// Whether this entry belongs to the lap the consumer is reading.
pub fn trb_cycle(trb: &Trb) -> bool {
    trb.control & 1 != 0
}

/// A normal (bulk or interrupt) transfer: `length` bytes to or from `buffer`.
///
/// `ioc` asks for a transfer event on completion, which every polled endpoint
/// here wants; without it the controller is silent and the ring's tail never
/// comes back.
pub fn normal(buffer: u64, length: u32, ioc: bool, cycle: bool) -> Trb {
    Trb {
        parameter: buffer,
        status: length & 0x1_ffff,
        control: (TYPE_NORMAL << 10) | ((ioc as u32) << 5) | cycle as u32,
    }
}

/// The setup stage of a control transfer: the eight request bytes in the
/// parameter, `wLength` in the status word, and the transfer direction in
/// `TRT` (0 none, 2 OUT, 3 IN).
pub fn setup(request: [u8; 8], direction: TransferDirection, cycle: bool) -> Trb {
    let mut parameter = [0u8; 8];
    parameter.copy_from_slice(&request);
    Trb {
        parameter: u64::from_le_bytes(parameter),
        // The transfer length of a setup stage is the eight request bytes
        // themselves. `IDT` (bit 6 of the control word) says the parameter
        // *is* that data; `wLength` (how much the data stage moves) is bytes
        // 6..8 of the request, not this field.
        status: 8,
        control: (TYPE_SETUP_STAGE << 10)
            | (1 << 6)
            | ((direction.trt() as u32) << 16)
            | cycle as u32,
    }
}

/// The data stage of a control transfer.
pub fn data(buffer: u64, length: u32, direction: TransferDirection, cycle: bool) -> Trb {
    Trb {
        parameter: buffer,
        status: length,
        control: (TYPE_DATA_STAGE << 10)
            | (1 << 5)
            | (((direction == TransferDirection::In) as u32) << 16)
            | cycle as u32,
    }
}

/// The status stage of a control transfer: always a zero-length OUT unless the
/// transfer had no data stage.
pub fn status(cycle: bool) -> Trb {
    Trb {
        parameter: 0,
        status: 0,
        control: (TYPE_STATUS_STAGE << 10) | (1 << 5) | cycle as u32,
    }
}

/// Which way a control transfer's data stage moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferDirection {
    None,
    Out,
    In,
}

impl TransferDirection {
    /// `TRT`, xHCI 1.1 table 6-97: 0 no data, 2 OUT, 3 IN.
    fn trt(self) -> u8 {
        match self {
            TransferDirection::None => 0,
            TransferDirection::Out => 2,
            TransferDirection::In => 3,
        }
    }
}

/// Enable Slot: the controller answers which slot number this device takes.
pub fn enable_slot(cycle: bool) -> Trb {
    Trb {
        parameter: 0,
        status: 0,
        control: (TYPE_ENABLE_SLOT << 10) | cycle as u32,
    }
}

/// Address Device: hand the controller the input context (slot + EP0) for
/// `slot`, which is what makes the device answer on its own address.
pub fn address_device(input_context: u64, slot: u8, cycle: bool) -> Trb {
    Trb {
        parameter: input_context,
        status: 0,
        control: (TYPE_ADDRESS_DEVICE << 10) | ((slot as u32) << 24) | cycle as u32,
    }
}

/// Configure Endpoint: install the interfaces' endpoints from `input_context`.
pub fn configure_endpoint(input_context: u64, slot: u8, cycle: bool) -> Trb {
    Trb {
        parameter: input_context,
        status: 0,
        control: (TYPE_CONFIGURE_ENDPOINT << 10) | ((slot as u32) << 24) | cycle as u32,
    }
}

/// A link TRB: closes a ring, cycling back to `dequeue` and (with `toggle`)
/// flipping the cycle bit so the controller can tell one lap from the next.
pub fn link(dequeue: u64, toggle: bool, cycle: bool) -> Trb {
    Trb {
        parameter: dequeue,
        status: 0,
        control: (TYPE_LINK << 10) | ((toggle as u32) << 1) | cycle as u32,
    }
}

/// One command completion, read off the event ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion {
    /// The slot the command was about (0 for slot-less commands).
    pub slot: u8,
    /// The completion code: 1 is Success, everything else a refusal.
    pub code: u8,
}

impl Completion {
    pub const SUCCESS: u8 = 1;

    pub fn ok(&self) -> bool {
        self.code == Self::SUCCESS
    }
}

/// The completion a command-completion event carries, if this TRB is one.
pub fn completion(trb: &Trb) -> Option<Completion> {
    if trb_type(trb) != TYPE_COMMAND_COMPLETION {
        return None;
    }
    Some(Completion {
        // The slot lives in control bits 24..=31 of a command completion
        // event (xHCI 1.1 table 6-93); the code in status bits 24..=31.
        slot: ((trb.control >> 24) & 0xff) as u8,
        code: ((trb.status >> 24) & 0xff) as u8,
    })
}

/// One transfer event: how many bytes an endpoint actually moved.
pub fn transfer_event(trb: &Trb) -> Option<u32> {
    if trb_type(trb) != TYPE_TRANSFER_EVENT {
        return None;
    }
    Some(trb.status & 0x1_ffff)
}

/// The device descriptor, from the 18 bytes a GET_DESCRIPTOR(device) answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceDescriptor {
    pub max_packet0: u8,
    pub vendor: u16,
    pub product: u16,
    pub configurations: u8,
}

/// Parse a device descriptor: `bLength` 18, `bDescriptorType` 1.
pub fn device_descriptor(bytes: &[u8]) -> Option<DeviceDescriptor> {
    if bytes.len() < 18 || bytes[0] < 18 || bytes[1] != 1 {
        return None;
    }
    Some(DeviceDescriptor {
        // `bMaxPacketSize0` is byte 7 for every speed above full? No - it is
        // byte 7 for full and low speed, and byte 7 is where the value lives in
        // the 18-byte descriptor whatever the speed; the *value* is what the
        // speed allows.
        max_packet0: bytes[7],
        vendor: u16::from_le_bytes([bytes[8], bytes[9]]),
        product: u16::from_le_bytes([bytes[10], bytes[11]]),
        configurations: bytes[17],
    })
}

/// The HID boot keyboard's endpoint and pace, found in a configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HidKeyboard {
    pub interface: u8,
    pub endpoint: u8,
    pub packet: u16,
    pub interval: u8,
    pub subclass: u8,
    pub protocol: u8,
}

/// A configuration's total length and, if it carries one, its boot keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Configuration {
    pub total_length: u16,
    pub keyboard: Option<HidKeyboard>,
}

/// Walk a configuration descriptor and find the boot keyboard interface.
///
/// The walk is length-driven: every descriptor starts with `bLength` and
/// `bDescriptorType`, so a type this crate does not know is stepped over rather
/// than refused - which is what lets the same function read QEMU's and a real
/// board's configuration. A keyboard is interface class 3 (HID), subclass 1
/// (boot) and protocol 1 (keyboard) with an interrupt IN endpoint; anything
/// else is passed over.
pub fn configuration(bytes: &[u8]) -> Option<Configuration> {
    let mut offset = 0usize;
    let mut total_length = 0u16;
    let mut current: Option<(u8, u8, u8, u8)> = None; // interface, subclass, protocol, alt
    let mut keyboard = None;
    while offset + 2 <= bytes.len() {
        let length = bytes[offset] as usize;
        let kind = bytes[offset + 1];
        if length < 2 || offset + length > bytes.len() {
            return None;
        }
        match kind {
            // Configuration.
            2 if length >= 9 => {
                total_length = u16::from_le_bytes([bytes[offset + 2], bytes[offset + 3]]);
            }
            // Interface: bInterfaceNumber, bAlternateSetting, bNumEndpoints,
            // bInterfaceClass, bInterfaceSubClass, bInterfaceProtocol.
            4 if length >= 9 => {
                current = Some((
                    bytes[offset + 2],
                    bytes[offset + 5],
                    bytes[offset + 6],
                    bytes[offset + 7],
                ));
            }
            // Endpoint: bEndpointAddress, bmAttributes, wMaxPacketSize,
            // bInterval.
            5 if length >= 7 => {
                if let Some((interface, class, subclass, protocol)) = current {
                    let address = bytes[offset + 2];
                    let attributes = bytes[offset + 3];
                    let interrupt = attributes & 0x03 == 0x03;
                    let is_in = address & 0x80 != 0;
                    if class == 3 && subclass == 1 && protocol == 1 && interrupt && is_in {
                        keyboard = Some(HidKeyboard {
                            interface,
                            endpoint: address,
                            packet: u16::from_le_bytes([bytes[offset + 4], bytes[offset + 5]])
                                & 0x7ff,
                            interval: bytes[offset + 6],
                            subclass,
                            protocol,
                        });
                    }
                }
            }
            _ => {}
        }
        offset += length;
    }
    if total_length == 0 {
        return None;
    }
    Some(Configuration {
        total_length,
        keyboard,
    })
}

/// A boot keyboard report's bytes: modifier mask, one reserved byte, then six
/// usage ids.
pub const BOOT_REPORT_BYTES: usize = 8;

/// The modifier keys, in the order the boot report's first byte names them.
pub const MODIFIERS: [u16; 8] = [
    29,  // Left Control
    42,  // Left Shift
    56,  // Left Alt
    125, // Left GUI
    97,  // Right Control
    54,  // Right Shift
    100, // Right Alt
    126, // Right GUI
];

/// The Linux keycode a HID usage id names, for the keys a boot keyboard's
/// report can carry. `None` is an id this kernel does not map - reported as
/// nothing rather than as a wrong key.
pub fn usage_keycode(usage: u8) -> Option<u16> {
    // HID Usage Tables 1.4, section 10 (Keyboard/Keypad page 0x07), against
    // linux/input-event-codes.h. Only the keys a 104-key keyboard has are
    // named; the rest - media, ACPI, Braille - are deliberately absent.
    Some(match usage {
        0x04 => 30,                                // a
        0x05 => 48,                                // b
        0x06 => 46,                                // c
        0x07 => 32,                                // d
        0x08 => 18,                                // e
        0x09 => 33,                                // f
        0x0a => 34,                                // g
        0x0b => 35,                                // h
        0x0c => 23,                                // i
        0x0d => 36,                                // j
        0x0e => 37,                                // k
        0x0f => 38,                                // l
        0x10 => 50,                                // m
        0x11 => 49,                                // n
        0x12 => 24,                                // o
        0x13 => 25,                                // p
        0x14 => 16,                                // q
        0x15 => 19,                                // r
        0x16 => 31,                                // s
        0x17 => 20,                                // t
        0x18 => 22,                                // u
        0x19 => 47,                                // v
        0x1a => 17,                                // w
        0x1b => 45,                                // x
        0x1c => 21,                                // y
        0x1d => 44,                                // z
        0x1e => 2,                                 // 1
        0x1f => 3,                                 // 2
        0x20 => 4,                                 // 3
        0x21 => 5,                                 // 4
        0x22 => 6,                                 // 5
        0x23 => 7,                                 // 6
        0x24 => 8,                                 // 7
        0x25 => 9,                                 // 8
        0x26 => 10,                                // 9
        0x27 => 11,                                // 0
        0x28 => 28,                                // Enter
        0x29 => 1,                                 // Escape
        0x2a => 14,                                // Backspace
        0x2b => 15,                                // Tab
        0x2c => 57,                                // Space
        0x2d => 12,                                // Minus
        0x2e => 13,                                // Equal
        0x2f => 26,                                // Left Brace
        0x30 => 27,                                // Right Brace
        0x31 => 43,                                // Backslash
        0x32 => 86,                                // Non-US hash (Linux's 102nd key)
        0x33 => 39,                                // Semicolon
        0x34 => 40,                                // Apostrophe
        0x35 => 41,                                // Grave
        0x36 => 51,                                // Comma
        0x37 => 52,                                // Dot
        0x38 => 53,                                // Slash
        0x39 => 58,                                // Caps Lock
        0x3a..=0x45 => 59 + (usage - 0x3a) as u16, // F1..F12
        0x46 => 99,                                // Print Screen
        0x47 => 70,                                // Scroll Lock
        0x48 => 119,                               // Pause
        0x49 => 110,                               // Insert
        0x4a => 102,                               // Home
        0x4b => 104,                               // Page Up
        0x4c => 111,                               // Delete
        0x4d => 107,                               // End
        0x4e => 109,                               // Page Down
        0x4f => 106,                               // Right
        0x50 => 105,                               // Left
        0x51 => 108,                               // Down
        0x52 => 103,                               // Up
        0x53 => 69,                                // Num Lock
        0x54 => 98,                                // Keypad Slash
        0x55 => 55,                                // Keypad Asterisk
        0x56 => 74,                                // Keypad Minus
        0x57 => 78,                                // Keypad Plus
        0x58 => 96,                                // Keypad Enter
        0x59 => 79,                                // Keypad 1
        0x5a => 80,                                // Keypad 2
        0x5b => 81,                                // Keypad 3
        0x5c => 75,                                // Keypad 4
        0x5d => 76,                                // Keypad 5
        0x5e => 77,                                // Keypad 6
        0x5f => 71,                                // Keypad 7
        0x60 => 72,                                // Keypad 8
        0x61 => 73,                                // Keypad 9
        0x62 => 82,                                // Keypad 0
        0x63 => 83,                                // Keypad Dot
        0x64 => 86,                                // 102nd (same key as Non-US hash)
        0x65 => 127,                               // Compose
        0x66 => 116,                               // Power
        0x67 => 117,                               // Keypad Equal
        _ => return None,
    })
}

/// Every keycode [`usage_keycode`] and [`MODIFIERS`] can produce, as an
/// `EV_KEY` bitmap - the set libinput reads to decide a node is a keyboard.
pub fn key_bitmap() -> Vec<u8> {
    let mut bits = alloc::vec![0u8; (127 / 8) + 1];
    let mut set = |code: u16| {
        bits[(code / 8) as usize] |= 1 << (code % 8);
    };
    for usage in 0x04..=0x67u8 {
        if let Some(code) = usage_keycode(usage) {
            set(code);
        }
    }
    for code in MODIFIERS {
        set(code);
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trb_is_its_sixteen_bytes() {
        let trb = Trb {
            parameter: 0x1122_3344_5566_7788,
            status: 0x99aa_bbcc,
            control: 0xddee_ff00,
        };
        assert_eq!(Trb::from_bytes(&trb.to_bytes()), Some(trb));
        assert_eq!(Trb::from_bytes(&[0u8; 15]), None);
    }

    #[test]
    fn a_normal_transfer_says_its_type_length_and_cycle() {
        let trb = normal(0x1000, 8, true, true);
        assert_eq!(trb_type(&trb), TYPE_NORMAL);
        assert!(trb_cycle(&trb));
        assert_eq!(trb.status, 8);
        assert_eq!(trb.control & (1 << 5), 1 << 5, "IOC is bit 5");
        assert_eq!(trb.parameter, 0x1000);
    }

    #[test]
    fn a_control_transfer_stages_a_request_a_direction_and_a_status() {
        let request = [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x12, 0x00];
        let setup = setup(request, TransferDirection::In, false);
        assert_eq!(trb_type(&setup), TYPE_SETUP_STAGE);
        assert_eq!(setup.parameter, u64::from_le_bytes(request));
        assert_eq!(setup.status, 8, "the request itself is eight bytes");
        assert_eq!(
            (setup.control >> 6) & 1,
            1,
            "IDT says the parameter is that data"
        );
        assert_eq!((setup.control >> 16) & 0x3, 3, "IN is TRT=3");

        let data = data(0x2000, 18, TransferDirection::In, true);
        assert_eq!(trb_type(&data), TYPE_DATA_STAGE);
        assert_eq!((data.control >> 16) & 1, 1, "data stage DIR=IN");
        assert!(trb_cycle(&data));

        let status = status(true);
        assert_eq!(trb_type(&status), TYPE_STATUS_STAGE);
    }

    #[test]
    fn a_command_completion_carries_its_slot_and_code() {
        let trb = Trb {
            control: (TYPE_COMMAND_COMPLETION << 10) | (3 << 24),
            status: 1 << 24,
            ..Trb::default()
        };
        let event = completion(&trb).expect("a completion event");
        assert_eq!(event.slot, 3);
        assert_eq!(event.code, Completion::SUCCESS);
        assert!(event.ok());
        assert_eq!(completion(&normal(0, 1, true, true)), None);
    }

    #[test]
    fn a_link_flips_the_cycle_on_the_lap_and_a_transfer_event_reports_its_length() {
        let link = link(0x3000, true, false);
        assert_eq!(trb_type(&link), TYPE_LINK);
        assert_eq!(link.parameter, 0x3000);
        assert_eq!(link.control & (1 << 1), 1 << 1, "toggle is bit 1");
        let event = Trb {
            control: TYPE_TRANSFER_EVENT << 10,
            status: 8,
            ..Trb::default()
        };
        assert_eq!(transfer_event(&event), Some(8));
    }

    #[test]
    fn a_device_descriptor_names_what_the_answer_says() {
        let mut bytes = [0u8; 18];
        bytes[0] = 18;
        bytes[1] = 1;
        bytes[7] = 8;
        bytes[8..10].copy_from_slice(&0x0627u16.to_le_bytes());
        bytes[10..12].copy_from_slice(&0x0001u16.to_le_bytes());
        bytes[17] = 1;
        let device = device_descriptor(&bytes).expect("a device descriptor");
        assert_eq!(device.max_packet0, 8);
        assert_eq!(device.vendor, 0x0627);
        assert_eq!(device.product, 1);
        assert_eq!(device.configurations, 1);
        assert_eq!(device_descriptor(&bytes[..17]), None);
        bytes[1] = 2;
        assert_eq!(device_descriptor(&bytes), None);
    }

    /// A configuration with a HID boot keyboard: the configuration header, one
    /// interface, its HID descriptor (a type the walk must step over) and the
    /// interrupt IN endpoint.
    fn keyboard_configuration() -> [u8; 34] {
        let mut bytes = [0u8; 34];
        bytes[0] = 9;
        bytes[1] = 2;
        bytes[2..4].copy_from_slice(&34u16.to_le_bytes());
        bytes[4] = 1; // one interface
        bytes[9] = 9;
        bytes[10] = 4; // interface
        bytes[11] = 0; // interface 0
        bytes[12] = 0; // alternate 0
        bytes[13] = 1; // one endpoint
        bytes[14] = 3; // HID
        bytes[15] = 1; // boot
        bytes[16] = 1; // keyboard
        bytes[18] = 9;
        bytes[19] = 0x21; // HID descriptor, stepped over
        bytes[27] = 7;
        bytes[28] = 5; // endpoint
        bytes[29] = 0x81; // IN, endpoint 1
        bytes[30] = 0x03; // interrupt
        bytes[31..33].copy_from_slice(&8u16.to_le_bytes());
        bytes[33] = 10; // every 10 ms
        bytes
    }

    #[test]
    fn a_configuration_walk_finds_the_boot_keyboards_endpoint() {
        let bytes = keyboard_configuration();
        let config = configuration(&bytes).expect("a configuration");
        assert_eq!(config.total_length, 34);
        let keyboard = config.keyboard.expect("a boot keyboard");
        assert_eq!(keyboard.interface, 0);
        assert_eq!(keyboard.endpoint, 0x81);
        assert_eq!(keyboard.packet, 8);
        assert_eq!(keyboard.interval, 10);
        assert_eq!(keyboard.subclass, 1);
        assert_eq!(keyboard.protocol, 1);
    }

    #[test]
    fn a_non_keyboard_interface_is_not_a_keyboard() {
        let mut bytes = keyboard_configuration();
        bytes[16] = 2; // mouse
        let config = configuration(&bytes).expect("a configuration");
        assert_eq!(config.keyboard, None);

        let mut bytes = keyboard_configuration();
        bytes[29] = 0x01; // an OUT endpoint
        let config = configuration(&bytes).expect("a configuration");
        assert_eq!(config.keyboard, None);
    }

    #[test]
    fn the_keycode_table_names_the_keys_a_boot_report_can_carry() {
        assert_eq!(usage_keycode(0x04), Some(30)); // a
        assert_eq!(usage_keycode(0x1d), Some(44)); // z
        assert_eq!(usage_keycode(0x27), Some(11)); // 0
        assert_eq!(usage_keycode(0x28), Some(28)); // Enter
        assert_eq!(usage_keycode(0x29), Some(1)); // Escape
        assert_eq!(usage_keycode(0x2c), Some(57)); // Space
        assert_eq!(usage_keycode(0x60), Some(72)); // Keypad 8
        assert_eq!(usage_keycode(0x00), None, "no key is not a key");
        assert_eq!(usage_keycode(0xa5), None, "a media key is not mapped");
    }

    #[test]
    fn the_bitmap_covers_every_key_the_tables_name() {
        let bits = key_bitmap();
        let has = |code: u16| {
            let byte = (code / 8) as usize;
            byte < bits.len() && bits[byte] & (1 << (code % 8)) != 0
        };
        assert!(has(30), "a");
        assert!(has(28), "Enter");
        assert!(has(42), "Left Shift");
        assert!(has(126), "Right GUI");
        assert!(!has(200), "a code nothing names");
    }
}
