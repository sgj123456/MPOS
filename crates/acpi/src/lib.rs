#![no_std]

//! ACPI tables: the machine, describing itself, as bytes.
//!
//! x86_64 firmware hands the kernel almost nothing directly - no device tree,
//! and a memory map that says where RAM is but not what is in it. What it does
//! publish is ACPI: a root pointer, a tree of tables behind it, and in those
//! tables the machine's account of its own devices, buses and windows. `NOTES.md`
//! §7.4's PCI identity chain and this crate's first consumer both read them.
//!
//! The first consumer is **MCFG**, the memory-mapped configuration table. A
//! PCIe machine may decode configuration space as *memory* rather than through
//! the 0xcf8/0xcfc port pair: one 4 KiB page per function, one 1 MiB window per
//! bus, and MCFG names where those windows are. Linux calls the mechanism ECAM
//! (or MMCONFIG) and prefers it, because mechanism 1's address register has
//! eight bits of offset - 256 bytes per function, no PCIe extended
//! capabilities - while a memory window reaches all 4 KiB. Reading MCFG is
//! therefore what "enumerate over MMIO, ports as the fallback" starts with, and
//! [`function_offset`] is the layout both spellings of "where is this function"
//! are computed from: the window-relative one ([`EcamRange::offset`]) and the
//! bus-relative one a kernel needs when it maps the window a bus at a time.
//!
//! MCFG was the first table this crate read and it is not the only one the
//! machine publishes. Under the same reader discipline sit the rest of the
//! fixed description: [`parse_fadt`] for the fixed registers (the PM1 event
//! and control blocks, the PM timer, the reset register, the CMOS century
//! byte), [`parse_madt`] for the interrupt controllers (LAPICs, I/O APICs and
//! the source overrides that renumber the ISA lines on a PC; the GIC
//! descriptions an aarch64 ACPI machine carries instead), [`parse_hpet`] for
//! the event timer, [`parse_spcr`] for the serial port the firmware chose as
//! its console, and [`scan_s5`] for the sleep types a shutdown asks the DSDT
//! for.
//!
//! Why this is its own crate: nothing in it can fail at boot for a reason a
//! host test cannot reproduce. Every question it answers - is this a root
//! pointer, does this table's checksum hold, how long is it, where are its
//! memory windows - is arithmetic on a `&[u8]`, and arithmetic is worth a test.
//! What stays outside is the machine's half: *reading* a physical table (the
//! caller maps it, because only the machine knows how) and deciding what to do
//! with a window (`src/drivers/pci.rs`).
//!
//! Two rules the reader keeps, both of them the shape `crates/fdt` records for
//! the same reason - a firmware that lies must not make the kernel read past the
//! buffer it was handed. First, a table's declared length is checked against the
//! buffer that *arrived* rather than trusted; second, a checksum is a condition
//! on using the table rather than a note about it, so a table that fails is
//! refused rather than parsed loosely. Neither rule can be relaxed by a caller.

extern crate alloc;

use alloc::vec::Vec;

/// The root pointer's signature: eight bytes, `RSD PTR ` - the space is part of
/// it, and a reader that trims it matches nothing.
pub const RSDP_SIGNATURE: &[u8; 8] = b"RSD PTR ";

/// The ACPI 1.0 root pointer: signature, checksum, OEM id, revision, RSDT.
pub const RSDP_V1_LEN: usize = 20;
/// The ACPI 2.0 root pointer, which appends a length, the XSDT and a second
/// checksum covering the whole of it.
pub const RSDP_V2_LEN: usize = 36;

/// Every ACPI table begins with the same 36-byte header: signature, length,
/// revision, checksum, six bytes of OEM id, eight of OEM table id, four of OEM
/// revision, four of creator id and four of creator revision.
pub const SDT_HEADER_LEN: usize = 36;

/// The memory-mapped configuration table's signature.
pub const MCFG_SIGNATURE: &[u8; 4] = b"MCFG";

/// The eight reserved bytes MCFG keeps between its header and its first
/// configuration-space entry.
///
/// Not padding this reader may skip by assuming: the bytes are *there*, and a
/// reader that started its entry loop at the header's end would read the
/// reserved word as an entry's base address, the entry's base as its segment, and
/// the entry's end bus as its own - which is not a window any machine has, but is
/// a perfectly plausible-looking answer (`base 0`, `buses 0..=224` was what the
/// first version of this parser produced on a machine whose window is really
/// `0xe000_0000`, buses 0..=255). The reserved field exists because the table was
/// published before the entry format was, and a parser has to know.
pub const MCFG_RESERVED_LEN: usize = 8;

/// One bus's worth of configuration space in an ECAM window: 32 devices × 8
/// functions × 4 KiB.
pub const ECAM_BUS_BYTES: u64 = 1 << 20;

/// The sum of every byte of a table is zero when its checksum holds. One
/// function for both the root pointer and a table, because the rule is one
/// rule.
///
/// ```
/// use mpos_acpi::checksum_ok;
///
/// // A wrapping sum: bytes that overflow past 255 still come back to zero.
/// assert!(checksum_ok(&[0x01, 0x02, 0xFD]));
/// assert!(!checksum_ok(&[0x01, 0x02, 0xFC]));
/// assert!(checksum_ok(&[])); // the empty sum is already zero
/// ```
pub fn checksum_ok(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)) == 0
}

/// A root pointer that has been validated: where the root table is, and which
/// width its entries are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rsdp {
    /// The ACPI revision the machine claims. Two or above means the extended
    /// half is present and authoritative.
    pub revision: u8,
    /// The 32-bit root table's address, which every revision carries.
    pub rsdt: u32,
    /// The 64-bit root table's address; zero on a 1.0 machine.
    pub xsdt: u64,
}

impl Rsdp {
    /// Whether to walk the XSDT rather than the RSDT - the extended root is the
    /// one a revision-2 machine means, and reading the 32-bit one on such a
    /// machine would miss every table above 4 GiB.
    pub fn has_xsdt(&self) -> bool {
        self.revision >= 2 && self.xsdt != 0
    }
}

/// Validate a root pointer and read what it names.
///
/// `bytes` is the 36-byte window the firmware published an RSDP in - the caller
/// has already found it (UEFI names it in its configuration table, or it sits
/// in the first kilobyte of EBDA) and this only decides whether what is there is
/// a root pointer. A revision-1 pointer is accepted with `xsdt` zero; a
/// revision-2 one is checked against its *extended* checksum, which covers the
/// bytes the 1.0 checksum does not.
pub fn parse_rsdp(bytes: &[u8]) -> Option<Rsdp> {
    if bytes.len() < RSDP_V1_LEN || &bytes[0..8] != RSDP_SIGNATURE {
        return None;
    }
    if !checksum_ok(&bytes[..RSDP_V1_LEN]) {
        return None;
    }
    let revision = bytes[15];
    let rsdt = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
    let mut xsdt = 0u64;
    if revision >= 2 {
        if bytes.len() < RSDP_V2_LEN || !checksum_ok(&bytes[..RSDP_V2_LEN]) {
            return None;
        }
        xsdt = u64::from_le_bytes(bytes[24..32].try_into().ok()?);
    }
    Some(Rsdp {
        revision,
        rsdt,
        xsdt,
    })
}

/// A table's header, read far enough to trust the rest of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdtHeader {
    pub signature: [u8; 4],
    pub length: u32,
    pub revision: u8,
}

/// The length a table claims for itself, without validating anything.
///
/// This exists because of the order a reader has to work in when the table is in
/// memory it cannot read at once: the header says how long the table is, and the
/// rest of the header's validation - the checksum, and the length against the
/// buffer that arrived - cannot happen until that many bytes are in hand.
/// [`parse_header`] is the validating door and this is not: a caller reads the
/// first [`SDT_HEADER_LEN`] bytes, asks this how much more there is, reads that
/// much, and then calls [`parse_header`] on the whole of it. A caller that
/// trusted this instead of validating would be believing a number the firmware
/// wrote.
///
/// ```
/// use mpos_acpi::declared_length;
///
/// // A header's length field at offset 4, little-endian - read without any
/// // validation, which is exactly why parse_header must still be called.
/// let mut bytes = [0u8; 36];
/// bytes[..4].copy_from_slice(b"APIC");
/// bytes[4..8].copy_from_slice(&0x100u32.to_le_bytes());
/// assert_eq!(declared_length(&bytes), Some(0x100));
/// // Fewer than the header's own 36 bytes answer nothing at all.
/// assert_eq!(declared_length(&[0u8; 7]), None);
/// ```
pub fn declared_length(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < SDT_HEADER_LEN {
        return None;
    }
    Some(u32::from_le_bytes(bytes[4..8].try_into().ok()?))
}

/// Validate one table's header against the bytes that arrived.
///
/// A table whose declared length runs past its buffer, or is shorter than the
/// header itself, is refused rather than clamped: the length is what every
/// reader after this one will stride by, so a wrong one is not a table this
/// crate can describe.
///
/// ```
/// use mpos_acpi::{SDT_HEADER_LEN, parse_header};
///
/// // A minimal valid table: signature, length = the whole 36-byte header,
/// // and a checksum byte that makes the sum of all bytes wrap to zero.
/// let mut bytes = [0u8; SDT_HEADER_LEN];
/// bytes[..4].copy_from_slice(b"APIC");
/// bytes[4..8].copy_from_slice(&(SDT_HEADER_LEN as u32).to_le_bytes());
/// bytes[8] = 1; // revision
/// bytes[SDT_HEADER_LEN - 1] = 0u8.wrapping_sub(
///     bytes[..SDT_HEADER_LEN - 1].iter().fold(0u8, |s, b| s.wrapping_add(*b)),
/// );
/// let h = parse_header(&bytes).expect("a whole table");
/// assert_eq!(&h.signature, b"APIC");
/// assert_eq!(h.length, SDT_HEADER_LEN as u32);
/// // The same header claiming more bytes than arrived is refused, not clamped.
/// bytes[4..8].copy_from_slice(&64u32.to_le_bytes());
/// assert_eq!(parse_header(&bytes), None);
/// // And so is one claiming fewer than the header's own length.
/// bytes[4..8].copy_from_slice(&4u32.to_le_bytes());
/// assert_eq!(parse_header(&bytes), None);
/// ```
pub fn parse_header(bytes: &[u8]) -> Option<SdtHeader> {
    if bytes.len() < SDT_HEADER_LEN {
        return None;
    }
    let length = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let length = length as usize;
    if length < SDT_HEADER_LEN || length > bytes.len() {
        return None;
    }
    if !checksum_ok(&bytes[..length]) {
        return None;
    }
    Some(SdtHeader {
        signature: bytes[0..4].try_into().ok()?,
        length: length as u32,
        revision: bytes[8],
    })
}

/// The table addresses a root table names.
///
/// `wide` is the RSDT/XSDT difference and nothing else: an XSDT holds 64-bit
/// addresses, an RSDT 32. A trailing partial entry - a length that is not a
/// whole number of entries - is ignored rather than read past, which is the same
/// rule as everywhere else here.
pub fn table_entries(body: &[u8], wide: bool) -> Vec<u64> {
    let stride = if wide { 8 } else { 4 };
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + stride <= body.len() {
        let address = if wide {
            u64::from_le_bytes(body[at..at + 8].try_into().expect("8 bytes"))
        } else {
            u32::from_le_bytes(body[at..at + 4].try_into().expect("4 bytes")) as u64
        };
        out.push(address);
        at += stride;
    }
    out
}

