#![no_std]

//! NVMe: the queue entries, the doorbells and the identify words, as bytes.
//!
//! NVMe is a controller whose *whole* interface is memory: submission and
//! completion queues are ring buffers of fixed 64- and 16-byte entries, a
//! command is issued by writing one entry and ringing a doorbell register,
//! and a completion is known by a phase bit that toggles once per lap around
//! the ring. Almost every decision a driver makes about it is arithmetic
//! over those bytes - which command word carries which field, where the
//! doorbell for queue `n` sits, what an identify answer says about the media
//! - and arithmetic is worth a test.
//!
//! What stays outside is the machine's half: *mapping* the controller's
//! registers (`src/drivers/nvme.rs`, through `hal::map_mmio_window`), the
//! DMA pages and the coherency question behind them, and the timing of the
//! polls - a real controller answers in its own time, and a bounded wait is
//! a decision the caller makes, not one the byte layout can.
//!
//! One boundary named rather than half-implemented: the PRP list. A
//! transfer over one page needs `PRP1` alone; more pages need a *list* page
//! of pointers, and this crate stops at the single-page answer, because the
//! driver it serves caps its transfers at one page (`BlockDev::max_transfer`
//! says so) and a builder nothing calls is a builder that rots. When a
//! driver wants bigger transfers, the list builder lands with the first
//! caller that needs it.

/// The queue entries' own sizes, fixed by the specification.
pub const SUBMISSION_ENTRY: usize = 64;
pub const COMPLETION_ENTRY: usize = 16;

/// The controller register block's layout: the doorbells start at `0x1000`,
/// two per queue (a submission queue's tail, a completion queue's head),
/// ordered by queue id and spaced by the stride the capability names.
pub const DOORBELLS: usize = 0x1000;

/// One doorbell's offset for queue `qid` (1-based, as the specification
/// numbers them), at the width the stride names.
///
/// Queue 0 is the admin pair, and its doorbells are the first two slots -
/// the arithmetic does not special-case them, and a caller must not either:
/// the admin submission doorbell *is* "queue 1's" slot in the register map
/// even though the queue id is 0. The doorbell is 32 bits whatever the
/// stride (a wider stride pads, for queue entries the register file
/// reserves).
pub fn doorbell_offset(qid: u16, completion: bool, stride_bytes: u32) -> usize {
    DOORBELLS + ((qid as u32 * 2 + completion as u32) * stride_bytes.max(4)) as usize
}

/// The capability register, decoded: what every later setup step needs.
///
/// Written as the whole 64-bit word's decode rather than separate getters,
/// because a driver reads it once and acts on all of it together - a
/// minimum page size the driver cannot meet is a controller it must refuse,
/// and the doorbell stride is meaningless without the doorbell arithmetic
/// beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capability {
    /// The doorbell stride, in bytes: `DSTRD + 1` slots of 4 bytes each.
    pub stride_bytes: u32,
    /// The controller's own readiness timeout, in milliseconds - the bound
    /// a driver's enable wait is bounded *by*, not one it invents.
    pub timeout_ms: u32,
    /// The smallest memory page the controller accepts, as the log₂ of
    /// kilobytes (`0` = 4 KiB). A driver that cannot run this small refuses
    /// rather than speaking a page language the controller rejects.
    pub mps_min_shift: u8,
}

/// Decode `CAP`, the controller's first word.
pub fn parse_capability(caps: u64) -> Capability {
    let dstrd = ((caps >> 32) & 0xf) as u32;
    let timeout = ((caps >> 24) & 0xff) as u32;
    let mps_min = ((caps >> 48) & 0xf) as u8;
    Capability {
        stride_bytes: (dstrd + 1) * 4,
        // `TO` is in units of 500 milliseconds.
        timeout_ms: timeout.saturating_mul(500),
        mps_min_shift: mps_min,
    }
}

/// The controller configuration register, as an enable writes it: the two
/// queue entry sizes the driver speaks (64-byte submissions, 16-byte
/// completions), the page size, and the enable bit.
///
/// The entry sizes are *log₂* of the bytes; the page size is the log₂ of
/// `mps_bytes / 4096`, which a driver that runs 4 KiB pages passes as zero.
pub fn cc_enable(iosqes_log2: u8, iocqes_log2: u8, mps_shift: u8) -> u32 {
    (1 << 0)
        | ((mps_shift as u32 & 0xf) << 7)
        | ((iosqes_log2 as u32 & 0xf) << 16)
        | ((iocqes_log2 as u32 & 0xf) << 20)
}

