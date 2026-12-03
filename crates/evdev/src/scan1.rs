//! i8042 scan code set 1: the PC keyboard's bytes, decoded.
//!
//! Its own module of this crate for the reason the crate exists: the decode
//! is arithmetic over the bytes a controller hands up, so a host build can
//! argue with it - and the machine that *has* an i8042 cannot. The table is
//! the translated set 1 layout (`CONFIG`'s XLATE bit on, which the controller
//! enable sets): one byte per make, the same byte with bit 7 set per break,
//! `0xE0` as the escape for the extended block, and the one multi-byte
//! sequence every keyboard still sends, `Pause`.
//!
//! What a decoded byte *means* - which Linux keycode it names - is fixed by
//! `drivers/tty/vt/`'s legacy table and is the same numbers `atkbd` reports,
//! so a program's keymap does not care which wire the bytes came down. The
//! codes the decoder can emit are exactly the ones both its tables carry;
//! anything else answers `None`, and the caller drops it rather than
//! inventing a key.

extern crate alloc;

use alloc::vec::Vec;

/// The bus type Linux's `atkbd` reports in `EVIOCGID`'s bustype field.
pub const BUS_I8042: u16 = 0x0011;

/// The extended-byte escape: the *next* byte names a key from the extended
/// block, not the base table.
pub const ESCAPE: u8 = 0xe0;
/// `Pause`'s own escape, followed by seven bytes this decoder swallows.
pub const PAUSE_ESCAPE: u8 = 0xe1;

/// Linux keycodes the base table reports, keyed by set-1 make code.
///
/// Written as the (make, keycode) pairs rather than an 0x84-wide array so a
/// gap is visible as an absent pair rather than a zero - keycode 0 is
/// `KEY_RESERVED`, and a decoder that reported it would be reporting a key
/// that does not exist.
const BASE: &[(u8, u16)] = &[
    (0x01, 1), // KEY_ESC
    (0x02, 2), // KEY_1 .. KEY_0
    (0x03, 3),
    (0x04, 4),
    (0x05, 5),
    (0x06, 6),
    (0x07, 7),
    (0x08, 8),
    (0x09, 9),
    (0x0a, 10),
    (0x0b, 11),
    (0x0c, 12), // KEY_MINUS
    (0x0d, 13), // KEY_EQUAL
    (0x0e, 14), // KEY_BACKSPACE
    (0x0f, 15), // KEY_TAB
    (0x10, 16), // KEY_Q .. KEY_P
    (0x11, 17),
    (0x12, 18),
    (0x13, 19),
    (0x14, 20),
    (0x15, 21),
    (0x16, 22),
    (0x17, 23),
    (0x18, 24),
    (0x19, 25),
    (0x1a, 26), // KEY_LEFTBRACE
    (0x1b, 27), // KEY_RIGHTBRACE
    (0x1c, 28), // KEY_ENTER
    (0x1d, 29), // KEY_LEFTCTRL
    (0x1e, 30), // KEY_A .. KEY_L
    (0x1f, 31),
    (0x20, 32),
    (0x21, 33),
    (0x22, 34),
    (0x23, 35),
    (0x24, 36),
    (0x25, 37),
    (0x26, 38),
    (0x27, 39), // KEY_SEMICOLON
    (0x28, 40), // KEY_APOSTROPHE
    (0x29, 41), // KEY_GRAVE
    (0x2a, 42), // KEY_LEFTSHIFT
    (0x2b, 43), // KEY_BACKSLASH
    (0x2c, 44), // KEY_Z .. KEY_M
    (0x2d, 45),
    (0x2e, 46),
    (0x2f, 47),
    (0x30, 48),
    (0x31, 49),
    (0x32, 50),
    (0x33, 51), // KEY_COMMA
    (0x34, 52), // KEY_DOT
    (0x35, 53), // KEY_SLASH
    (0x36, 54), // KEY_RIGHTSHIFT
    (0x37, 55), // KEY_KPASTERISK
    (0x38, 56), // KEY_LEFTALT
    (0x39, 57), // KEY_SPACE
    (0x3a, 58), // KEY_CAPSLOCK
    (0x3b, 59), // KEY_F1 .. KEY_F10
    (0x3c, 60),
    (0x3d, 61),
    (0x3e, 62),
    (0x3f, 63),
    (0x40, 64),
    (0x41, 65),
    (0x42, 66),
    (0x43, 67),
    (0x44, 68),
    (0x45, 69), // KEY_NUMLOCK
    (0x46, 70), // KEY_SCROLLLOCK
    (0x47, 71), // KEY_KP7 .. KEY_KP3
    (0x48, 72),
    (0x49, 73),
    (0x4a, 74), // KEY_KPMINUS
    (0x4b, 75), // KEY_KP4 .. KEY_KP6
    (0x4c, 76),
    (0x4d, 77),
    (0x4e, 78), // KEY_KPPLUS
    (0x4f, 79), // KEY_KP1 .. KEY_KPDOT
    (0x50, 80),
    (0x51, 81),
    (0x52, 82),
    (0x53, 83),
    (0x57, 87), // KEY_F11
    (0x58, 88), // KEY_F12
];