/// Where one function's 4 KiB of configuration space starts inside *one bus's*
/// mebibyte of a window.
///
/// The layout is ECAM's and nothing else: 15 bits of device (its five, shifted
/// past the function's three), then three of function, then the 12-bit register
/// offset a caller adds. It is a door of its own rather than a piece of
/// [`EcamRange::offset`] because a kernel maps the window a bus at a time and so
/// needs the *within-bus* half without a bus term - and writing the layout down
/// twice is how the two spellings would drift. [`EcamRange::offset`] is the bus
/// term plus this.
pub fn function_offset(device: u8, function: u8) -> Option<u64> {
    if device > 31 || function > 7 {
        return None;
    }
    Some(((device as u64) << 15) | ((function as u64) << 12))
}

/// One memory-mapped configuration window, as MCFG describes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EcamRange {
    /// Where the window is in physical address space.
    pub base: u64,
    /// The PCI segment group it decodes. Almost every machine has one, segment
    /// zero; the field is why the machine's PCI addresses carry a domain.
    pub segment: u16,
    /// The first and last bus numbers the window covers.
    pub start_bus: u8,
    pub end_bus: u8,
}

impl EcamRange {
    /// How much address space the window spans.
    pub fn len(&self) -> u64 {
        (self.end_bus as u64 + 1 - self.start_bus as u64) * ECAM_BUS_BYTES
    }

    /// Whether the window is empty - a table may name a range no bus is in, and
    /// a caller that mapped it anyway would map a page nothing uses.
    pub fn is_empty(&self) -> bool {
        self.end_bus < self.start_bus
    }

    /// Where one function's 4 KiB of configuration space starts, inside the
    /// window - or `None` for a bus the window does not cover.
    ///
    /// The arithmetic is the ECAM layout and nothing else: the bus's place in the
    /// window, then [`function_offset`]'s device and function bits, then the
    /// 12-bit register offset a caller adds.
    pub fn offset(&self, bus: u8, device: u8, function: u8) -> Option<u64> {
        if self.is_empty() || bus < self.start_bus || bus > self.end_bus {
            return None;
        }
        Some(((bus - self.start_bus) as u64) << 20 | function_offset(device, function)?)
    }
}

/// Every window an MCFG table names, in the table's order.
///
/// The body is the whole table, header included, and the entries begin after
/// [`MCFG_RESERVED_LEN`] reserved bytes rather than at the header's end. A table
/// with no room for even one entry is an empty answer rather than a refusal - the
/// header is a well-formed table that describes no window, which is a fact about
/// a machine rather than a corrupt table.
pub fn parse_mcfg(bytes: &[u8]) -> Vec<EcamRange> {
    let Some(header) = parse_header(bytes) else {
        return Vec::new();
    };
    if header.signature != *MCFG_SIGNATURE {
        return Vec::new();
    }
    let body_start = SDT_HEADER_LEN + MCFG_RESERVED_LEN;
    let end = header.length as usize;
    let mut out = Vec::new();
    let mut at = body_start;
    // Each entry is 16 bytes: a 64-bit base, a 16-bit segment, the first and
    // last bus, and four reserved bytes.
    while at + 16 <= end {
        let base = u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"));
        let segment = u16::from_le_bytes(bytes[at + 8..at + 10].try_into().expect("2 bytes"));
        let start_bus = bytes[at + 10];
        let end_bus = bytes[at + 11];
        out.push(EcamRange {
            base,
            segment,
            start_bus,
            end_bus,
        });
        at += 16;
    }
    out
}

// ---------------------------------------------------------------------------
// The Generic Address Structure
// ---------------------------------------------------------------------------

/// A Generic Address Structure: one register, wherever the firmware put it.
///
/// The fixed-architecture register blocks the newer tables describe - the PM1
/// event and control blocks, the PM timer, the reset register - are named by
/// one of these rather than a bare address, because the same register file can
/// sit behind the port pair on a PC and in memory-mapped space on a
/// reduced-hardware machine. The access *space* is the field that differs, and
/// a reader that assumed one of the two would reach the wrong place on the
/// other kind of machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gas {
    /// Which address space the register lives in.
    pub address_space: u8,
    /// How many bits the register is, in one access.
    pub bit_width: u8,
    /// The bit offset of the field inside the access.
    pub bit_offset: u8,
    /// The access size the register wants (0 = undefined: use the width).
    pub access_size: u8,
    /// Where the register is, inside its address space.
    pub address: u64,
}

/// System memory space: the register is memory-mapped.
pub const GAS_SYSTEM_MEMORY: u8 = 0;
/// System I/O space: the register is behind the port pair.
pub const GAS_SYSTEM_IO: u8 = 1;
/// PCI configuration space.
pub const GAS_PCI_CONFIGURATION: u8 = 2;

impl Gas {
    /// Whether the address names a memory-mapped register - and names one at
    /// all, since a zero address is how a GAS says "this block is not here".
    pub fn is_memory(&self) -> bool {
        self.address_space == GAS_SYSTEM_MEMORY && self.address != 0
    }

    /// Whether the address names a port-I/O register - and names one at all.
    pub fn is_io(&self) -> bool {
        self.address_space == GAS_SYSTEM_IO && self.address != 0
    }
}

/// Read `n` bytes at `at`, or nothing when the table ends first.
fn rd(bytes: &[u8], at: usize, n: usize) -> Option<&[u8]> {
    bytes.get(at..at.checked_add(n)?)
}

fn rd16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(rd(bytes, at, 2)?.try_into().ok()?))
}

fn rd32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(rd(bytes, at, 4)?.try_into().ok()?))
}

fn rd64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(rd(bytes, at, 8)?.try_into().ok()?))
}

/// Read a Generic Address Structure at `at`, or nothing past the table's end.
fn read_gas(bytes: &[u8], at: usize) -> Option<Gas> {
    let gas = rd(bytes, at, 12)?;
    Some(Gas {
        address_space: gas[0],
        bit_width: gas[1],
        bit_offset: gas[2],
        access_size: gas[3],
        address: u64::from_le_bytes(gas[4..12].try_into().expect("a GAS is 12 bytes")),
    })
}

// ---------------------------------------------------------------------------
// FADT - the fixed registers
// ---------------------------------------------------------------------------

/// The Fixed ACPI Description Table's signature.
pub const FADT_SIGNATURE: &[u8; 4] = b"FACP";

/// The FADT flags bit that marks a *reduced-hardware* platform: one whose
/// fixed registers are memory-mapped and whose legacy PC half (the i8259, the
/// SMIs, the port-pair spelling) is not there to fall back on. Nearly every
/// aarch64 ACPI machine sets it.
pub const FADT_HW_REDUCED: u32 = 1 << 20;

/// The fixed registers, as the FADT describes them.
///
/// Each block is a [`Gas`], because the block's access space is part of what
/// the table says about it. A revision-1 table carries only the 32-bit PC
/// spellings, and those are port-I/O addresses; a revision-3 table carries the
/// 64-bit ones and a reader prefers them whenever they name a register - the
/// same preference Linux keeps, and for the same reason: a zero there is how
/// the table says "use the old word", not "there is no block".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fadt {
    /// The system control interrupt: the GSI/INTID the power button, the
    /// RTC's ACPI alarm and the GPEs arrive on.
    pub sci_int: u16,
    /// The SMI command port, with the values that switch ACPI mode on and
    /// off. Meaningless on a machine that never had SMI-driven ACPI mode.
    pub smi_cmd: u32,
    pub acpi_enable: u8,
    pub acpi_disable: u8,
    /// The PM1 event block: status and enable words. The power button's bit
    /// (8) lives in its first register group. `None` when the table names no
    /// block at all, which a reduced-hardware machine is free to do.
    pub pm1a_event: Option<Gas>,
    pub pm1b_event: Option<Gas>,
    /// The PM1 control block: the SLP_TYP/SLP_EN words a sleep writes to.
    /// `None` the same way - and a machine with no PM1a has no port to write
    /// an S5 to.
    pub pm1a_control: Option<Gas>,
    pub pm1b_control: Option<Gas>,
    /// The PM timer: a 24- or 32-bit counter at 3.579545 MHz, the one clock a
    /// PC has besides the PIT. `None` on the reduced-hardware machines whose
    /// only timer is their architecture timer.
    pub pm_timer: Option<Gas>,
    /// The first general-purpose event block.
    pub gpe0_block: Option<Gas>,
    pub pm1_event_len: u8,
    pub pm1_control_len: u8,
    pub pm_timer_len: u8,
    pub gpe0_block_len: u8,
    /// The CMOS register index that holds the century. Zero means "no century
    /// register"; a reader must not invent 0x32 when the table says zero.
    pub century: u8,
    pub flags: u32,
    /// The ACPI reset register and the value that resets through it. `None`
    /// when the table names no register - which is most revision-1 tables.
    pub reset: Option<(Gas, u8)>,
    /// The sleep control and status registers of a reduced-hardware machine:
    /// where an S5 is *written* when there is no SMI command port to ask.
    pub sleep_control: Option<Gas>,
    pub sleep_status: Option<Gas>,
    /// Where the DSDT is (the 64-bit address when the table carries one).
    pub dsdt: u64,
    /// Where the FACS is.
    pub facs: u64,
    /// The machine's preferred power-management profile.
    pub preferred_profile: u8,
}

impl Fadt {
    /// Whether the machine is a reduced-hardware platform
    /// ([`FADT_HW_REDUCED`]): memory-mapped fixed registers, no PC legacy.
    pub fn hw_reduced(&self) -> bool {
        self.flags & FADT_HW_REDUCED != 0
    }
}