/// `CSTS`'s ready bit: the one the enable wait polls.
pub const CSTS_RDY: u32 = 1 << 0;
/// `CC`'s enable bit.
pub const CC_EN: u32 = 1 << 0;
/// `CC`'s shutdown bits - a *normal* shutdown, the polite word, before the
/// controller's queues are torn down.
pub const CC_SHN_NORMAL: u32 = 0b10 << 14;

/// The admin queue attributes register: both sizes, zero-based, submission
/// in the low half and completion in the high one.
pub fn aqa(submission_entries: u16, completion_entries: u16) -> u32 {
    ((submission_entries as u32 - 1) & 0xfff) | (((completion_entries as u32 - 1) & 0xffff) << 16)
}

/// One submission entry, 64 bytes.
///
/// The fields a driver names are the ones every command shares: the opcode
/// and command id in dword 0, the namespace, the two PRP addresses, and the
/// command-specific dwords 10-15. The rest is reserved and left zero - and
/// *must* be left zero, because a reserved dword is not a free slot: some
/// commands read them, and a driver that parked stale bytes there commands
/// whatever those bytes mean.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Command {
    pub cdw0: u32,
    pub nsid: u32,
    _reserved0: [u32; 2],
    _mptr: u64,
    /// The first physical page of the data buffer (its low 12 bits are the
    /// offset within that page where the transfer starts).
    pub prp1: u64,
    /// The second page, or the address of a PRP *list* page - unused by a
    /// transfer this crate describes, which is one page at most.
    pub prp2: u64,
    pub cdw10: u32,
    pub cdw11: u32,
    /// Dwords 12-15. For a read or write dword 12 is the block count, zero
    /// based, in its low 16 bits; the rest are reserved and left zero. The
    /// starting LBA is not here: it is the 64-bit value in dwords 10-11.
    pub dword12_15: [u32; 4],
}

impl Command {
    /// A zeroed entry: the reserved words are zeroed with it.
    pub const ZEROED: Command = Command {
        cdw0: 0,
        nsid: 0,
        _reserved0: [0; 2],
        _mptr: 0,
        prp1: 0,
        prp2: 0,
        cdw10: 0,
        cdw11: 0,
        dword12_15: [0; 4],
    };

    /// The fused/command id: bits 16..=31 of dword 0, the number the
    /// completion pairs the answer back by.
    fn cdw0_with_id(opcode: u8, fused: u8, cid: u16) -> u32 {
        (opcode as u32) | ((fused as u32) << 8) | ((cid as u32) << 16)
    }

    /// Create one I/O submission queue (admin opcode `0x01`).
    ///
    /// `phys` is the queue's page-aligned physical base; `size_entries` is
    /// the queue's length, zero-based in the command word. The queue is
    /// tied to the completion queue `cqid`, and "physically contiguous" is
    /// set - this driver allocates whole pages, never a chain.
    ///
    /// The queue's own id rides in the command-id field: the create
    /// commands are the one place where those two mean the same thing, and
    /// the controller keys the queue it makes by it.
    pub fn create_io_sq(qid: u16, size_entries: u16, cqid: u16, phys: u64) -> Command {
        Command {
            cdw0: Self::cdw0_with_id(0x01, 0, 0),
            // CDW10: the queue id in its low half, the zero-based size in its
            // high half. CDW11: bit 0 PC, bits 31..=16 the CQ it feeds.
            cdw10: (qid as u32) | (((size_entries as u32 - 1) & 0xffff) << 16),
            cdw11: ((cqid as u32) << 16) | 1,
            prp1: phys,
            ..Command::ZEROED
        }
        .with_cid(qid)
    }

    /// Create one I/O completion queue (admin opcode `0x05`).
    ///
    /// `ien` enables the completion interrupt - a polled driver leaves it
    /// clear, and the controller then answers completions without ever
    /// raising a line.
    pub fn create_io_cq(qid: u16, size_entries: u16, ien: bool, phys: u64) -> Command {
        Command {
            cdw0: Self::cdw0_with_id(0x05, 0, 0),
            // CDW10: the queue id in its low half, the zero-based size in its
            // high half. CDW11: bit 0 PC (physically contiguous), bit 1 IEN.
            cdw10: (qid as u32) | (((size_entries as u32 - 1) & 0xffff) << 16),
            cdw11: 1 | if ien { 2 } else { 0 },
            prp1: phys,
            ..Command::ZEROED
        }
        .with_cid(qid)
    }