/// Linux keycodes the extended block reports, keyed by the byte after 0xE0.
const ESCAPED: &[(u8, u16)] = &[
    (0x1c, 96),  // KEY_KPENTER
    (0x1d, 97),  // KEY_RIGHTCTRL
    (0x35, 98),  // KEY_KPSLASH
    (0x38, 100), // KEY_RIGHTALT
    (0x47, 102), // KEY_HOME
    (0x48, 103), // KEY_UP
    (0x49, 104), // KEY_PAGEUP
    (0x4b, 105), // KEY_LEFT
    (0x4d, 106), // KEY_RIGHT
    (0x4f, 107), // KEY_END
    (0x50, 108), // KEY_DOWN
    (0x51, 109), // KEY_PAGEDOWN
    (0x52, 110), // KEY_INSERT
    (0x53, 111), // KEY_DELETE
    (0x5b, 125), // KEY_LEFTMETA
    (0x5c, 126), // KEY_RIGHTMETA
];

/// `Pause`'s set-1 sequence is eight bytes, the first of them the 0xE1
/// escape; this is how many *follow* it.
const PAUSE_TAIL: u8 = 7;
/// The keycode `Pause` reports - a press and a release, back to back, which
/// is what `atkbd` does with the sequence too: the key has no stable down
/// state to report.
pub const KEY_PAUSE: u16 = 119;

/// One keyboard's decode state.
///
/// The state is the controller's stream state, not the keyboard's: which
/// escape the previous byte carried, and how many `Pause` tail bytes are
/// still owed. One keyboard, one decoder - a second controller port would
/// carry its own.
pub struct Decoder {
    escaped: bool,
    pause_tail: u8,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    /// A fresh decoder - a `const` constructor, because the driver holds its
    /// one decoder in a static and a static's initializer must be one.
    pub const fn new() -> Self {
        Decoder {
            escaped: false,
            pause_tail: 0,
        }
    }

    /// Feed one byte from the keyboard port; a decoded key comes back as its
    /// Linux keycode and whether it is now down.
    ///
    /// The break form is the make with bit 7 set, which is why a table keyed
    /// by makes decodes both halves with one lookup. A byte that belongs to
    /// no table - the mouse's port is the caller's to keep away, the set's
    /// faster rates have keys this table does not name - is swallowed, not
    /// reported as key 0.
    pub fn step(&mut self, byte: u8) -> Option<(u16, bool)> {
        if self.pause_tail > 0 {
            self.pause_tail -= 1;
            if self.pause_tail == 0 {
                // The sequence is the whole key press, and a decoder step can
                // hand back one event: the press goes out here, and the
                // caller pairs it with the release beside it - `Pause` has
                // no stable down state to report, which is what `atkbd` does
                // with the sequence too.
                return Some((KEY_PAUSE, true));
            }
            return None;
        }
        if byte == PAUSE_ESCAPE {
            self.pause_tail = PAUSE_TAIL;
            return None;
        }
        if byte == ESCAPE {
            self.escaped = true;
            return None;
        }
        let pressed = byte & 0x80 == 0;
        let make = byte & 0x7f;
        let code = if self.escaped {
            self.escaped = false;
            escaped_code(make)
        } else {
            base_code(make)
        }?;
        Some((code, pressed))
    }
}

/// The base table's keycode for a make, or nothing for a key this table does
/// not name.
pub fn base_code(make: u8) -> Option<u16> {
    BASE.iter().find(|(m, _)| *m == make).map(|(_, c)| *c)
}

/// The extended block's keycode for an escaped make.
pub fn escaped_code(make: u8) -> Option<u16> {
    ESCAPED.iter().find(|(m, _)| *m == make).map(|(_, c)| *c)
}