/// Read the fixed registers out of a FADT, refusing a table too short to
/// carry its own flags word.
///
/// The preference between the 32-bit and 64-bit spellings is the one rule a
/// reader can get subtly wrong, twice. A zero in an X_ field means "fall
/// back", not "the block is at zero" - no machine puts PM1a at zero. And a
/// non-zero X_ field means "the same register, in 64 bits", not "some other
/// address": a revision-3 table from a firmware that never maintained the
/// X_ half carries junk there, and trusting it follows a pointer off the
/// machine. The two fields agreeing is what an honest table shows.
pub fn parse_fadt(bytes: &[u8]) -> Option<Fadt> {
    let header = parse_header(bytes)?;
    if header.signature != *FADT_SIGNATURE {
        return None;
    }
    // Everything through FLAGS is what a reader cannot do without; `rd32`
    // refusing a short table is the length check.
    let flags = rd32(bytes, 112)?;
    let sci_int = rd16(bytes, 46)?;
    let smi_cmd = rd32(bytes, 48)?;
    let pm1a_evt32 = rd32(bytes, 56)?;
    let pm1b_evt32 = rd32(bytes, 60)?;
    let pm1a_cnt32 = rd32(bytes, 64)?;
    let pm1b_cnt32 = rd32(bytes, 68)?;
    let pm_tmr32 = rd32(bytes, 76)?;
    let gpe0_32 = rd32(bytes, 80)?;
    // Past here every read is bounds-checked, because tables shorter than the
    // full revision-5 layout end wherever their revision stops.
    let pm1_event_len = bytes[88];
    let pm1_control_len = bytes[89];
    let pm_timer_len = bytes[91];
    let gpe0_block_len = bytes[92];
    let century = bytes[106];
    let preferred_profile = bytes[45];

    // One preference, written once: the 64-bit GAS when it names the *same*
    // register the 32-bit word does (or the 32-bit word is absent, which is
    // how a register above 4 GiB is spelled), and the 32-bit word otherwise.
    //
    // "Non-zero" alone is not trust: QEMU's revision-3 FADT fills the X_
    // fields it never maintained with plausible-looking junk - an X_DSDT of
    // `0x600_0000_2001` beside an honest 32-bit DSDT at `0x7fe6_7000` was
    // the reading that found this - and a reader that prefers it follows a
    // pointer into address space nobody mapped. The specification's own
    // contract is that the two fields name the same register, truncated;
    // agreement is what an honest table shows, and disagreement is a table
    // whose 32-bit word is the one its firmware maintained.
    let block = |x_off: usize, fallback: u32, width: u8| -> Option<Gas> {
        let honest_x =
            |gas: Gas| gas.address != 0 && (fallback == 0 || gas.address == fallback as u64);
        if let Some(gas) = read_gas(bytes, x_off).filter(|gas| honest_x(*gas)) {
            return Some(gas);
        }
        if fallback != 0 {
            Some(Gas {
                address_space: GAS_SYSTEM_IO,
                bit_width: width,
                bit_offset: 0,
                access_size: 0,
                address: fallback as u64,
            })
        } else {
            None
        }
    };
    let pm1a_event = block(156, pm1a_evt32, pm1_event_len * 8);
    let pm1a_control = block(180, pm1a_cnt32, pm1_control_len * 8);
    let pm_timer = block(216, pm_tmr32, pm_timer_len * 8);
    let pm1b_event = block(168, pm1b_evt32, pm1_event_len * 8);
    let pm1b_control = block(192, pm1b_cnt32, pm1_control_len * 8);
    let gpe0_block = block(228, gpe0_32, gpe0_block_len * 8);

    // The reset register is optional twice over: a short table carries no GAS
    // at all, and a table that carries one may still name no register.
    let reset = match read_gas(bytes, 116) {
        Some(gas) if gas.address != 0 => bytes.get(128).map(|value| (gas, *value)),
        _ => None,
    };
    let sleep_control = read_gas(bytes, 252).filter(|gas| gas.address != 0);
    let sleep_status = read_gas(bytes, 264).filter(|gas| gas.address != 0);

    // The same agreement rule as the register blocks: the 64-bit address
    // wins when it names the same table the 32-bit word does, or when the
    // 32-bit word is absent (a table above 4 GiB). QEMU's junk X_DSDT is
    // what made the rule, not an afterthought.
    let agree = |x: Option<u64>, fallback: u32| match x {
        Some(x) if x != 0 && (fallback == 0 || x == fallback as u64) => x,
        _ => fallback as u64,
    };
    let dsdt = agree(rd64(bytes, 148), rd32(bytes, 40)?);
    let facs = agree(rd64(bytes, 140), rd32(bytes, 36)?);

    Some(Fadt {
        sci_int,
        smi_cmd,
        acpi_enable: bytes[52],
        acpi_disable: bytes[53],
        pm1a_event,
        pm1b_event,
        pm1a_control,
        pm1b_control,
        pm_timer,
        gpe0_block,
        pm1_event_len,
        pm1_control_len,
        pm_timer_len,
        gpe0_block_len,
        century,
        flags,
        reset,
        sleep_control,
        sleep_status,
        dsdt,
        facs,
        preferred_profile,
    })
}

// ---------------------------------------------------------------------------
// MADT - the interrupt controllers
// ---------------------------------------------------------------------------

/// The Multiple APIC Description Table's signature. The name says APIC and the
/// table is where a PC's interrupt controllers are described - and where an
/// aarch64 ACPI machine describes its GIC, in the same entry walk.
pub const MADT_SIGNATURE: &[u8; 4] = b"APIC";

/// The MADT flags bit saying the machine boots in PIC mode (the 8259 wired
/// through the APICs), which is why the timer override exists at all.
pub const MADT_PCAT_COMPAT: u32 = 1;

/// A processor's local interrupt controller, from a type-0 (LAPIC) or type-9
/// (x2APIC) entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MadtLapic {
    /// The ACPI processor UID the namespace names it by.
    pub processor_uid: u32,
    /// The ID the LAPIC answers with (its `LAPIC ID` register's value).
    pub apic_id: u32,
    pub flags: u32,
    /// Whether this entry was the x2APIC spelling.
    pub x2apic: bool,
}

/// The LAPIC flags bit saying the processor may be started.
pub const MADT_LAPIC_ENABLED: u32 = 1;
/// The LAPIC flags bit saying the processor may be brought online while the
/// machine runs - an addition the enabled bit alone did not cover.
pub const MADT_LAPIC_ONLINE_CAPABLE: u32 = 1 << 1;

/// One I/O APIC: where it is, and which global interrupt its first input is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MadtIoapic {
    pub id: u8,
    /// The MMIO base of its register file (`IOREGSEL`/`IOWIN`).
    pub address: u64,
    /// The global system interrupt number of its input line 0.
    pub gsi_base: u32,
}

/// An interrupt source override: one ISA line, renumbered.
///
/// The 8259's lines and global interrupt numbers agree for most of the bus,
/// and the disagreements are the table's whole point: the PIT's output leaves
/// the chip on `IRQ2` but is wired to the cascade input, so a machine that
/// routes it through an I/O APIC publishes "source 2 → GSI 2" here, and the
/// timer's edge/level and polarity often change with it. A reader that
/// assumed identity for all sixteen lines puts the PIT on the wrong input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MadtOverride {
    /// The source bus (`0` = ISA).
    pub bus: u8,
    /// The source line on that bus.
    pub source: u8,
    /// The global system interrupt the line arrives as.
    pub gsi: u32,
    /// [`INTERRUPT_POLARITY_CONFORM`], [`INTERRUPT_POLARITY_ACTIVE_HIGH`] or
    /// [`INTERRUPT_POLARITY_ACTIVE_LOW`].
    pub polarity: u8,
    /// [`INTERRUPT_TRIGGER_CONFORM`], [`INTERRUPT_TRIGGER_EDGE`] or
    /// [`INTERRUPT_TRIGGER_LEVEL`].
    pub trigger: u8,
}

/// An interrupt's polarity, as an override states it.
pub const INTERRUPT_POLARITY_CONFORM: u8 = 0;
pub const INTERRUPT_POLARITY_ACTIVE_HIGH: u8 = 1;
pub const INTERRUPT_POLARITY_ACTIVE_LOW: u8 = 3;
/// An interrupt's trigger, as an override states it.
pub const INTERRUPT_TRIGGER_CONFORM: u8 = 0;
pub const INTERRUPT_TRIGGER_EDGE: u8 = 1;
pub const INTERRUPT_TRIGGER_LEVEL: u8 = 3;

/// How many inputs one I/O APIC has. Every controller the specification
/// describes carries 24 redirections, so a global interrupt's controller is
/// the one whose `gsi_base` window it falls in.
pub const ENTRIES_PER_IOAPIC: u32 = 24;

/// Where one ISA line arrives, and how: the route a wired interrupt's
/// redirection entry is written from.
///
/// The three fields are exactly what an I/O APIC entry needs beyond the
/// vector: which global interrupt the line is, and the two bits the entry
/// carries for polarity and trigger. A line the table named no override for
/// is the identity route at the ISA's own convention - active-high edge -
/// which is why most of the bus needs no override at all and why "conform"
/// resolves differently here than on a PCI line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IsaRoute {
    pub gsi: u32,
    /// Whether the line is level-triggered rather than edge.
    pub level: bool,
    /// Whether the line is active-low rather than active-high.
    pub active_low: bool,
}

impl Madt {
    /// The override for ISA line `irq`, if the table wrote one.
    pub fn isa_override(&self, irq: u8) -> Option<&MadtOverride> {
        self.overrides
            .iter()
            .find(|o| o.bus == 0 && o.source == irq)
    }

    /// Where ISA line `irq` arrives, and how. An unnamed line is the identity
    /// route at the ISA's convention ([`IsaRoute`] says which), so this never
    /// refuses: a bus with sixteen lines always has sixteen answers.
    pub fn isa_route(&self, irq: u8) -> IsaRoute {
        match self.isa_override(irq) {
            Some(o) => IsaRoute {
                gsi: o.gsi,
                level: o.trigger == INTERRUPT_TRIGGER_LEVEL,
                active_low: o.polarity == INTERRUPT_POLARITY_ACTIVE_LOW,
            },
            None => IsaRoute {
                gsi: irq as u32,
                level: false,
                active_low: false,
            },
        }
    }

    /// The controller whose inputs cover `gsi` - the one whose redirection
    /// entry for it must be written. `None` when no controller carries the
    /// number, which is a machine whose table undersells its own bus.
    pub fn ioapic_for(&self, gsi: u32) -> Option<&MadtIoapic> {
        self.ioapics
            .iter()
            .find(|io| gsi >= io.gsi_base && gsi < io.gsi_base + ENTRIES_PER_IOAPIC)
    }
}

/// A global interrupt wired to NMI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MadtNmiSource {
    /// Polarity/trigger flags in the same encoding as an override's.
    pub flags: u16,
    pub gsi: u32,
}

/// A local APIC's LINT line wired to NMI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MadtLapicNmi {
    pub processor_uid: u8,
    pub flags: u16,
    /// Which LINT input (`0` or `1`).
    pub lint: u8,
}

/// One GIC CPU interface, from a type-11 entry: the aarch64 ACPI machine's
/// answer to a LAPIC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gicc {
    pub cpu_interface_number: u32,
    pub processor_uid: u32,
    pub flags: u32,
    /// The maintenance interrupt's GSIV.
    pub performance_gsiv: u32,
    /// The CPU interface's MMIO base (the GICC page).
    pub base: u64,
    /// The redistributor's MMIO base - where a GICv3's per-core pages are.
    pub gicr_base: u64,
    /// The core's Multiprocessor Affinity Register value.
    pub mpidr: u64,
    /// The virtual interface bases, which only a full-length (ACPI 6.x)
    /// entry carries.
    pub virtual_base: Option<u64>,
    pub virtual_gicr_base: Option<u64>,
}

/// One GIC distributor, from a type-12 entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gicd {
    pub id: u32,
    pub base: u64,
}

/// One GICv2m MSI frame, from a type-13 entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gicv2mFrame {
    pub id: u32,
    pub base: u64,
    /// The SPI range the frame hands out.
    pub spi_base: u32,
    pub spi_count: u32,
}

/// The interrupt controllers, as the MADT describes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Madt {
    /// The LAPIC base the header names - overridden by a type-5 entry when
    /// the machine puts the LAPIC somewhere the 32-bit word cannot spell.
    pub local_interrupt_address: u64,
    pub flags: u32,
    pub lapics: Vec<MadtLapic>,
    pub ioapics: Vec<MadtIoapic>,
    pub overrides: Vec<MadtOverride>,
    pub nmi_sources: Vec<MadtNmiSource>,
    pub lapic_nmis: Vec<MadtLapicNmi>,
    pub giccs: Vec<Gicc>,
    pub gicds: Vec<Gicd>,
    pub gicv2m: Vec<Gicv2mFrame>,
}

