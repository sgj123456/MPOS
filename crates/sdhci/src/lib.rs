#![no_std]

//! The SD Host Controller's register vocabulary, and the words an eMMC card
//! is spoken to with.
//!
//! The host controller is a flat register file: a command register, an
//! argument register, four response registers, a 16-bit block size and block
//! count, a transfer-mode word, and a 32-bit buffer port that moves one word
//! at a time. Almost every driver decision - which response type a command
//! takes, which bits say "read" and "block count follows", where the card's
//! capacity sits in the 512-byte extended-CSD page - is arithmetic over those
//! words, and arithmetic is what a host test can argue with. This crate holds
//! that arithmetic; `src/drivers/sdhci.rs` holds the machine's half.
//!
//! The card is spoken to in the *eMMC* dialect: `CMD1`/`CMD2`/`CMD3`/`CMD7`,
//! a 512-byte extended CSD, block addressing sized in 512-byte sectors. An SD
//! card's `ACMD41` handshake is a different protocol and is not here.

/// Register offsets in the host controller's BAR. The map is the SD Host
/// Controller Simplified Specification's, whose capability register sits at
/// 0x40 (SDHCI 2.0 and later; QEMU's model is one of those).
pub mod regs {
    /// 32-bit SDMA system address. The PIO path leaves it alone.
    pub const SDMA: u16 = 0x00;
    /// 16-bit block size, bits 11:0.
    pub const BLOCK_SIZE: u16 = 0x04;
    /// 16-bit block count.
    pub const BLOCK_COUNT: u16 = 0x06;
    /// 32-bit command argument.
    pub const ARGUMENT: u16 = 0x08;
    /// 16-bit transfer mode word.
    pub const TRANSFER_MODE: u16 = 0x0c;
    /// 16-bit command word.
    pub const COMMAND: u16 = 0x0e;
    /// Four 32-bit response registers, 0x10..0x1c.
    pub const RESPONSE: [u16; 4] = [0x10, 0x14, 0x18, 0x1c];
    /// 32-bit buffer data port.
    pub const BUFFER: u16 = 0x20;
    /// 32-bit present state.
    pub const PRESENT_STATE: u16 = 0x24;
    /// Byte: LED control, 4-bit bus width, high speed.
    pub const HOST_CONTROL: u16 = 0x28;
    /// Byte: bus power and voltage select.
    pub const POWER: u16 = 0x29;
    /// Byte: block gap control.
    pub const BLOCK_GAP: u16 = 0x2a;
    /// Byte: wakeup control.
    pub const WAKEUP: u16 = 0x2b;
    /// 16-bit clock control.
    pub const CLOCK: u16 = 0x2c;
    /// Byte: data timeout counter.
    pub const TIMEOUT: u16 = 0x2e;
    /// Byte: software reset.
    pub const SOFTWARE_RESET: u16 = 0x2f;
    /// 16-bit normal interrupt status. Write-one-to-clear.
    pub const NORMAL_INT_STATUS: u16 = 0x30;
    /// 16-bit error interrupt status.
    pub const ERROR_INT_STATUS: u16 = 0x32;
    /// 16-bit normal interrupt status enable.
    pub const NORMAL_INT_ENABLE: u16 = 0x34;
    /// 16-bit error interrupt status enable.
    pub const ERROR_INT_ENABLE: u16 = 0x36;
    /// 16-bit normal interrupt signal enable.
    pub const NORMAL_INT_SIGNAL: u16 = 0x38;
    /// 16-bit error interrupt signal enable.
    pub const ERROR_INT_SIGNAL: u16 = 0x3a;
    /// 16-bit auto-CMD12 error status.
    pub const AUTO_CMD12_ERROR: u16 = 0x3c;
    /// 64-bit capabilities, 0x40..0x48.
    pub const CAPABILITIES: u16 = 0x40;
    /// 16-bit maximum current capabilities at 0x48, then 0x4a..0x4e.
    pub const MAX_CURRENT: u16 = 0x48;
    /// 16-bit host controller version at 0xfe.
    pub const VERSION: u16 = 0xfe;
}

/// Normal-interrupt-status bits this driver reads. Every one of them is
/// write-one-to-clear, which is why the driver writes back the bits it saw
/// rather than zero.
pub mod normal {
    /// Command complete.
    pub const COMMAND_COMPLETE: u16 = 1 << 0;
    /// Transfer complete: the whole data transfer, not one block.
    pub const TRANSFER_COMPLETE: u16 = 1 << 1;
    /// Buffer write ready: the card will take one more block.
    pub const BUFFER_WRITE_READY: u16 = 1 << 4;
    /// Buffer read ready: one block has arrived.
    pub const BUFFER_READ_READY: u16 = 1 << 5;
    /// The bits that describe the data path and the command path finishing.
    pub const ALL: u16 =
        COMMAND_COMPLETE | TRANSFER_COMPLETE | BUFFER_WRITE_READY | BUFFER_READ_READY;
}