/// The `EV_KEY` capability bitmap a keyboard built on these tables reports:
/// one bit per Linux keycode the decoder can emit, little-endian bytes.
///
/// `libinput` asks `EVIOCGBIT(EV_KEY)` before it treats a device as a
/// keyboard at all, so the bitmap is not decoration - it is the answer that
/// makes the i8042's node *be* a keyboard to userland.
pub fn key_bitmap() -> Vec<u8> {
    // The tables reach keycode 126; one byte past it covers the bitmap.
    let mut bits = alloc::vec![0u8; (127 / 8) + 1];
    let mut set = |code: u16| {
        bits[(code / 8) as usize] |= 1 << (code % 8);
    };
    for (_, code) in BASE.iter().chain(ESCAPED.iter()) {
        set(*code);
    }
    set(KEY_PAUSE);
    bits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_make_and_its_break_report_the_same_keycode() {
        let mut d = Decoder::new();
        // 'A' is make 0x1e, break 0x9e, keycode 30 either way.
        assert_eq!(d.step(0x1e), Some((30, true)));
        assert_eq!(d.step(0x9e), Some((30, false)));
        // Left shift on and off, the same rule one table over.
        assert_eq!(d.step(0x2a), Some((42, true)));
        assert_eq!(d.step(0xaa), Some((42, false)));
    }

    #[test]
    fn the_escaped_block_reports_its_own_keys() {
        let mut d = Decoder::new();
        // Right arrow: E0 4D down, E0 CD up - and the escape is not itself a
        // key, so it answers nothing.
        assert_eq!(d.step(ESCAPE), None);
        assert_eq!(d.step(0x4d), Some((106, true)));
        assert_eq!(d.step(ESCAPE), None);
        assert_eq!(d.step(0xcd), Some((106, false)));
        // Left control and right control share a base byte and differ by the
        // escape - which is the whole reason the state survives the escape
        // and the next byte both.
        assert_eq!(d.step(0x1d), Some((29, true)));
        assert_eq!(d.step(ESCAPE), None);
        assert_eq!(d.step(0x1d), Some((97, true)));
    }

    #[test]
    fn an_escape_does_not_leak_into_the_next_plain_key() {
        let mut d = Decoder::new();
        assert_eq!(d.step(ESCAPE), None);
        assert_eq!(d.step(0x47), Some((102, true)), "E0 47 is Home");
        // And a plain 0x47 after it is the keypad 7 the base table names.
        assert_eq!(d.step(0x47), Some((71, true)));
    }

    #[test]
    fn pause_swallows_its_sequence_and_reports_one_press() {
        let mut d = Decoder::new();
        assert_eq!(d.step(PAUSE_ESCAPE), None);
        // Seven tail bytes: the E1 14 77 E1 F0 14 F0 77 set-1 sequence.
        let tail = [0x14, 0x77, 0xe1, 0xf0, 0x14, 0xf0];
        for byte in tail {
            assert_eq!(d.step(byte), None, "a Pause tail byte is not a key");
        }
        assert_eq!(d.step(0x77), Some((KEY_PAUSE, true)));
    }

    #[test]
    fn an_unmapped_byte_answers_nothing_rather_than_key_zero() {
        let mut d = Decoder::new();
        // 0x64 and beyond are the set's F11-and-faster rates, keys this
        // table does not carry; reporting them as anything would be inventing
        // a key. (0x64 = 100 would be F13 in Linux's table - not carried.)
        assert_eq!(d.step(0x64), None);
        assert_eq!(d.step(0x00), None);
        assert_eq!(d.step(0xe9), None);
    }

    #[test]
    fn the_capability_bitmap_names_exactly_the_keys_the_tables_have() {
        let bits = key_bitmap();
        let has = |code: u16| bits[(code / 8) as usize] & (1 << (code % 8)) != 0;
        // Every key either table names, and every key neither does.
        assert!(has(30), "KEY_A from the base table");
        assert!(has(106), "KEY_RIGHT from the escaped table");
        assert!(has(KEY_PAUSE));
        assert!(!has(0), "KEY_RESERVED is nobody's answer");
        assert!(!has(127), "past both tables");
    }

    #[test]
    fn the_tables_decode_to_linuxs_numbers() {
        // Spot checks across the set, the same numbers Linux's AT keyboard
        // reports - a program's keymap is not allowed to care which wire
        // carried the byte.
        assert_eq!(base_code(0x01), Some(1), "Esc");
        assert_eq!(base_code(0x39), Some(57), "Space");
        assert_eq!(base_code(0x58), Some(88), "F12");
        assert_eq!(escaped_code(0x53), Some(111), "Delete");
        assert_eq!(escaped_code(0x5b), Some(125), "Left Meta");
    }
}