/// Read the interrupt controllers out of a MADT.
///
/// The entry walk strides by each entry's own length byte, so an entry type
/// this crate does not know is skipped without misreading the walk - the
/// table's growth forward is part of its format. An entry that overruns the
/// table ends the walk, keeping what was already read: a truncated tail is a
/// fact about the table, not a licence to read past its buffer.
pub fn parse_madt(bytes: &[u8]) -> Option<Madt> {
    let header = parse_header(bytes)?;
    if header.signature != *MADT_SIGNATURE {
        return None;
    }
    let end = header.length as usize;
    let mut madt = Madt {
        local_interrupt_address: rd32(bytes, 36)? as u64,
        flags: rd32(bytes, 40)?,
        lapics: Vec::new(),
        ioapics: Vec::new(),
        overrides: Vec::new(),
        nmi_sources: Vec::new(),
        lapic_nmis: Vec::new(),
        giccs: Vec::new(),
        gicds: Vec::new(),
        gicv2m: Vec::new(),
    };
    let e16 = |e: &[u8], at: usize| u16::from_le_bytes(e[at..at + 2].try_into().expect("2 bytes"));
    let e32 = |e: &[u8], at: usize| u32::from_le_bytes(e[at..at + 4].try_into().expect("4 bytes"));
    let e64 = |e: &[u8], at: usize| u64::from_le_bytes(e[at..at + 8].try_into().expect("8 bytes"));

    let mut at = 44usize;
    while at + 2 <= end {
        let kind = bytes[at];
        let entry_len = bytes[at + 1] as usize;
        // Shorter than its own header, or running past the table: the walk
        // stops here, and what was read before it stands.
        if entry_len < 2 || at + entry_len > end {
            break;
        }
        let e = &bytes[at..at + entry_len];
        match kind {
            0 if entry_len >= 8 => madt.lapics.push(MadtLapic {
                processor_uid: e[2] as u32,
                apic_id: e[3] as u32,
                flags: e32(e, 4),
                x2apic: false,
            }),
            1 if entry_len >= 12 => madt.ioapics.push(MadtIoapic {
                id: e[2],
                address: e32(e, 4) as u64,
                gsi_base: e32(e, 8),
            }),
            2 if entry_len >= 10 => {
                let flags = e16(e, 8);
                madt.overrides.push(MadtOverride {
                    bus: e[2],
                    source: e[3],
                    gsi: e32(e, 4),
                    polarity: (flags & 0b11) as u8,
                    trigger: ((flags >> 2) & 0b11) as u8,
                });
            }
            3 if entry_len >= 8 => madt.nmi_sources.push(MadtNmiSource {
                flags: e16(e, 2),
                gsi: e32(e, 4),
            }),
            4 if entry_len >= 8 => madt.lapic_nmis.push(MadtLapicNmi {
                processor_uid: e[2],
                flags: e16(e, 3),
                lint: e[5],
            }),
            5 if entry_len >= 12 => madt.local_interrupt_address = e64(e, 4),
            9 if entry_len >= 16 => madt.lapics.push(MadtLapic {
                processor_uid: e32(e, 12),
                apic_id: e32(e, 4),
                flags: e32(e, 8),
                x2apic: true,
            }),
            11 if entry_len >= 60 => {
                let virtual_bases = || {
                    (
                        if entry_len >= 76 {
                            Some(e64(e, 60))
                        } else {
                            None
                        },
                        if entry_len >= 76 {
                            Some(e64(e, 68))
                        } else {
                            None
                        },
                    )
                };
                let (virtual_base, virtual_gicr_base) = virtual_bases();
                madt.giccs.push(Gicc {
                    cpu_interface_number: e32(e, 4),
                    processor_uid: e32(e, 8),
                    flags: e32(e, 12),
                    performance_gsiv: e32(e, 20),
                    base: e64(e, 32),
                    gicr_base: e64(e, 40),
                    mpidr: e64(e, 48),
                    virtual_base,
                    virtual_gicr_base,
                });
            }
            12 if entry_len >= 24 => madt.gicds.push(Gicd {
                id: e32(e, 4),
                base: e64(e, 8),
            }),
            13 if entry_len >= 24 => madt.gicv2m.push(Gicv2mFrame {
                id: e32(e, 4),
                base: e64(e, 8),
                spi_base: e32(e, 16),
                spi_count: e32(e, 20),
            }),
            _ => {}
        }
        at += entry_len;
    }
    Some(madt)
}

// ---------------------------------------------------------------------------
// HPET - the event timer
// ---------------------------------------------------------------------------

/// The High Precision Event Timer's table signature.
pub const HPET_SIGNATURE: &[u8; 4] = b"HPET";

/// One HPET block: where it is, and what the block-ID word said about it.
///
/// The counter's own period is *not* here - the table names only where the
/// register file starts, and the capability register's top half states the
/// period in femtoseconds. A reader that wanted the frequency from this table
/// would be reading a number the table does not carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hpet {
    /// The register file's base.
    pub base: Gas,
    /// The block's sequence number, for machines with more than one.
    pub number: u8,
    /// The minimum number of ticks without the main counter rolling over.
    pub min_tick: u16,
    pub revision: u8,
    pub vendor: u16,
    /// Whether the legacy-replacement routes are wired (timer 0 over the PIT,
    /// timer 1 over the RTC's line).
    pub legacy_replacement: bool,
    /// Whether the main counter is 64-bit rather than 32.
    pub counter_64bit: bool,
}

/// Read one HPET block out of its table.
pub fn parse_hpet(bytes: &[u8]) -> Option<Hpet> {
    let header = parse_header(bytes)?;
    if header.signature != *HPET_SIGNATURE {
        return None;
    }
    // The block-ID word is the HPET capability register's low half: revision,
    // timer count, the 64-bit bit, the legacy bit, the vendor.
    let id = rd32(bytes, 36)?;
    Some(Hpet {
        revision: (id & 0xFF) as u8,
        vendor: ((id >> 16) & 0xFFFF) as u16,
        legacy_replacement: id & (1 << 15) != 0,
        counter_64bit: id & (1 << 13) != 0,
        base: read_gas(bytes, 40)?,
        number: *bytes.get(52)?,
        min_tick: rd16(bytes, 53)?,
    })
}

// ---------------------------------------------------------------------------
// SPCR - the firmware's console port
// ---------------------------------------------------------------------------

/// The Serial Port Console Redirection Table's signature.
pub const SPCR_SIGNATURE: &[u8; 4] = b"SPCR";

/// Interface type `0x00`: a full 16550 behind the port pair.
pub const SPCR_INTERFACE_16550: u8 = 0x00;
/// Interface type `0x01`: a 16550 subset.
pub const SPCR_INTERFACE_16550_SUBSET: u8 = 0x01;
/// Interface type `0x02`: 16550-compatible with its own clocking.
pub const SPCR_INTERFACE_16550_COMPAT: u8 = 0x02;
/// Interface type `0x14`: an ARM PL011.
pub const SPCR_INTERFACE_PL011: u8 = 0x14;

/// The serial port the firmware used as its console.
///
/// This is the answer to "which UART is the machine's" that a COM1 constant
/// cannot be: a machine whose console is a second port, or an MMIO PL011
/// somewhere no `0x0900_0000` constant points, says so here - and a firmware
/// that never used a serial console may publish the table with the port it
/// would have used, which is still the best default there is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spcr {
    /// The interface type; [`SPCR_INTERFACE_16550`] and friends, or a vendor
    /// type past `0x10` for the memory-mapped machines.
    pub interface_type: u8,
    /// The port itself.
    pub base: Gas,
    /// The baud selector as the table carries it (`0` = vendor-defined).
    pub baud_selector: u8,
    pub parity: u8,
    pub stop_bits: u8,
    /// Flow-control requirements (bit 0 = DCD, bit 1 = RTS/CTS).
    pub flow_control: u8,
    /// The terminal type the firmware emulated.
    pub terminal_type: u8,
    /// The PCI device the port sits on, when it is a PCI device.
    pub pci_device_id: u16,
    pub pci_vendor_id: u16,
    pub pci_bus: u8,
    pub pci_device: u8,
    pub pci_function: u8,
    pub pci_flags: u32,
    pub pci_segment: u16,
    /// The UART's clock in Hz, which only revisions 2 and up carry: a
    /// revision-1 table's bytes there are reserved, and reading them as a
    /// rate would answer a zero nobody stated. `None` also for a zero, which
    /// is how a newer table says "not stated" - and a reader that then
    /// assumed 24 MHz would be assuming what a PC's 1.8432 MHz disproves.
    pub clock_hz: Option<u32>,
}

impl Spcr {
    /// Whether the port is memory-mapped rather than behind the port pair:
    /// every vendor interface type from `0x10` up is an MMIO machine.
    pub fn mmio(&self) -> bool {
        self.interface_type >= 0x10
    }

    /// The baud the firmware configured, in bits per second. `None` for the
    /// vendor-defined selector, whose number is a promise to the vendor, not
    /// a rate.
    pub fn baud(&self) -> Option<u32> {
        match self.baud_selector {
            1 => Some(9600),
            2 => Some(19200),
            3 => Some(37400),
            4 => Some(57600),
            5 => Some(115200),
            // The newer selectors all say the same thing: a 1.5 Mbaud port.
            6..=9 => Some(1_500_000),
            _ => None,
        }
    }
}

/// Read the console port out of an SPCR.
pub fn parse_spcr(bytes: &[u8]) -> Option<Spcr> {
    let header = parse_header(bytes)?;
    if header.signature != *SPCR_SIGNATURE {
        return None;
    }
    // The PCI fields run to `pci_segment` at 71; a table too short for them is
    // not an SPCR this crate can describe. The clock field past that is the
    // newer revisions' addition and stays optional.
    if header.length < 71 {
        return None;
    }
    Some(Spcr {
        interface_type: bytes[36],
        base: read_gas(bytes, 40)?,
        baud_selector: bytes[52],
        parity: bytes[53],
        stop_bits: bytes[54],
        flow_control: bytes[55],
        terminal_type: bytes[56],
        pci_device_id: rd16(bytes, 58)?,
        pci_vendor_id: rd16(bytes, 60)?,
        pci_bus: bytes[62],
        pci_device: bytes[63],
        pci_function: bytes[64],
        pci_flags: rd32(bytes, 65)?,
        pci_segment: rd16(bytes, 69)?,
        clock_hz: match header.revision {
            0 | 1 => None,
            _ => rd32(bytes, 71).filter(|hz| *hz != 0),
        },
    })
}

// ---------------------------------------------------------------------------
// DSDT - the S5 sleep types
// ---------------------------------------------------------------------------

/// The Differentiated System Description Table's signature.
pub const DSDT_SIGNATURE: &[u8; 4] = b"DSDT";

/// The AML package opcode, which a `\Package` object starts with.
pub const AML_PACKAGE_OP: u8 = 0x12;
/// The AML integer prefixes.
pub const AML_ZERO_OP: u8 = 0x00;
pub const AML_ONE_OP: u8 = 0x01;
pub const AML_ONES_OP: u8 = 0xFF;
pub const AML_BYTE_PREFIX: u8 = 0x0A;
pub const AML_WORD_PREFIX: u8 = 0x0B;
pub const AML_DWORD_PREFIX: u8 = 0x0C;

/// The name segment a `\Package` that answers S5 is called by.
const S5_NAMESEG: &[u8; 4] = b"_S5_";