/// Present-state bits.
pub mod present {
    /// A command is in flight.
    pub const COMMAND_INHIBIT: u32 = 1 << 0;
    /// A data transfer is in flight.
    pub const DATA_INHIBIT: u32 = 1 << 1;
    /// The card's write buffer wants a block.
    pub const BUFFER_WRITE_ENABLE: u32 = 1 << 10;
    /// The card's read buffer holds a block.
    pub const BUFFER_READ_ENABLE: u32 = 1 << 11;
}

/// Clock-control bits.
pub mod clock {
    pub const INTERNAL_ENABLE: u16 = 1 << 0;
    pub const INTERNAL_STABLE: u16 = 1 << 1;
    pub const SD_CLOCK_ENABLE: u16 = 1 << 2;
    /// SDCLK frequency select is 8 bits in SDHCI 2.0, 10 in 3.0; the low 8
    /// are at bits 15:8 either way.
    pub const DIVIDER_SHIFT: u16 = 8;
}

/// Software-reset bits.
pub mod reset {
    pub const ALL: u8 = 1 << 0;
    pub const COMMAND: u8 = 1 << 1;
    pub const DATA: u8 = 1 << 2;
}

/// How a command answers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResponseType {
    /// No response (`CMD0`).
    None,
    /// 136-bit response (`CMD2`, `CMD9`).
    Long,
    /// 48-bit response, index checked (`CMD1`, `CMD8`, `CMD16`, ...).
    Short,
    /// 48-bit response with the card busy line after it (`CMD7`).
    ShortBusy,
}

impl ResponseType {
    /// The two bits the command word carries for this response.
    fn bits(self) -> u16 {
        match self {
            ResponseType::None => 0b00,
            ResponseType::Long => 0b01,
            ResponseType::Short => 0b10,
            ResponseType::ShortBusy => 0b11,
        }
    }

    /// Whether the index field of the response is checked against the index
    /// the command was sent with. A card that answers the wrong index has not
    /// answered this command at all.
    fn checks_index(self) -> bool {
        !matches!(self, ResponseType::None | ResponseType::Long)
    }

    /// Whether the CRC is checked. `CMD0` has none to check, and the long
    /// responses carry theirs in the last byte.
    fn checks_crc(self) -> bool {
        !matches!(self, ResponseType::None)
    }
}

/// The command word a command register takes: index in bits 7:0, the response
/// type in bits 1:0, the two checks, and the data-present bit.
///
/// `data` says the command has a data phase; the *direction* lives in the
/// transfer-mode word, not here.
pub fn command_word(index: u8, response: ResponseType, data: bool) -> u16 {
    let mut word = (index as u16) << 8 | response.bits();
    if response.checks_crc() {
        word |= 1 << 3;
    }
    if response.checks_index() {
        word |= 1 << 4;
    }
    if data {
        word |= 1 << 5;
    }
    word
}

/// The transfer-mode word for a single-block SDMA exchange: the card moves the
/// block through the system address register instead of the buffer port.
pub fn transfer_mode_dma(read: bool) -> u16 {
    let mut word = (1 << 1) | 1; // block count enable, DMA enable
    if read {
        word |= 1 << 4;
    }
    word
}

/// The transfer-mode word: direction, block count follows, and multi-block.
pub fn transfer_mode(read: bool, multiple: bool) -> u16 {
    let mut word = 1 << 1; // block count enable
    if read {
        word |= 1 << 4;
    }
    if multiple {
        word |= 1 << 5;
    }
    word
}

/// The block-size word: a 12-bit length.
pub fn block_size(bytes: usize) -> u16 {
    (bytes as u16) & 0x0fff
}

/// The fields of an R1 (48-bit, 32-bit payload) card status this driver
/// asks about.
pub mod r1 {
    /// The card's state field, bits 12:9.
    pub fn state(status: u32) -> u8 {
        ((status >> 9) & 0xf) as u8
    }

    /// `TRAN`: the state a selected, idle card sits in.
    pub const STATE_TRAN: u8 = 4;

    /// `READY_FOR_DATA`, bit 8: the card will take or deliver a block.
    pub fn ready_for_data(status: u32) -> bool {
        status & (1 << 8) != 0
    }

    /// The bits that mean the command failed: the AKE/ERROR pair (15/19) and
    /// every card-error bit in 22:16, plus the two out-of-range bits. The
    /// mask is the card's, not a count of them.
    pub const ERRORS: u32 = 0xfff9_8000;

    /// Whether any error bit is set.
    pub fn failed(status: u32) -> bool {
        status & ERRORS != 0
    }
}

