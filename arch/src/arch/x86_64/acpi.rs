//! The firmware's ACPI tables, walked once at boot.
//!
//! The kernel side walks these too - `src/drivers/pci.rs` reads MCFG from
//! them - but that walk happens in the wiring layer, after the machine layer's
//! own consumers have already needed their tables: the console port is named
//! by the SPCR, and that answer is wanted before the first console line has
//! gone out. So the machine layer keeps its own walker, over the same root
//! pointer the loader handed over and by the same rules: the declared length
//! is read first, the whole table after, validation last, and every length
//! the firmware wrote is capped before it is believed.
//!
//! One rule this walker keeps that the kernel's need not: **nothing here
//! allocates.** The earliest caller runs before `start_memory` has brought
//! the allocator up, and an allocation there hands out memory nobody owns -
//! which is a corruption that surfaces later as whatever that memory was.
//! The entry walk is a stride loop, not a `Vec`.
//!
//! `crates/acpi` does the reading; this file only finds the bytes.

use mpos_bootinfo::BootInfo;

/// The largest root table, and the largest single table, this walk will read.
///
/// A length is a number the firmware wrote, so it is checked before anything
/// is walked with it: these are the caps that keep a lie from becoming a read
/// past the end of the direct map, and both are far above what a real
/// firmware publishes - an XSDT is kilobytes and any fixed table is under a
/// hundred bytes.
const MAX_ROOT_TABLE: usize = 64 * 1024;
const MAX_TABLE: usize = 64 * 1024;

/// Read one ACPI table through the direct map: its declared length first,
/// then the whole of it, and only then validate it.
///
/// The order is forced by what is knowable when. A table's length lives in
/// its header, and the header's own validation - the checksum over the table,
/// the length against the buffer that arrived - needs the table. So the first
/// [`mpos_acpi::SDT_HEADER_LEN`] bytes are read to learn how much there is,
/// the bytes are read, and [`mpos_acpi::parse_header`] then decides whether
/// any of it may be used. `cap` bounds how much a single table can claim,
/// because the number came from the firmware.
pub(super) fn read_table(info: &BootInfo, phys: u64, cap: usize) -> Option<&'static [u8]> {
    // SAFETY: the tables belong to the firmware and are reported
    // ACPI-reclaimable, which the frame allocator never hands out, so they
    // stay readable through the loader's direct map for as long as the
    // machine runs; `cap` bounds the length before it is used.
    let head = unsafe {
        core::slice::from_raw_parts(
            info.phys_to_virt(phys as usize) as *const u8,
            mpos_acpi::SDT_HEADER_LEN,
        )
    };
    let length = (mpos_acpi::declared_length(head)? as usize).min(cap);
    if length < mpos_acpi::SDT_HEADER_LEN {
        return None;
    }
    // SAFETY: as above, with `length` bounded by `cap` rather than trusted.
    let table = unsafe {
        core::slice::from_raw_parts(info.phys_to_virt(phys as usize) as *const u8, length)
    };
    mpos_acpi::parse_header(table)?;
    Some(table)
}

/// The root table, and which width its entries are.
fn root(info: &BootInfo) -> Option<(&'static [u8], bool)> {
    if info.rsdp_phys == 0 {
        return None;
    }
    let bytes = |phys: u64, len: usize| -> Option<&'static [u8]> {
        // SAFETY: as `read_table` - firmware-owned, ACPI-reclaimable, and
        // `len` is a constant of the format (`RSDP_V2_LEN`), not a number the
        // firmware wrote.
        Some(unsafe {
            core::slice::from_raw_parts(info.phys_to_virt(phys as usize) as *const u8, len)
        })
    };
    let parsed = mpos_acpi::parse_rsdp(bytes(info.rsdp_phys as u64, mpos_acpi::RSDP_V2_LEN)?)?;
    let (root_phys, wide) = if parsed.has_xsdt() {
        (parsed.xsdt, true)
    } else {
        (parsed.rsdt as u64, false)
    };
    if root_phys == 0 {
        return None;
    }
    Some((read_table(info, root_phys, MAX_ROOT_TABLE)?, wide))
}

/// The first table under the root pointer whose signature is `signature`.
pub(super) fn find_table(info: &BootInfo, signature: &[u8; 4]) -> Option<&'static [u8]> {
    let (root_table, wide) = root(info)?;
    // The entry walk, allocation-free: a stride loop over the root table's
    // body, four or eight bytes at a time. `crates/acpi::table_entries` is
    // the same walk and the same answer; it builds a `Vec`, which is exactly
    // what the earliest boot cannot hand it.
    let body = &root_table[mpos_acpi::SDT_HEADER_LEN..];
    let stride = if wide { 8 } else { 4 };
    let mut at = 0usize;
    while at + stride <= body.len() {
        let address = if wide {
            u64::from_le_bytes(body[at..at + 8].try_into().expect("8 bytes"))
        } else {
            u32::from_le_bytes(body[at..at + 4].try_into().expect("4 bytes")) as u64
        };
        at += stride;
        if address == 0 {
            continue;
        }
        let Some(table) = read_table(info, address, MAX_TABLE) else {
            continue;
        };
        if table[0..4] == *signature {
            return Some(table);
        }
    }
    None
}