    /// Identify (admin opcode `0x06`), into the page `phys` names.
    ///
    /// `cns` picks the subject: `1` for the controller, `0` for namespace
    /// `nsid`. The answer is one 4 KiB page, which is why the PRP is a
    /// single page and there is no list.
    pub fn identify(cns: u8, nsid: u32, phys: u64) -> Command {
        Command {
            cdw0: Self::cdw0_with_id(0x06, 0, 0),
            nsid,
            prp1: phys,
            cdw10: cns as u32,
            ..Command::ZEROED
        }
    }

    /// Read (NVM opcode `0x02`): `count_lbas - 1` logical blocks from
    /// `slba` into the page `prp1` names.
    pub fn read(nsid: u32, slba: u64, count_lbas: u16, prp1: u64) -> Command {
        Command {
            cdw0: Self::cdw0_with_id(0x02, 0, 0),
            nsid,
            prp1,
            dword12_15: [((count_lbas as u32).wrapping_sub(1)) & 0xffff, 0, 0, 0],
            ..Command::ZEROED
        }
        .with_slba(slba)
    }

    /// Write (NVM opcode `0x01`): the same shape as a read, from the page.
    pub fn write(nsid: u32, slba: u64, count_lbas: u16, prp1: u64) -> Command {
        Command {
            cdw0: Self::cdw0_with_id(0x01, 0, 0),
            nsid,
            prp1,
            dword12_15: [((count_lbas as u32).wrapping_sub(1)) & 0xffff, 0, 0, 0],
            ..Command::ZEROED
        }
        .with_slba(slba)
    }

    /// Flush (NVM opcode `0x00`): push the namespace's volatile cache down.
    /// No data, no dwords past the opcode.
    pub fn flush(nsid: u32) -> Command {
        Command {
            cdw0: Self::cdw0_with_id(0x00, 0, 0),
            nsid,
            ..Command::ZEROED
        }
    }

    /// The command id, and nothing else - what the submitter overwrites
    /// per submission and the completion matches on.
    pub fn with_cid(mut self, cid: u16) -> Command {
        self.cdw0 = (self.cdw0 & 0xffff) | ((cid as u32) << 16);
        self
    }

    fn with_slba(mut self, slba: u64) -> Command {
        // Dwords 10 and 11 are the 64-bit starting LBA: low half then high.
        // Dword 12 is the count, so the LBA cannot spill into it.
        self.cdw10 = slba as u32;
        self.cdw11 = (slba >> 32) as u32;
        self
    }

    /// The starting LBA the entry carries (see [`Command::with_slba`]).
    pub fn slba(&self) -> u64 {
        (self.cdw10 as u64) | ((self.cdw11 as u64) << 32)
    }

    /// The command id the entry carries.
    pub fn cid(&self) -> u16 {
        (self.cdw0 >> 16) as u16
    }

    /// The raw 64 bytes, for the driver's ring write.
    pub fn bytes(&self) -> &[u8; SUBMISSION_ENTRY] {
        // SAFETY-free: `#[repr(C)]` with every field a plain word - the
        // entry *is* its bytes, which is the whole point of the layout.
        unsafe { &*core::ptr::from_ref(self).cast() }
    }
}

/// One completion entry, 16 bytes, as the controller wrote it.
///
/// The phase bit is the ring's own clock: the controller inverts it every
/// time it wraps the ring, so a driver that tracks the expected phase knows
/// a slot is *new* only when the bit matches - a stale entry from the last
/// lap reads as old, not as an answer, which is what makes polling safe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion {
    /// The command id this answers.
    pub cid: u16,
    /// The phase bit the entry was written with.
    pub phase: bool,
    /// The status code: non-zero is a fault - the `SC` (bits 0..=7) and the
    /// `SCT` (bits 8..=10) the controller put in the status word, its `DNR`
    /// bit 14 included. `0` is success; everything else is the controller's
    /// word, carried whole.
    pub status: u16,
    /// The command-specific result dwords, whole, for commands that answer
    /// through them (identify does not; get-log-page does).
    pub result0: u32,
}