/// The sleep types an S5 needs, read out of the DSDT's `\Package`.
///
/// `slp_typ_a` is the value a machine writes into PM1a control's SLP_TYP
/// field (alongside SLP_EN) to reach S5; `slp_typ_b` is the second element,
/// for a machine with a PM1b. Reading them is a *scan*, not a parse: the DSDT
/// is AML, and an interpreter for AML is a whole subsystem. What stands
/// instead is the shape the specification guarantees - the package is named
/// `_S5_` and its first two elements are the sleep types - plus the PackageOp
/// check that keeps a `_S5_` inside a string literal from being mistaken for
/// the package. A machine where the scan finds nothing is a machine whose S5
/// is not describable this way, and the caller sees `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct S5Sleep {
    pub slp_typ_a: u8,
    pub slp_typ_b: Option<u8>,
}

/// Scan a DSDT's AML for the `\Package` named `_S5_`.
pub fn scan_s5(aml: &[u8]) -> Option<S5Sleep> {
    for at in 0..aml.len().saturating_sub(4) {
        if aml[at..at + 4] != *S5_NAMESEG || aml[at + 4] != AML_PACKAGE_OP {
            continue;
        }
        if let Some(s5) = s5_package(aml, at) {
            return Some(s5);
        }
    }
    None
}

/// One integer AML element at `at`, with the bytes it consumed.
fn aml_integer(body: &[u8], at: usize) -> Option<(u64, usize)> {
    match *body.get(at)? {
        AML_ZERO_OP => Some((0, 1)),
        AML_ONE_OP => Some((1, 1)),
        AML_ONES_OP => Some((u64::MAX, 1)),
        AML_BYTE_PREFIX => Some((*body.get(at + 1)? as u64, 2)),
        AML_WORD_PREFIX => Some((rd16(body, at + 1)? as u64, 3)),
        AML_DWORD_PREFIX => Some((rd32(body, at + 1)? as u64, 5)),
        _ => None,
    }
}