/// The capacity questions an eMMC answers in its 512-byte extended CSD.
///
/// Only two fields are decoded here: the sector count and the card's own
/// type word (which says which commands it supports). The page is written by
/// the card and this crate reads it as bytes, so a short page is `None`
/// rather than a guess.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ExtCsd {
    /// `SEC_COUNT`: the number of 512-byte sectors the card holds.
    pub sector_count: u32,
    /// `CARD_TYPE`: bits 7:0 say which speed modes and command sets exist.
    pub card_type: u8,
    /// `BUS_WIDTH`: bits 3:0 are the bus width the card is currently in.
    pub bus_width: u8,
}

/// The extended CSD page is 512 bytes; `SEC_COUNT` sits at 212..216.
pub const EXT_CSD_BYTES: usize = 512;

/// Read the extended CSD's two fields, or `None` when the page is short or
/// names no sectors at all (a card with no media behind it).
pub fn parse_ext_csd(page: &[u8]) -> Option<ExtCsd> {
    if page.len() < EXT_CSD_BYTES {
        return None;
    }
    let sector_count = u32::from_le_bytes([page[212], page[213], page[214], page[215]]);
    if sector_count == 0 {
        return None;
    }
    Some(ExtCsd {
        sector_count,
        card_type: page[196],
        bus_width: page[183] & 0x0f,
    })
}

/// The argument that names a card as the selected one: its relative address in
/// the high half of the argument.
pub fn rca_argument(rca: u16) -> u32 {
    (rca as u32) << 16
}

/// The argument `CMD1` takes: 3.2-3.4 V, and bit 30 set to ask for *sector*
/// addressing rather than byte addressing. A card that answers with bit 31
/// set has finished its power-up.
pub const OCR_SECTOR_MODE: u32 = 1 << 30;
pub const OCR_VOLTAGE_3_3: u32 = 0x00ff_8000;
pub const OCR_BUSY: u32 = 1 << 31;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_word_carries_its_index_response_and_data_bit() {
        // CMD0: no response, no data, no checks.
        assert_eq!(command_word(0, ResponseType::None, false), 0x0000);
        // CMD1: short response, CRC and index checked.
        assert_eq!(command_word(1, ResponseType::Short, false), 0x011a);
        // CMD2: long response, CRC checked, index not.
        assert_eq!(command_word(2, ResponseType::Long, false), 0x0209);
        // CMD8: short response with a data phase.
        assert_eq!(command_word(8, ResponseType::Short, true), 0x083a);
        // CMD7: short response with busy.
        assert_eq!(command_word(7, ResponseType::ShortBusy, false), 0x071b);
    }

    #[test]
    fn a_dma_transfer_says_dma_and_the_direction() {
        // One block, through the system address register: block count enable
        // and DMA are both set, and multi-block is not.
        assert_eq!(transfer_mode_dma(false), 0b00_0011);
        assert_eq!(transfer_mode_dma(true), 0b01_0011);
    }

    #[test]
    fn the_transfer_mode_says_direction_and_block_count() {
        assert_eq!(transfer_mode(false, true), 0b10_0010);
        assert_eq!(transfer_mode(true, true), 0b11_0010);
        assert_eq!(transfer_mode(true, false), 0b01_0010);
    }

    #[test]
    fn the_block_size_is_twelve_bits() {
        assert_eq!(block_size(512), 512);
        assert_eq!(block_size(2048), 2048);
        assert_eq!(block_size(0x1234), 0x234);
    }

    #[test]
    fn an_r1_status_is_read_by_its_state_and_error_bits() {
        // READY_FOR_DATA | TRAN (state 4 << 9)
        let status = (1 << 8) | (4 << 9);
        assert_eq!(r1::state(status), r1::STATE_TRAN);
        assert!(r1::ready_for_data(status));
        assert!(!r1::failed(status));
        // OUT_OF_RANGE (bit 31) is an error.
        assert!(r1::failed(1 << 31));
        // ALE (bit 13) and the address misalign bit are not in the mask the
        // driver treats as failure, but a card error (bit 19) is.
        assert!(r1::failed(1 << 19));
        assert!(!r1::failed(1 << 13));
    }

    #[test]
    fn an_extended_csd_names_its_sector_count_or_no_media() {
        let mut page = [0u8; EXT_CSD_BYTES];
        page[212..216].copy_from_slice(&32768u32.to_le_bytes());
        page[196] = 0x57;
        page[183] = 0x09;
        let csd = parse_ext_csd(&page).expect("a page with sectors is a card");
        assert_eq!(csd.sector_count, 32768);
        assert_eq!(csd.card_type, 0x57);
        assert_eq!(csd.bus_width, 9);
        // A card reporting zero sectors is a card with no media behind it.
        assert_eq!(parse_ext_csd(&[0u8; EXT_CSD_BYTES]), None);
        assert_eq!(parse_ext_csd(&[0u8; 100]), None);
    }

    #[test]
    fn the_rca_argument_puts_the_number_in_the_high_half() {
        assert_eq!(rca_argument(1), 0x0001_0000);
    }
}