/// Parse one completion entry from its 16 bytes.
pub fn parse_completion(bytes: &[u8; COMPLETION_ENTRY]) -> Completion {
    let dw3 = u32::from_le_bytes(bytes[12..16].try_into().expect("4 bytes"));
    // The completion entry's dword 3 holds the command id in bits 15..=0 and
    // the status word in bits 31..=16. The status word is `(status << 1) |
    // phase`: the phase tag is its low bit, the status code its bits 15..=1.
    let status_word = (dw3 >> 16) as u16;
    Completion {
        cid: dw3 as u16,
        phase: status_word & 1 != 0,
        status: (status_word >> 1) & 0x7fff,
        result0: u32::from_le_bytes(bytes[0..4].try_into().expect("4 bytes")),
    }
}

/// The identify-namespace answer, decoded to what a block device must know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Namespace {
    /// The namespace's size, in 512-byte sectors - the unit
    /// `BlockDev::capacity_sectors` speaks. `None` is a media whose logical
    /// block is smaller than 512 bytes, which a sector-addressed driver
    /// cannot describe honestly.
    pub capacity_sectors: u64,
    /// The logical block's size, as log₂ bytes - the unit the read/write
    /// commands count in.
    pub lba_shift: u8,
}

/// Decode one identify-namespace page.
///
/// The namespace's size is `NSZE` (bytes 0..=7), a count of logical blocks; the block's
/// size is the *formatted* LBA format's (`FLBAS` picks the entry, the entry
/// carries the size as log₂ bytes). A namespace with `NSZE == 0` has no
/// media behind it - the ordinary answer for a controller with no drive
/// attached - and is refused rather than reported as a zero-capacity disk.
pub fn parse_identify_namespace(bytes: &[u8]) -> Option<Namespace> {
    if bytes.len() < 256 {
        return None;
    }
    // The Identify Namespace structure has NSZE in its first eight bytes and
    // FLBAS at byte 26; the LBA-format array it selects from starts at byte
    // 128, each entry four bytes (MS in 0..=1, LBADS at byte 2, RP at 3).
    let nsze = u64::from_le_bytes(bytes[0..8].try_into().ok()?);
    if nsze == 0 {
        return None;
    }
    let flbas_selector = (bytes[26] & 0x0f) as usize;
    let entry = 128 + flbas_selector * 4;
    if entry + 4 > bytes.len() {
        return None;
    }
    let lba_shift = bytes[entry + 2];
    if lba_shift < 9 {
        // Smaller than a sector: a sector-addressed driver cannot say what
        // it has without lying about the count.
        return None;
    }
    let capacity_sectors = nsze << (lba_shift - 9);
    Some(Namespace {
        capacity_sectors,
        lba_shift,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The submission entry is a `repr(C)` 64-byte wire image, and every
    /// field's offset is part of the controller's ABI: PRP1 is dword 6 (byte
    /// 24), CDW10 is dword 10 (byte 40). A field one dword off does not fail a
    /// build - it hands the controller a different register, which is how
    /// `prp1` landing on MPTR put an identify answer at physical 0.
    #[test]
    fn the_submission_entry_lands_every_field_where_the_controller_reads_it() {
        assert_eq!(core::mem::size_of::<Command>(), SUBMISSION_ENTRY);
        assert_eq!(core::mem::offset_of!(Command, cdw0), 0);
        assert_eq!(core::mem::offset_of!(Command, nsid), 4);
        assert_eq!(core::mem::offset_of!(Command, prp1), 24);
        assert_eq!(core::mem::offset_of!(Command, prp2), 32);
        assert_eq!(core::mem::offset_of!(Command, cdw10), 40);
        assert_eq!(core::mem::offset_of!(Command, cdw11), 44);
        assert_eq!(core::mem::offset_of!(Command, dword12_15), 48);
    }

    #[test]
    fn the_capability_decodes_what_setup_acts_on() {
        // QEMU's nvme: stride 0 (4 bytes), timeout 5 (2500 ms), 4 KiB pages.
        let caps = parse_capability(0x0000_0000_05ff_ffff);
        assert_eq!(caps.stride_bytes, 4);
        assert_eq!(caps.timeout_ms, 2500);
        assert_eq!(caps.mps_min_shift, 0);
        // A wider stride: DSTRD 2 → 12-byte slots.
        assert_eq!(parse_capability(2 << 32).stride_bytes, 12);
        // The timeout's unit is 500 ms, and a full byte of it is 127.5 s.
        assert_eq!(parse_capability(0xff << 24).timeout_ms, 127_500);
    }

    #[test]
    fn doorbells_stride_by_queue_and_direction() {
        // Queue 0's pair sits first: submission tail, then completion head.
        assert_eq!(doorbell_offset(0, false, 4), 0x1000);
        assert_eq!(doorbell_offset(0, true, 4), 0x1004);
        // Queue 1: two slots past, in the same order.
        assert_eq!(doorbell_offset(1, false, 4), 0x1008);
        assert_eq!(doorbell_offset(1, true, 4), 0x100c);
        // A padded stride keeps the *slots* aligned the controller expects.
        assert_eq!(doorbell_offset(0, true, 16), 0x1010);
        // The arithmetic is qid-agnostic about admin: qid 0 is where it lands.
        assert_eq!(doorbell_offset(0, false, 0), doorbell_offset(0, false, 4));
    }

    #[test]
    fn the_config_word_carries_the_entry_sizes_and_the_enable() {
        // 64-byte submissions (log₂ 6), 16-byte completions (log₂ 4), 4 KiB
        // pages, enabled.
        assert_eq!(cc_enable(6, 4, 0), 0x0046_0001);
        // A larger page: MPS 1 = 8 KiB, in bits 10..=7.
        assert_eq!(cc_enable(6, 4, 1) & (0xf << 7), 1 << 7);
    }

    #[test]
    fn the_queue_attributes_word_carries_both_sizes_zero_based() {
        // 32-entry admin pair, the shape this driver brings up.
        assert_eq!(aqa(32, 32), (31 << 16) | 31);
        assert_eq!(aqa(2, 2), (1 << 16) | 1);
    }

    #[test]
    fn a_command_entry_is_its_bytes_and_the_reserved_words_are_zero() {
        let cmd = Command::read(1, 0x1234, 8, 0x2000);
        let bytes = cmd.bytes();
        assert_eq!(bytes.len(), SUBMISSION_ENTRY);
        // Opcode 0x02, no fuse, cid 0 in the zeroed entry.
        assert_eq!(cmd.cdw0 & 0xff, 0x02);
        assert_eq!(cmd.cid(), 0);
        assert_eq!(cmd.nsid, 1);
        // The count word (dword 12) is zero-based: 8 blocks is "7".
        assert_eq!(cmd.dword12_15[0] & 0xffff, 7);
        // The starting LBA is the 64-bit value in dwords 10-11, not dword 12.
        assert_eq!(cmd.slba(), 0x1234);
        assert_eq!(cmd.cdw10, 0x1234);
        assert_eq!(cmd.cdw11, 0);
        // PRP2 is zero for a one-page transfer: no list was implied.
        assert_eq!(cmd.prp2, 0);
    }

    #[test]
    fn a_command_id_lives_in_the_same_word_as_the_opcode() {
        let cmd = Command::read(1, 0, 1, 0).with_cid(0x1234);
        assert_eq!(cmd.cid(), 0x1234);
        assert_eq!(cmd.cdw0 & 0xff, 0x02, "the opcode survives the id write");
        // And the entry's bytes carry it where the controller reads it:
        // dword 0's high half.
        let bytes = cmd.bytes();
        assert_eq!(
            u32::from_le_bytes(bytes[0..4].try_into().unwrap()) >> 16,
            0x1234
        );
    }

    #[test]
    fn the_create_commands_carry_their_queue_geometry() {
        // The completion queue first, then the submission one that names it.
        let cq = Command::create_io_cq(1, 64, false, 0x9000);
        assert_eq!(cq.cdw0 & 0xff, 0x05);
        assert_eq!(
            cq.cid(),
            1,
            "the queue being made is named by the cid field"
        );
        assert_eq!(
            cq.cdw10 & 0xffff,
            1,
            "the queue id lives in dword 10's low half"
        );
        assert_eq!(cq.cdw10 >> 16, 63, "size is zero-based, in the high half");
        assert_eq!(cq.cdw11 & 1, 1, "physically contiguous");
        assert_eq!(cq.cdw11 & 2, 0, "a polled queue asks for no interrupt");
        assert_eq!(cq.prp1, 0x9000);

        let sq = Command::create_io_sq(1, 64, 1, 0x9100);
        assert_eq!(sq.cdw0 & 0xff, 0x01);
        assert_eq!(sq.cid(), 1);
        assert_eq!(
            sq.cdw10 & 0xffff,
            1,
            "the queue id lives in dword 10's low half"
        );
        assert_eq!(sq.cdw10 >> 16, 63);
        // The SQ names the CQ it feeds in dword 11's high half.
        assert_eq!(sq.cdw11 >> 16, 1);
        assert_eq!(sq.prp1, 0x9100);
    }

    #[test]
    fn identify_names_its_subject_and_carries_one_page() {
        let controller = Command::identify(1, 0, 0x8000);
        assert_eq!(controller.cdw0 & 0xff, 0x06);
        assert_eq!(controller.cdw10, 1);
        assert_eq!(controller.prp1, 0x8000);
        let namespace = Command::identify(0, 3, 0x8000);
        assert_eq!(namespace.cdw10, 0);
        assert_eq!(namespace.nsid, 3);
    }

    #[test]
    fn a_completion_is_read_through_its_phase_bit() {
        // Success, phase set, cid 42. The queue head in dword 2 is a
        // different number on purpose: reading it as the cid is the mistake
        // this test pins.
        let mut entry = [0u8; COMPLETION_ENTRY];
        entry[8..12].copy_from_slice(&7u32.to_le_bytes()); // sq_head 7, sq_id 0
        entry[12..14].copy_from_slice(&42u16.to_le_bytes());
        entry[14..16].copy_from_slice(&1u16.to_le_bytes()); // status 0, phase 1
        let c = parse_completion(&entry);
        assert_eq!(c.cid, 42);
        assert!(c.phase);
        assert_eq!(c.status, 0);

        // A status of 2 (invalid field), phase clear: the status word is
        // `(2 << 1) | 0`.
        let mut entry = [0u8; COMPLETION_ENTRY];
        entry[14..16].copy_from_slice(&4u16.to_le_bytes());
        let c = parse_completion(&entry);
        assert_eq!(c.status, 2);
        assert!(!c.phase);

        // A whole status keeps its SCT/DNR bits: 0x4101, phase set.
        let mut entry = [0u8; COMPLETION_ENTRY];
        entry[14..16].copy_from_slice(&(((0x4101u16) << 1) | 1).to_le_bytes());
        let c = parse_completion(&entry);
        assert_eq!(c.status, 0x4101);
        assert!(c.phase);
    }

    #[test]
    fn an_identify_page_decodes_the_media_it_names() {
        // A 4 KiB-LBA namespace of 4096 blocks: 8 MiB, 16384 sectors.
        let mut page = [0u8; 4096];
        page[0..8].copy_from_slice(&4096u64.to_le_bytes()); // NSZE
        page[26] = 0; // FLBAS selector: format 0
        page[128 + 2] = 12; // format 0's LBADS: log₂ 4096
        let ns = parse_identify_namespace(&page).expect("a described namespace");
        assert_eq!(ns.lba_shift, 12);
        assert_eq!(ns.capacity_sectors, 4096 << 3);

        // The selector picks the entry: format 5's size, not format 0's.
        let mut page = [0u8; 4096];
        page[0..8].copy_from_slice(&1u64.to_le_bytes());
        page[26] = 5;
        page[128 + 5 * 4 + 2] = 9; // 512-byte blocks
        let ns = parse_identify_namespace(&page).expect("a described namespace");
        assert_eq!(ns.capacity_sectors, 1, "512-byte blocks need no shift");
    }

    #[test]
    fn an_empty_namespace_is_not_a_disk_to_report() {
        // A controller with no drive attached answers NSZE 0 - the ordinary
        // absence this driver must distinguish from a disk of zero size.
        let mut page = [0u8; 4096];
        page[128 + 2] = 9;
        assert_eq!(parse_identify_namespace(&page), None);
        // A page too short to carry the array is not one either.
        assert_eq!(parse_identify_namespace(&[0u8; 64]), None);
        // And so is media whose blocks are smaller than the sector the
        // contract speaks.
        let mut page = [0u8; 4096];
        page[0..8].copy_from_slice(&100u64.to_le_bytes());
        page[128 + 2] = 4; // 16-byte blocks
        assert_eq!(parse_identify_namespace(&page), None);
    }
}