/// Read the `_S5_` package that begins at `at` (the name segment's first byte).
fn s5_package(aml: &[u8], at: usize) -> Option<S5Sleep> {
    // The package length follows the opcode: bits 6-7 of its first byte count
    // the extra length bytes, which carry the value big-endian. The encoding
    // is why a one-byte length covers 0..=63 and nothing more.
    let first = *aml.get(at + 5)?;
    let extra = (first >> 6) as usize;
    let pkg_len = match extra {
        0 => (first & 0x3F) as usize,
        1 => ((first & 0x0F) as usize) << 8 | (*aml.get(at + 6)? as usize),
        2 => {
            ((first & 0x0F) as usize) << 16
                | ((*aml.get(at + 6)? as usize) << 8)
                | (*aml.get(at + 7)? as usize)
        }
        _ => {
            ((first & 0x0F) as usize) << 24
                | ((*aml.get(at + 6)? as usize) << 16)
                | ((*aml.get(at + 7)? as usize) << 8)
                | (*aml.get(at + 8)? as usize)
        }
    };
    // The elements begin past the length bytes and the one NumElements byte,
    // and end where the package said it ends - clamped to the buffer, because
    // a length that overruns it is a lie about a buffer that is still this
    // size.
    let start = at + 6 + extra + 1;
    let end = (at + 5 + pkg_len).min(aml.len()).max(start);
    let body = aml.get(start..end)?;
    let (a, consumed) = aml_integer(body, 0)?;
    let b = aml_integer(body, consumed).map(|(v, _)| v as u8);
    Some(S5Sleep {
        slp_typ_a: a as u8,
        slp_typ_b: b,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// Build a table whose checksum holds, so a test can vary one thing at a
    /// time from a table the crate accepts.
    fn table(signature: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let len = SDT_HEADER_LEN + body.len();
        let mut out = vec![0u8; len];
        out[0..4].copy_from_slice(signature);
        out[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        out[8] = 1;
        out[10..16].copy_from_slice(b"MPOSTS");
        out[36..].copy_from_slice(body);
        let sum = out.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        out[9] = 0u8.wrapping_sub(sum);
        out
    }

    /// An MCFG body: the eight reserved bytes the table keeps after its header,
    /// then one entry per window. The reserved word is written as itself rather
    /// than assumed away - a parser that skipped it by *not* accounting for it
    /// was this test's first version, and both agreed with each other and with no
    /// machine (`MCFG_RESERVED_LEN` says what that produced).
    fn mcfg_body(entries: &[[u8; 16]]) -> Vec<u8> {
        let mut body = vec![0u8; MCFG_RESERVED_LEN];
        for entry in entries {
            body.extend_from_slice(entry);
        }
        body
    }

    fn mcfg_entry(base: u64, segment: u16, start: u8, end: u8) -> [u8; 16] {
        let mut entry = [0u8; 16];
        entry[0..8].copy_from_slice(&base.to_le_bytes());
        entry[8..10].copy_from_slice(&segment.to_le_bytes());
        entry[10] = start;
        entry[11] = end;
        entry
    }

    fn rsdp_v2(rsdt: u32, xsdt: u64) -> Vec<u8> {
        let mut out = vec![0u8; RSDP_V2_LEN];
        out[0..8].copy_from_slice(RSDP_SIGNATURE);
        out[15] = 2;
        out[16..20].copy_from_slice(&rsdt.to_le_bytes());
        out[20..24].copy_from_slice(&(RSDP_V2_LEN as u32).to_le_bytes());
        out[24..32].copy_from_slice(&xsdt.to_le_bytes());
        let sum = out[..RSDP_V1_LEN]
            .iter()
            .fold(0u8, |a, b| a.wrapping_add(*b));
        out[8] = 0u8.wrapping_sub(sum);
        let sum = out.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        out[32] = 0u8.wrapping_sub(sum);
        out
    }

    #[test]
    fn a_root_pointer_is_read_where_acpi_puts_it() {
        let bytes = rsdp_v2(0x1234_5678, 0x1_0000_0000_2000);
        let rsdp = parse_rsdp(&bytes).expect("a well-formed root pointer");
        assert_eq!(rsdp.revision, 2);
        assert_eq!(rsdp.rsdt, 0x1234_5678);
        assert_eq!(rsdp.xsdt, 0x1_0000_0000_2000);
        assert!(rsdp.has_xsdt(), "a revision-2 pointer names an XSDT");
    }

    #[test]
    fn a_root_pointer_whose_checksum_does_not_hold_is_refused() {
        let mut bytes = rsdp_v2(0x1000, 0x2000);
        bytes[20] ^= 0x01;
        assert_eq!(parse_rsdp(&bytes), None);
    }

    #[test]
    fn a_revision_one_pointer_has_no_xsdt_to_walk() {
        let mut bytes = vec![0u8; RSDP_V1_LEN];
        bytes[0..8].copy_from_slice(RSDP_SIGNATURE);
        bytes[15] = 0;
        bytes[16..20].copy_from_slice(&0x4000u32.to_le_bytes());
        let sum = bytes.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        bytes[8] = 0u8.wrapping_sub(sum);
        let rsdp = parse_rsdp(&bytes).expect("a 1.0 root pointer");
        assert_eq!(rsdp.rsdt, 0x4000);
        assert!(!rsdp.has_xsdt());
    }

    #[test]
    fn a_table_shorter_than_its_header_is_not_a_table() {
        assert!(parse_header(&[0u8; 12]).is_none());
    }

    #[test]
    fn the_declared_length_is_read_before_there_are_bytes_to_validate() {
        let bytes = table(MCFG_SIGNATURE, &[0u8; 16]);
        // The first 36 bytes are enough for the length and not enough for the
        // checksum over the whole table - which is exactly the staged read a
        // caller does, and why this door does not validate.
        assert_eq!(
            declared_length(&bytes[..SDT_HEADER_LEN]),
            Some(bytes.len() as u32)
        );
        assert!(parse_header(&bytes[..SDT_HEADER_LEN]).is_none());
        assert_eq!(declared_length(&[0u8; 8]), None);
    }

    #[test]
    fn a_table_whose_length_overruns_its_buffer_is_refused() {
        // A header that claims a kilobyte while only forty bytes arrived: the
        // length is what every later reader strides by, so it cannot be
        // clamped into meaning.
        let mut bytes = table(b"MCFG", &[0u8; 4]);
        bytes[4..8].copy_from_slice(&1024u32.to_le_bytes());
        assert!(parse_header(&bytes).is_none());
        assert!(parse_mcfg(&bytes).is_empty());
    }

    #[test]
    fn the_windows_an_mcfg_names_are_read_after_the_reserved_word() {
        let body = mcfg_body(&[
            mcfg_entry(0xb000_0000, 0, 0, 255),
            mcfg_entry(0xc000_0000, 1, 0, 15),
        ]);
        let bytes = table(MCFG_SIGNATURE, &body);
        let ranges = parse_mcfg(&bytes);
        assert_eq!(ranges.len(), 2);
        assert_eq!(
            ranges[0],
            EcamRange {
                base: 0xb000_0000,
                segment: 0,
                start_bus: 0,
                end_bus: 255
            }
        );
        assert_eq!(ranges[1].segment, 1);
        assert_eq!(ranges[1].end_bus, 15);
    }

    #[test]
    fn an_mcfg_with_no_room_for_an_entry_names_no_window() {
        // The reserved word alone: a well-formed table that describes nothing.
        let bytes = table(MCFG_SIGNATURE, &[0u8; MCFG_RESERVED_LEN]);
        assert!(parse_mcfg(&bytes).is_empty());
    }

    #[test]
    fn another_tables_signature_is_not_read_as_mcfg() {
        let bytes = table(b"APIC", &mcfg_entry(0xb000_0000, 0, 0, 0xff));
        assert!(parse_mcfg(&bytes).is_empty());
    }

    /// The shape the first version of this parser got wrong, kept as a test
    /// because the wrong answer looked like a machine: reading the reserved word
    /// as an entry turns a window at `0xe000_0000` covering buses 0..=255 into
    /// "base 0, buses 0..=224".
    #[test]
    fn the_reserved_word_is_not_read_as_an_entry() {
        let bytes = table(
            MCFG_SIGNATURE,
            &mcfg_body(&[mcfg_entry(0xe000_0000, 0, 0, 255)]),
        );
        let ranges = parse_mcfg(&bytes);
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].base, 0xe000_0000);
        assert_eq!(ranges[0].end_bus, 255);
        assert_eq!(ranges[0].start_bus, 0);
    }

    #[test]
    fn a_window_spans_one_mebibyte_a_bus_and_one_page_a_function() {
        let range = EcamRange {
            base: 0xb000_0000,
            segment: 0,
            start_bus: 0,
            end_bus: 255,
        };
        assert_eq!(range.len(), 256 * ECAM_BUS_BYTES);
        assert_eq!(range.offset(0, 0, 0), Some(0));
        assert_eq!(range.offset(0, 1, 0), Some(0x8000));
        assert_eq!(range.offset(1, 0, 0), Some(ECAM_BUS_BYTES));
        assert_eq!(
            range.offset(2, 3, 4),
            Some(2 * ECAM_BUS_BYTES + 3 * 0x8000 + 4 * 0x1000)
        );
        // A bus the window does not cover has no offset inside it, and neither
        // does a device or function number the layout cannot spell.
        assert_eq!(range.offset(255, 31, 7).map(|_| ()), Some(()));
        assert_eq!(range.offset(0, 32, 0), None);
        assert_eq!(range.offset(0, 0, 8), None);
        let narrow = EcamRange {
            base: 0,
            segment: 0,
            start_bus: 4,
            end_bus: 7,
        };
        assert_eq!(narrow.offset(3, 0, 0), None, "below the window");
        assert_eq!(narrow.offset(8, 0, 0), None, "above the window");
        assert_eq!(narrow.offset(4, 0, 0), Some(0));
    }

    /// The within-bus spelling and the whole-window one are one layout, which is
    /// the whole reason `function_offset` exists: a kernel that maps one bus at a
    /// time computes `slice + function_offset(dev, func) + register` where a
    /// reader that mapped the whole window computes `range.offset(bus, dev, func)
    /// + register`, and the two must be the same address.
    #[test]
    fn a_bus_slice_and_a_whole_window_are_the_same_layout() {
        assert_eq!(function_offset(0, 0), Some(0));
        assert_eq!(function_offset(1, 0), Some(0x8000), "a device is 32 KiB");
        assert_eq!(function_offset(0, 1), Some(0x1000), "a function is 4 KiB");
        assert_eq!(function_offset(3, 4), Some(3 * 0x8000 + 4 * 0x1000));
        assert_eq!(function_offset(32, 0), None, "no such device");
        assert_eq!(function_offset(0, 8), None, "no such function");
        // A window that does not start at bus zero is where the two spellings
        // would drift if the bus term were written down in two places.
        let range = EcamRange {
            base: 0xb000_0000,
            segment: 0,
            start_bus: 3,
            end_bus: 5,
        };
        for bus in range.start_bus..=range.end_bus {
            assert_eq!(
                range.offset(bus, 31, 7),
                Some(
                    (bus - range.start_bus) as u64 * ECAM_BUS_BYTES
                        + function_offset(31, 7).expect("the last function")
                )
            );
        }
    }

    #[test]
    fn an_empty_window_is_not_one_to_map() {
        let range = EcamRange {
            base: 0,
            segment: 0,
            start_bus: 8,
            end_bus: 3,
        };
        assert!(range.is_empty());
        assert_eq!(range.offset(4, 0, 0), None);
    }

    #[test]
    fn a_root_table_names_eight_byte_addresses_when_it_is_an_xsdt() {
        let mut body = vec![0u8; 24];
        body[0..8].copy_from_slice(&0x1000u64.to_le_bytes());
        body[8..16].copy_from_slice(&0x1_0000_0000_0000u64.to_le_bytes());
        body[16..24].copy_from_slice(&0x3000u64.to_le_bytes());
        assert_eq!(
            table_entries(&body, true),
            vec![0x1000, 0x1_0000_0000_0000, 0x3000]
        );
        // The 32-bit root is the same body read four bytes at a time, which is
        // why the width is a parameter and not a second function - and why the
        // width *matters*: the address above 4 GiB is not representable there,
        // and a reader that walked an XSDT as an RSDT would split one address
        // into two entries and see a table nobody named (`0x1_0000` is the top
        // half of the wide address, not a table).
        assert_eq!(
            table_entries(&body, false),
            vec![0x1000, 0, 0, 0x1_0000, 0x3000, 0]
        );
    }

    #[test]
    fn a_trailing_partial_entry_is_not_read_past_the_end() {
        let body = vec![0u8; 10];
        assert_eq!(table_entries(&body, true).len(), 1);
        assert_eq!(table_entries(&body, false).len(), 2);
    }

    // ------------------------------------------------------------------
    // FADT, MADT, HPET, SPCR and the S5 scan: a table the fixture can place
    // fields into at absolute offsets, sealed with a checksum that holds.
    // ------------------------------------------------------------------

    /// An empty table of `size` bytes with the header's own fields filled, so
    /// a test can write table-defined fields at their absolute offsets and
    /// then seal it.
    fn raw_table(signature: &[u8; 4], revision: u8, size: usize) -> Vec<u8> {
        let mut out = vec![0u8; size];
        out[0..4].copy_from_slice(signature);
        out[4..8].copy_from_slice(&(size as u32).to_le_bytes());
        out[8] = revision;
        out[10..16].copy_from_slice(b"MPOSTS");
        out
    }

    /// Seal a table: the checksum byte that makes the whole sum wrap to zero.
    fn sealed(mut table: Vec<u8>) -> Vec<u8> {
        let sum = table.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        table[9] = 0u8.wrapping_sub(sum);
        table
    }

    fn put8(table: &mut [u8], at: usize, value: u8) {
        table[at] = value;
    }

    fn put16(table: &mut [u8], at: usize, value: u16) {
        table[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put32(table: &mut [u8], at: usize, value: u32) {
        table[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put64(table: &mut [u8], at: usize, value: u64) {
        table[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    /// One GAS written at `at`: space, width, offset, size, address.
    fn put_gas(table: &mut [u8], at: usize, space: u8, width: u8, size: u8, address: u64) {
        table[at] = space;
        table[at + 1] = width;
        table[at + 2] = 0;
        table[at + 3] = size;
        table[at + 4..at + 12].copy_from_slice(&address.to_le_bytes());
    }

    /// A modern x86_64 FADT: revision 5, full 276-byte layout, the X_ fields
    /// naming the classic PIIX-style blocks in I/O space, a reset register at
    /// 0xcf9, a century register at 0x32.
    fn fadt_v5() -> Vec<u8> {
        let mut t = raw_table(FADT_SIGNATURE, 5, 276);
        put32(&mut t, 36, 0x1111_0000); // FIRMWARE_CTRL
        put32(&mut t, 40, 0x2222_0000); // DSDT, 32-bit spelling
        put8(&mut t, 45, 1); // preferred profile: desktop
        put16(&mut t, 46, 9); // SCI_INT
        put32(&mut t, 48, 0x0090); // SMI_CMD
        put8(&mut t, 52, 0x01); // ACPI_ENABLE
        put8(&mut t, 53, 0x00); // ACPI_DISABLE
        put32(&mut t, 56, 0x0600); // PM1a_EVT
        put32(&mut t, 60, 0); // PM1b_EVT
        put32(&mut t, 64, 0x0604); // PM1a_CNT
        put32(&mut t, 68, 0); // PM1b_CNT
        put32(&mut t, 76, 0x0608); // PM_TMR
        put32(&mut t, 80, 0x0678); // GPE0
        put8(&mut t, 88, 4); // PM1_EVT_LEN
        put8(&mut t, 89, 2); // PM1_CNT_LEN
        put8(&mut t, 91, 4); // PM_TMR_LEN
        put8(&mut t, 92, 8); // GPE0_LEN
        put8(&mut t, 106, 0x32); // CENTURY
        put32(&mut t, 112, 0x485); // FLAGS
        put_gas(&mut t, 116, GAS_SYSTEM_IO, 8, 0, 0xcf9); // RESET_REG
        put8(&mut t, 128, 0x06); // RESET_VALUE
        put64(&mut t, 140, 0x1111_0000); // X_FIRMWARE_CTRL, same as the 32-bit word
        put64(&mut t, 148, 0x2222_0000); // X_DSDT, same as the 32-bit word
        put_gas(&mut t, 156, GAS_SYSTEM_IO, 32, 2, 0x0600); // X_PM1a_EVT
        put_gas(&mut t, 180, GAS_SYSTEM_IO, 16, 2, 0x0604); // X_PM1a_CNT
        put_gas(&mut t, 216, GAS_SYSTEM_IO, 32, 2, 0x0608); // X_PM_TMR
        put_gas(&mut t, 228, GAS_SYSTEM_IO, 64, 2, 0x0678); // X_GPE0
        sealed(t)
    }

    #[test]
    fn a_fadt_names_its_fixed_registers_where_the_x_fields_point() {
        let fadt = parse_fadt(&fadt_v5()).expect("a well-formed FADT");
        assert_eq!(fadt.sci_int, 9);
        assert_eq!(fadt.smi_cmd, 0x0090);
        assert_eq!(fadt.acpi_enable, 0x01);
        let pm1a = fadt.pm1a_event.expect("the PM1a event block");
        assert_eq!(pm1a.address, 0x0600);
        assert!(pm1a.is_io(), "the PC's blocks are port-I/O");
        assert_eq!(pm1a.bit_width, 32);
        assert_eq!(fadt.pm1a_control.as_ref().map(|g| g.address), Some(0x0604));
        assert_eq!(fadt.pm_timer.as_ref().map(|g| g.address), Some(0x0608));
        assert_eq!(fadt.gpe0_block.as_ref().map(|g| g.address), Some(0x0678));
        assert_eq!(fadt.pm1_event_len, 4);
        assert_eq!(fadt.century, 0x32, "the table, not a constant, names it");
        assert_eq!(fadt.flags, 0x485);
        assert!(!fadt.hw_reduced());
    }

    #[test]
    fn a_fadt_prefers_the_x_address_and_the_reset_register_is_optional() {
        let fadt = parse_fadt(&fadt_v5()).expect("a well-formed FADT");
        // Both spellings exist and agree, which is what an honest table
        // shows: one table, named twice.
        assert_eq!(fadt.dsdt, 0x2222_0000);
        assert_eq!(fadt.facs, 0x1111_0000);
        // The reset register names 0xcf9 with its value byte.
        let (gas, value) = fadt.reset.expect("the reset register");
        assert_eq!(gas.address, 0xcf9);
        assert_eq!(value, 0x06);
        assert_eq!(fadt.pm1b_event, None, "no PM1b was ever named");
        // Sleep control was left zeroed: absent, not at address zero.
        assert_eq!(fadt.sleep_control, None);
        assert_eq!(fadt.sleep_status, None);
    }

    #[test]
    fn a_revision_one_fadt_has_only_the_pc_spelling() {
        // 128 bytes: the revision-1 layout, which ends after FLAGS and names
        // every block as a bare 32-bit I/O address.
        let mut t = raw_table(FADT_SIGNATURE, 1, 128);
        put32(&mut t, 40, 0x3333_0000); // DSDT
        put16(&mut t, 46, 8);
        put32(&mut t, 56, 0x0600);
        put32(&mut t, 64, 0x0604);
        put32(&mut t, 76, 0x0608);
        put8(&mut t, 88, 4);
        put8(&mut t, 89, 2);
        put8(&mut t, 91, 4);
        let t = sealed(t);
        let fadt = parse_fadt(&t).expect("a revision-1 FADT");
        // The fallback blocks are I/O-space Gases whose widths come from the
        // length bytes - a reader that assumed a width would read the wrong
        // register.
        assert_eq!(
            fadt.pm1a_event.expect("the PM1a event block"),
            Gas {
                address_space: GAS_SYSTEM_IO,
                bit_width: 32,
                bit_offset: 0,
                access_size: 0,
                address: 0x0600
            }
        );
        assert_eq!(fadt.pm1a_control.as_ref().map(|g| g.bit_width), Some(16));
        assert_eq!(fadt.pm_timer.as_ref().map(|g| g.address), Some(0x0608));
        assert_eq!(fadt.pm1b_event, None);
        assert_eq!(fadt.dsdt, 0x3333_0000);
        assert_eq!(fadt.reset, None, "a short table names no reset register");
    }

    #[test]
    fn a_zero_x_address_sends_the_reader_to_the_32_bit_word() {
        // A revision-3 table whose X_PM1a_CNT is present but zeroed: the zero
        // is "fall back", not "the block is at zero".
        let mut t = raw_table(FADT_SIGNATURE, 3, 244);
        put32(&mut t, 56, 0x0600);
        put32(&mut t, 64, 0x0604);
        put32(&mut t, 76, 0x0608);
        put8(&mut t, 88, 4);
        put8(&mut t, 89, 2);
        put8(&mut t, 91, 4);
        put_gas(&mut t, 180, GAS_SYSTEM_IO, 16, 2, 0); // X_PM1a_CNT: no address
        let t = sealed(t);
        let fadt = parse_fadt(&t).expect("a revision-3 FADT");
        assert_eq!(fadt.pm1a_control.as_ref().map(|g| g.address), Some(0x0604));
        assert_eq!(fadt.pm1a_event.as_ref().map(|g| g.address), Some(0x0600));
        assert_eq!(fadt.pm_timer.as_ref().map(|g| g.address), Some(0x0608));
    }

    #[test]
    fn a_junk_x_dsdt_does_not_lead_the_reader_off_the_machine() {
        // The reading that found the rule: a QEMU revision-3 FADT whose
        // X_DSDT was never maintained - a plausible-looking address far above
        // any memory the machine has - beside the honest 32-bit word. The
        // 32-bit one is what the firmware maintained; the disagreement is
        // the tell.
        let mut t = raw_table(FADT_SIGNATURE, 3, 244);
        put32(&mut t, 40, 0x7fe6_7000); // DSDT, the honest spelling
        put64(&mut t, 148, 0x0600_0000_2001); // X_DSDT, junk
        put32(&mut t, 56, 0x0600);
        put32(&mut t, 64, 0x0604);
        put32(&mut t, 76, 0x0608);
        put8(&mut t, 88, 4);
        put8(&mut t, 89, 2);
        put8(&mut t, 91, 4);
        let t = sealed(t);
        let fadt = parse_fadt(&t).expect("a revision-3 FADT");
        assert_eq!(fadt.dsdt, 0x7fe6_7000);
    }

    #[test]
    fn a_junk_x_register_address_sends_the_reader_to_the_32_bit_word() {
        // The register blocks keep the same rule: an X_ GAS naming an
        // address the 32-bit word does not, on a table whose 32-bit word is
        // present, is junk the firmware never maintained.
        let mut t = raw_table(FADT_SIGNATURE, 3, 244);
        put32(&mut t, 56, 0x0600);
        put32(&mut t, 64, 0x0604);
        put32(&mut t, 76, 0x0608);
        put8(&mut t, 88, 4);
        put8(&mut t, 89, 2);
        put8(&mut t, 91, 4);
        put_gas(&mut t, 156, GAS_SYSTEM_IO, 32, 2, 0xf700_0000); // junk X_PM1a_EVT
        let t = sealed(t);
        let fadt = parse_fadt(&t).expect("a revision-3 FADT");
        assert_eq!(fadt.pm1a_event.as_ref().map(|g| g.address), Some(0x0600));
    }

    #[test]
    fn a_reduced_hardware_fadt_maps_its_blocks_in_memory_space() {
        // The aarch64 ACPI shape: HW_REDUCED set, everything SystemMemory.
        let mut t = raw_table(FADT_SIGNATURE, 5, 276);
        put32(&mut t, 112, FADT_HW_REDUCED);
        put_gas(&mut t, 156, GAS_SYSTEM_MEMORY, 32, 0, 0x0000_0000_0900_0000);
        put_gas(&mut t, 180, GAS_SYSTEM_MEMORY, 32, 0, 0x0000_0000_0900_1000);
        put_gas(&mut t, 252, GAS_SYSTEM_MEMORY, 8, 0, 0x0000_0000_0900_2000);
        put_gas(&mut t, 264, GAS_SYSTEM_MEMORY, 8, 0, 0x0000_0000_0900_2100);
        let t = sealed(t);
        let fadt = parse_fadt(&t).expect("a reduced-hardware FADT");
        assert!(fadt.hw_reduced());
        assert!(fadt.pm1a_event.as_ref().is_some_and(|g| g.is_memory()));
        assert!(fadt.pm1a_control.as_ref().is_some_and(|g| g.is_memory()));
        assert_eq!(fadt.pm_timer, None, "no PM timer was named");
        assert_eq!(
            fadt.sleep_control.map(|g| g.address),
            Some(0x0900_2000),
            "the S5 write lives here when there is no SMI port"
        );
        assert_eq!(fadt.sleep_status.map(|g| g.address), Some(0x0900_2100));
    }

    #[test]
    fn a_table_that_is_not_a_fadt_is_refused() {
        assert_eq!(parse_fadt(&table(MCFG_SIGNATURE, &[0u8; 120])), None);
    }

    /// An MADT body: the 8-byte header (LAPIC address + flags), then entries.
    fn madt_entry(kind: u8, len: usize, fill: impl FnOnce(&mut [u8])) -> Vec<u8> {
        let mut e = vec![0u8; len];
        e[0] = kind;
        e[1] = len as u8;
        fill(&mut e);
        e
    }

    fn madt(lapic_address: u32, flags: u32, entries: &[Vec<u8>]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&lapic_address.to_le_bytes());
        body.extend_from_slice(&flags.to_le_bytes());
        for e in entries {
            body.extend_from_slice(e);
        }
        table(MADT_SIGNATURE, &body)
    }

    #[test]
    fn a_madt_names_the_ioapics_and_the_timer_override() {
        let lapic = madt_entry(0, 8, |e| {
            e[2] = 0; // processor UID
            e[3] = 0; // APIC ID
            put32(e, 4, MADT_LAPIC_ENABLED);
        });
        let ioapic = madt_entry(1, 12, |e| {
            e[2] = 0; // I/O APIC ID
            put32(e, 4, 0xfec0_0000); // register file
            put32(e, 8, 0); // GSI base
        });
        // The PIT: source 2, arriving as GSI 2, active-high edge - the flags
        // word 0x0005 carries both in its two-bit fields.
        let iso = madt_entry(2, 10, |e| {
            e[2] = 0; // bus: ISA
            e[3] = 2; // source: IRQ2
            put32(e, 4, 2); // GSI 2
            put16(e, 8, 0b0101); // active high (1), edge (1)
        });
        let bytes = madt(0xfee0_0000, MADT_PCAT_COMPAT, &[lapic, ioapic, iso]);
        let m = parse_madt(&bytes).expect("a well-formed MADT");
        assert_eq!(m.local_interrupt_address, 0xfee0_0000);
        assert_eq!(m.flags, MADT_PCAT_COMPAT);
        assert_eq!(m.lapics.len(), 1);
        assert!(m.lapics[0].flags & MADT_LAPIC_ENABLED != 0);
        assert_eq!(m.ioapics.len(), 1);
        assert_eq!(m.ioapics[0].address, 0xfec0_0000);
        assert_eq!(m.ioapics[0].gsi_base, 0);
        // The override is the whole reason the walk exists: without it the
        // timer would be routed to the wrong input.
        assert_eq!(m.overrides.len(), 1);
        assert_eq!(m.overrides[0].source, 2);
        assert_eq!(m.overrides[0].gsi, 2);
        assert_eq!(m.overrides[0].polarity, INTERRUPT_POLARITY_ACTIVE_HIGH);
        assert_eq!(m.overrides[0].trigger, INTERRUPT_TRIGGER_EDGE);
    }

    #[test]
    fn a_madt_walk_skips_unknown_entries_and_strides_by_declared_lengths() {
        let ioapic = madt_entry(1, 12, |e| {
            put32(e, 4, 0xfec0_0000);
            put32(e, 8, 0);
        });
        // An entry type from a future revision, skipped by its own length.
        let future = madt_entry(0x55, 6, |_| {});
        let ioapic2 = madt_entry(1, 12, |e| {
            put32(e, 4, 0xfec0_1000);
            put32(e, 8, 24);
        });
        let bytes = madt(0xfee0_0000, 0, &[ioapic, future, ioapic2]);
        let m = parse_madt(&bytes).expect("a well-formed MADT");
        assert_eq!(m.ioapics.len(), 2);
        assert_eq!(m.ioapics[1].gsi_base, 24);
    }

    #[test]
    fn a_madt_entry_that_overruns_its_table_ends_the_walk() {
        let ioapic = madt_entry(1, 12, |e| {
            put32(e, 4, 0xfec0_0000);
            put32(e, 8, 0);
        });
        // A type-3 entry declaring 20 bytes with only 4 of them present: the
        // walk stops before it and keeps what it read.
        let mut body = Vec::new();
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&ioapic);
        body.push(3); // kind: NMI source
        body.push(20); // declaring far more than remains
        body.extend_from_slice(&[0, 0, 0, 0]);
        let bytes = table(MADT_SIGNATURE, &body);
        let m = parse_madt(&bytes).expect("the header is sound");
        assert_eq!(m.ioapics.len(), 1, "what came before the truncation stands");
        assert!(m.nmi_sources.is_empty(), "the truncated entry is not read");
    }

    #[test]
    fn a_madt_override_with_no_flags_says_as_the_source_does() {
        let iso = madt_entry(2, 10, |e| {
            e[3] = 2;
            put32(e, 4, 2);
            // flags 0: conform - the reader carries 0 through rather than
            // guessing edge-level here.
        });
        let bytes = madt(0xfee0_0000, 0, &[iso]);
        let m = parse_madt(&bytes).expect("a well-formed MADT");
        assert_eq!(m.overrides[0].polarity, INTERRUPT_POLARITY_CONFORM);
        assert_eq!(m.overrides[0].trigger, INTERRUPT_TRIGGER_CONFORM);
    }

    #[test]
    fn a_madt_names_the_lapic_again_through_the_x2apic_entry() {
        let lapic = madt_entry(0, 8, |e| {
            e[2] = 0;
            e[3] = 0;
            put32(e, 4, 1);
        });
        let x2 = madt_entry(9, 16, |e| {
            put32(e, 4, 0x10); // x2APIC ID
            put32(e, 8, MADT_LAPIC_ENABLED | MADT_LAPIC_ONLINE_CAPABLE);
            put32(e, 12, 5); // ACPI UID
        });
        let addr_override = madt_entry(5, 12, |e| {
            put64(e, 4, 0xfee0_0000);
        });
        let bytes = madt(0xfee0_0000, 0, &[lapic, x2, addr_override]);
        let m = parse_madt(&bytes).expect("a well-formed MADT");
        assert_eq!(m.lapics.len(), 2);
        assert!(!m.lapics[0].x2apic);
        assert!(m.lapics[1].x2apic);
        assert_eq!(m.lapics[1].apic_id, 0x10);
        assert_eq!(m.lapics[1].processor_uid, 5);
        assert!(m.lapics[1].flags & MADT_LAPIC_ENABLED != 0);
    }

    #[test]
    fn a_madt_describes_a_gic_for_the_machine_that_has_one_instead() {
        // The aarch64 ACPI shape: one GICD, one GICC at full ACPI-6 length
        // with the virtual bases, one at the ACPI-5 length without them.
        let gicd = madt_entry(12, 24, |e| {
            put32(e, 4, 0);
            put64(e, 8, 0x0800_0000);
        });
        let gicc_full = madt_entry(11, 76, |e| {
            put32(e, 4, 0); // CPU interface number
            put32(e, 8, 0); // processor UID
            put64(e, 32, 0x0801_0000); // GICC base
            put64(e, 40, 0x080a_0000); // GICR base
            put64(e, 48, 0x0000_0000_0000_0000); // MPIDR
            put64(e, 60, 0x2c01_0000); // virtual GICC
            put64(e, 68, 0x2c02_0000); // virtual GICR
        });
        let gicc_short = madt_entry(11, 60, |e| {
            put32(e, 4, 1);
            put32(e, 8, 1);
            put64(e, 32, 0x0801_2000);
            put64(e, 40, 0x080c_0000);
            put64(e, 48, 0x0000_0000_0000_0001);
        });
        let bytes = madt(0, 0, &[gicd, gicc_full, gicc_short]);
        let m = parse_madt(&bytes).expect("a well-formed MADT");
        assert_eq!(m.gicds.len(), 1);
        assert_eq!(m.gicds[0].base, 0x0800_0000);
        assert_eq!(m.giccs.len(), 2);
        assert_eq!(m.giccs[0].base, 0x0801_0000);
        assert_eq!(m.giccs[0].gicr_base, 0x080a_0000);
        assert_eq!(m.giccs[0].virtual_base, Some(0x2c01_0000));
        // A short entry carries no virtual bases: None, not zero.
        assert_eq!(m.giccs[1].virtual_base, None);
        assert_eq!(m.giccs[1].virtual_gicr_base, None);
    }

    #[test]
    fn an_isa_line_without_an_override_is_the_identity_route() {
        let keyboard = madt_entry(2, 10, |e| {
            e[2] = 0;
            e[3] = 1; // IRQ1, the PS/2 keyboard's line
            put32(e, 4, 1);
            put16(e, 8, 0); // conform: active-high edge, the ISA convention
        });
        // The RTC on IRQ8, which chipsets route active-low level.
        let rtc = madt_entry(2, 10, |e| {
            e[2] = 0;
            e[3] = 8;
            put32(e, 4, 8);
            put16(e, 8, 0b1111); // active low (3), level (3)
        });
        let bytes = madt(0xfee0_0000, 0, &[keyboard, rtc]);
        let m = parse_madt(&bytes).expect("a well-formed MADT");
        // A named override is the route: the RTC's own shape, not the bus's.
        let rtc_route = m.isa_route(8);
        assert_eq!(rtc_route.gsi, 8);
        assert!(rtc_route.level);
        assert!(rtc_route.active_low);
        // IRQ1 was named but "conform": the ISA convention it conforms *to*
        // is what the route resolves to, not the PCI one.
        let kbd = m.isa_route(1);
        assert_eq!(kbd.gsi, 1);
        assert!(!kbd.level);
        assert!(!kbd.active_low);
        // An unnamed line is the identity: IRQ14 has no override and no
        // renumbering to carry.
        assert_eq!(
            m.isa_route(14),
            crate::IsaRoute {
                gsi: 14,
                level: false,
                active_low: false
            }
        );
    }

    #[test]
    fn a_gsi_belongs_to_the_controller_whose_window_covers_it() {
        let first = madt_entry(1, 12, |e| {
            put32(e, 4, 0xfec0_0000);
            put32(e, 8, 0); // inputs 0..=23
        });
        let second = madt_entry(1, 12, |e| {
            put32(e, 4, 0xfec0_1000);
            put32(e, 8, 24); // inputs 24..=47
        });
        let bytes = madt(0xfee0_0000, 0, &[first, second]);
        let m = parse_madt(&bytes).expect("a well-formed MADT");
        assert_eq!(m.ioapic_for(0).map(|io| io.gsi_base), Some(0));
        assert_eq!(m.ioapic_for(23).map(|io| io.gsi_base), Some(0));
        assert_eq!(m.ioapic_for(24).map(|io| io.gsi_base), Some(24));
        assert_eq!(
            m.ioapic_for(48),
            None,
            "a GSI past every controller's window has no owner"
        );
    }

    #[test]
    fn a_table_that_is_not_a_madt_is_refused() {
        assert_eq!(parse_madt(&table(MCFG_SIGNATURE, &[0u8; 16])), None);
    }

    #[test]
    fn an_hpet_names_where_its_register_file_starts_and_what_it_can_do() {
        let mut t = raw_table(HPET_SIGNATURE, 1, 56);
        // Block ID: revision 1, vendor 0x8086, 64-bit counter, legacy routes.
        let id: u32 = 1 | (1 << 13) | (1 << 15) | (0x8086 << 16);
        put32(&mut t, 36, id);
        put_gas(&mut t, 40, GAS_SYSTEM_MEMORY, 64, 0, 0xfed0_0000);
        put8(&mut t, 52, 0); // HPET_NUMBER
        put16(&mut t, 53, 5); // MINIMUM_TICK
        let bytes = sealed(t);
        let h = parse_hpet(&bytes).expect("a well-formed HPET table");
        assert_eq!(h.base.address, 0xfed0_0000);
        assert!(h.base.is_memory());
        assert_eq!(h.revision, 1);
        assert_eq!(h.vendor, 0x8086);
        assert!(h.counter_64bit);
        assert!(h.legacy_replacement);
        assert_eq!(h.min_tick, 5);
        assert_eq!(h.number, 0);
    }

    #[test]
    fn a_table_that_is_not_an_hpet_is_refused() {
        assert_eq!(parse_hpet(&table(MCFG_SIGNATURE, &[0u8; 20])), None);
    }

    /// An SPCR with the port named by a GAS at offset 40.
    fn spcr(
        interface: u8,
        base: (u8, u8, u64),
        baud: u8,
        size: usize,
        clock: Option<u32>,
    ) -> Vec<u8> {
        let mut t = raw_table(SPCR_SIGNATURE, if clock.is_some() { 3 } else { 1 }, size);
        put8(&mut t, 36, interface);
        put_gas(&mut t, 40, base.0, base.1, 0, base.2);
        put8(&mut t, 52, baud);
        put16(&mut t, 58, 0); // PCI device id
        put16(&mut t, 60, 0); // PCI vendor id
        if let Some(hz) = clock {
            put32(&mut t, 71, hz);
        }
        sealed(t)
    }

    #[test]
    fn an_spcr_names_the_console_port_and_how_fast_it_runs() {
        // A PC's answer: a 16550 behind the port pair at 0x3f8, 115200.
        let bytes = spcr(SPCR_INTERFACE_16550, (GAS_SYSTEM_IO, 8, 0x3f8), 5, 80, None);
        let s = parse_spcr(&bytes).expect("a well-formed SPCR");
        assert_eq!(s.interface_type, SPCR_INTERFACE_16550);
        assert!(!s.mmio());
        assert!(s.base.is_io());
        assert_eq!(s.base.address, 0x3f8);
        assert_eq!(s.baud(), Some(115200));
        assert_eq!(s.clock_hz, None, "the older revision carries no clock");
    }

    #[test]
    fn an_spcr_for_an_mmio_port_names_memory_and_a_clock() {
        // An aarch64 server's answer: a PL011 in memory space, 1.5 Mbaud.
        let bytes = spcr(
            SPCR_INTERFACE_PL011,
            (GAS_SYSTEM_MEMORY, 32, 0x0900_0000),
            7,
            84,
            Some(24_000_000),
        );
        let s = parse_spcr(&bytes).expect("a well-formed SPCR");
        assert!(s.mmio());
        assert!(s.base.is_memory());
        assert_eq!(s.base.address, 0x0900_0000);
        assert_eq!(s.baud(), Some(1_500_000));
        assert_eq!(s.clock_hz, Some(24_000_000));
    }

    #[test]
    fn a_vendor_spcr_baud_selector_answers_nothing() {
        let bytes = spcr(
            SPCR_INTERFACE_16550,
            (GAS_SYSTEM_IO, 8, 0x3f8),
            0, // vendor-defined
            80,
            None,
        );
        let s = parse_spcr(&bytes).expect("a well-formed SPCR");
        assert_eq!(s.baud(), None);
    }

    #[test]
    fn a_table_shorter_than_the_spcr_pci_fields_is_refused() {
        // 68 bytes: a whole, checksummed table that still ends before the PCI
        // fields at 71 - refused rather than read with holes.
        let bytes = spcr(SPCR_INTERFACE_16550, (GAS_SYSTEM_IO, 8, 0x3f8), 5, 68, None);
        assert_eq!(parse_spcr(&bytes), None);
    }

    #[test]
    fn a_table_that_is_not_an_spcr_is_refused() {
        assert_eq!(parse_spcr(&table(MCFG_SIGNATURE, &[0u8; 80])), None);
    }

    #[test]
    fn the_s5_package_answers_the_two_sleep_types() {
        // The common encoding: a NameOp whose segment is _S5_, whose value is
        // a PackageOp of 4 elements, the first two the sleep types.
        let aml: Vec<u8> = [
            &b"\x08_hello"[..],
            &b"_S5_"[..],
            &[AML_PACKAGE_OP, 0x0B, 4],
            &[AML_BYTE_PREFIX, 5],
            &[AML_BYTE_PREFIX, 6],
            &[AML_BYTE_PREFIX, 0],
            &[AML_BYTE_PREFIX, 0],
        ]
        .concat();
        let s5 = scan_s5(&aml).expect("the S5 package");
        assert_eq!(s5.slp_typ_a, 5);
        assert_eq!(s5.slp_typ_b, Some(6));
    }

    #[test]
    fn the_s5_elements_read_their_prefixes_and_not_their_prefix_bytes() {
        // First element a word (0x1234, whose low byte is the sleep type), the
        // second a byte.
        let aml: Vec<u8> = [
            &b"_S5_"[..],
            &[AML_PACKAGE_OP, 0x0C, 3],
            &[AML_WORD_PREFIX, 0x34, 0x12],
            &[AML_BYTE_PREFIX, 7],
            &[AML_BYTE_PREFIX, 0],
        ]
        .concat();
        let s5 = scan_s5(&aml).expect("the S5 package");
        assert_eq!(s5.slp_typ_a, 0x34);
        assert_eq!(s5.slp_typ_b, Some(7));
    }

    #[test]
    fn the_s5_package_length_carries_its_extra_bytes() {
        // A two-extra-byte length: first byte 0x80 | high nibble, then two
        // bytes big-endian - a package long enough that a one-byte length
        // could not spell it.
        let mut aml: Vec<u8> = b"_S5_".to_vec();
        aml.push(AML_PACKAGE_OP);
        aml.push(0x80); // two extra length bytes, high nibble 0
        aml.push(0x00);
        aml.push(0x14); // length 0x0014
        aml.push(4); // NumElements
        aml.extend_from_slice(&[AML_BYTE_PREFIX, 3]);
        aml.extend_from_slice(&[AML_BYTE_PREFIX, 4]);
        aml.extend_from_slice(&[0u8; 12]); // padding inside the package
        let s5 = scan_s5(&aml).expect("the S5 package");
        assert_eq!(s5.slp_typ_a, 3);
        assert_eq!(s5.slp_typ_b, Some(4));
    }

    #[test]
    fn a_string_mentioning_s5_is_not_the_package() {
        // The bytes _S5_ inside a string literal, then the real package: the
        // scan skips the first because no PackageOp follows, and finds the
        // second.
        let mut aml: Vec<u8> = b"\x0D_S5_ not a package"[..].to_vec();
        aml.extend_from_slice(b"_S5_");
        aml.extend_from_slice(&[AML_PACKAGE_OP, 0x09, 2]);
        aml.extend_from_slice(&[AML_BYTE_PREFIX, 5]);
        let s5 = scan_s5(&aml).expect("the real package");
        assert_eq!(s5.slp_typ_a, 5);
        assert_eq!(s5.slp_typ_b, None, "one element, one sleep type");
    }

    #[test]
    fn a_dsdt_without_an_s5_package_scans_to_nothing() {
        assert_eq!(scan_s5(b"there is no S5 here"), None);
        assert_eq!(scan_s5(&[]), None);
        // The name with no package value behind it is not one either.
        assert_eq!(scan_s5(b"_S5_"), None);
    }
}
