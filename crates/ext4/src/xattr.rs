//! In-inode extended attributes: the entries and values a 256-byte inode keeps
//! in its extra area.
//!
//! Everything here is pure over an inode's on-disk bytes. Nothing reads a
//! device or knows an inode number: the driver hands over the record, this
//! module finds the attributes in it, and the driver writes the record back.
//! That is the same boundary as the rest of this crate (`docs/notes/` §3.50).
//!
//! # The layout, measured
//!
//! `docs/notes/probes/probe-ext4-xattr.sh` makes a real `mke2fs` ext4 image
//! with one `user.test=hello` and decodes inode 12. The words below are that
//! run (`docs/notes/` §3.52):
//!
//! * `i_extra_isize` (inode byte 128) is 32 on a 256-byte inode; the xattr
//!   area starts at `128 + extra`;
//! * the first four bytes are the magic `0xea020000` (stored `02 ea 00 00`);
//! * each entry is 16 bytes: `name_len`, `name_index`, `value_offs` (2 bytes),
//!   `value_block` (4), `value_size` (4), `hash` (4), then the name padded to a
//!   four-byte boundary. A zero `name_len` ends the list;
//! * `name_index = 1` is `user.*`, the one namespace this kernel keeps;
//! * values are packed from the **end** of the inode backwards. The measured
//!   entry's `value_offs = 0x54` names `hello` at `entry_start + 0x54`, i.e.
//!   near the tail of the record, not immediately after the name. A writer
//!   cannot append: it has to re-pack the value area on every change.
//!
//! A zero magic means the inode has no in-inode xattrs, which is the common
//! case and the answer for every inode this kernel creates until a caller sets
//! one. A value too large for the extra area would go in an external xattr
//! block - a separate format, named but not implemented here.

use crate::util::{le16, le32, set16, set32};

/// The magic at the start of the in-inode xattr area: bytes `02 ea 00 00`,
/// read little-endian as `0xea020000`.
pub const XATTR_MAGIC: u32 = 0xea02_0000;

/// The on-disk namespace index for `user.*`, the one this kernel serves.
pub const NAME_INDEX_USER: u8 = 1;

/// Where the xattr area starts in an inode record: just past the fixed 128
/// bytes and `i_extra_isize` bytes of extra fields.
pub fn area_start(record: &[u8]) -> Option<usize> {
    if record.len() < 130 {
        return None;
    }
    let extra = le16(record, 128) as usize;
    if extra < 4 || 128 + extra > record.len() {
        return None;
    }
    Some(128 + extra)
}

/// Whether this record carries an in-inode xattr area with the magic we write.
pub fn has_area(record: &[u8]) -> bool {
    area_start(record).is_some_and(|at| le32(record, at) == XATTR_MAGIC)
}

/// One entry's fields, copied out so a caller can hold them across a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryView {
    /// Where the entry begins in the record, for rewriting it.
    pub at: usize,
    /// Name length, zero only for the terminator.
    pub name_len: usize,
    /// The on-disk namespace word: [`NAME_INDEX_USER`] is `user.*`.
    pub name_index: u8,
    /// Offset of the value from this entry's start, as the measured inode
    /// carries it (entry at 164, `value_offs = 0x54`, value at 248).
    pub value_offs: usize,
    /// Byte length of the value.
    pub value_len: usize,
}

/// Walk the entries in `record`, calling `visit` for each. Stops at the
/// zero-length terminator and refuses a record whose entry would run past the
/// end, so a damaged image cannot hand back bytes from outside the inode.
pub fn walk(record: &[u8], mut visit: impl FnMut(EntryView)) {
    let Some(start) = area_start(record) else {
        return;
    };
    if le32(record, start) != XATTR_MAGIC {
        return;
    }
    let limit = record.len();
    let mut at = start + 4;
    while at + 16 <= limit {
        let name_len = record[at] as usize;
        if name_len == 0 {
            return;
        }
        let name_index = record[at + 1];
        let value_offs = le16(record, at + 2) as usize;
        let value_len = le32(record, at + 8) as usize;
        let padded = (name_len + 3) & !3;
        if at + 16 + padded > limit {
            return;
        }
        visit(EntryView {
            at,
            name_len,
            name_index,
            value_offs,
            value_len,
        });
        at += 16 + padded;
    }
}

/// The name bytes of one entry, borrowed from the record.
pub fn name_of<'a>(record: &'a [u8], entry: &EntryView) -> &'a [u8] {
    &record[entry.at + 16..entry.at + 16 + entry.name_len]
}

/// The value bytes of one entry, borrowed from the record. The measured inode
/// puts `hello` at `entry.at + value_offs` (164 + 0x54 = 248), so that is the
/// base this reads.
pub fn value_of<'a>(record: &'a [u8], entry: &EntryView) -> Option<&'a [u8]> {
    let at = entry.at.checked_add(entry.value_offs)?;
    let end = at.checked_add(entry.value_len)?;
    if end > record.len() {
        return None;
    }
    Some(&record[at..end])
}

/// Find an entry by its full name (namespace prefix included, as the VFS
/// store keeps it). The on-disk name is the part after `user.`, which is all
/// `name_index = 1` entries hold; callers strip it before asking.
pub fn find<'a>(record: &'a [u8], name: &[u8]) -> Option<(EntryView, &'a [u8])> {
    let mut found = None;
    walk(record, |entry| {
        if found.is_some() || entry.name_index != NAME_INDEX_USER {
            return;
        }
        if name_of(record, &entry) == name {
            found = Some((entry, value_of(record, &entry).unwrap_or(&[])));
        }
    });
    found
}

/// Stamp the magic into a record that had no area. The caller must have room:
/// `i_extra_isize` must be at least four bytes past the fixed area, and the
/// driver owns the inode's checksum.
pub fn init_area(record: &mut [u8]) -> bool {
    let Some(at) = area_start(record) else {
        return false;
    };
    set32(record, at, XATTR_MAGIC);
    true
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;

    /// The exact record from the probe: extra_isize 32, magic, one entry,
    /// value packed near the tail. Everything the driver will read is here.
    fn probed_record() -> [u8; 256] {
        let mut rec = [0u8; 256];
        set16(&mut rec, 128, 32);
        set32(&mut rec, 160, XATTR_MAGIC);
        // entry at 164: name_len 4, index 1, value_offs 0x54, value_len 5
        rec[164] = 4;
        rec[165] = NAME_INDEX_USER;
        set16(&mut rec, 166, 0x54);
        set32(&mut rec, 172, 5);
        rec[180..184].copy_from_slice(b"test");
        rec[248..253].copy_from_slice(b"hello");
        rec
    }

    #[test]
    fn the_measured_record_decodes_to_user_test_hello() {
        let rec = probed_record();
        assert!(has_area(&rec));
        let mut seen = alloc::vec::Vec::new();
        walk(&rec, |e| {
            seen.push((e.name_len, e.name_index, e.value_offs, e.value_len))
        });
        assert_eq!(seen, alloc::vec![(4, 1, 0x54, 5)], "entries: {seen:?}");
        let (entry, value) = find(&rec, b"test").expect("the attribute is there");
        assert_eq!(entry.value_len, 5);
        assert_eq!(value, b"hello");
    }

    #[test]
    fn a_record_without_the_magic_has_no_attributes() {
        let mut rec = [0u8; 256];
        set16(&mut rec, 128, 32);
        assert!(!has_area(&rec));
        assert!(find(&rec, b"test").is_none());
    }

    #[test]
    fn an_area_that_would_run_past_the_inode_is_not_walked() {
        let mut rec = probed_record();
        // A name length that cannot fit in the remaining record.
        rec[164] = 200;
        let mut count = 0;
        walk(&rec, |_| count += 1);
        assert_eq!(count, 0, "a damaged entry is not trusted");
    }
}

/// The names and values currently in a record, as owned copies the driver can
/// edit and then write back in one pass. Keeping the values as `Vec<u8>` lets a
/// set shrink or grow one without disturbing the others.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attributes {
    /// Full names, namespace prefix included (`user.test`), in on-disk order.
    pub entries: alloc::vec::Vec<(alloc::string::String, alloc::vec::Vec<u8>)>,
}

impl Attributes {
    /// Read every `user.*` attribute out of an inode record. Names on disk are
    /// stored without the `user.` prefix and carry `name_index = 1`; the VFS
    /// store speaks the full name, so the prefix is added here.
    pub fn from_record(record: &[u8]) -> Attributes {
        let mut entries = alloc::vec::Vec::new();
        walk(record, |entry| {
            if entry.name_index != NAME_INDEX_USER {
                return;
            }
            let name = name_of(record, &entry);
            let value = value_of(record, &entry).unwrap_or(&[]);
            let mut full = alloc::string::String::from("user.");
            if let Ok(s) = core::str::from_utf8(name) {
                full.push_str(s);
            }
            entries.push((full, value.to_vec()));
        });
        Attributes { entries }
    }

    /// Write all attributes back into one inode record. The layout matches the
    /// measured image: magic at `area_start`, 16-byte-aligned entries with the
    /// suffix name after `user.`, and values packed from the record's tail.
    /// Returns `false` when the attributes cannot fit in the extra area - an
    /// external xattr block would be needed, which this format does not write.
    pub fn store_into(&self, record: &mut [u8]) -> bool {
        // A fresh inode this driver writes has `i_extra_isize = 0`: the whole
        // record was zeroed, and nothing claimed the extra fields. Linux gives
        // a 256-byte inode the standard 32-byte extra area on creation, and
        // the driver's checksum path does the same on checksummed volumes
        // (`write_inode_record`). Claim it here too so the first attribute has
        // somewhere to go - but only when there is actually room for the magic
        // and at least one entry, or a 128-byte inode would be told it has an
        // area it cannot hold.
        if record.len() >= 130 && le16(record, 128) == 0 && record.len() >= 128 + 4 + 16 {
            let room = (record.len() - 128).min(32);
            set16(record, 128, room as u16);
        }
        if self.entries.is_empty() {
            // An inode with no attributes has no xattr area at all: zero the
            // magic so a reader does not walk stale entries from an earlier
            // incarnation. The rest of the area need not be wiped - the inode
            // checksum is recomputed by the driver over whatever is here.
            if let Some(at) = area_start(record) {
                set32(record, at, 0);
            }
            return true;
        }
        let Some(start) = area_start(record) else {
            return false;
        };
        let n = self.entries.len();
        if n == 0 {
            return true;
        }
        // Lay the entry headers out from `start + 4`; values will be packed
        // backward from the record's end. Plan both first so a failure leaves
        // the caller's record untouched.
        let mut header_size = 4usize;
        let mut planned: alloc::vec::Vec<(usize, &[u8], usize)> = alloc::vec::Vec::new();
        for (full, value) in &self.entries {
            let suffix = full.strip_prefix("user.").unwrap_or(full);
            let name = suffix.as_bytes();
            if name.is_empty() || name.len() > 255 {
                return false;
            }
            let entry_at = start + header_size;
            header_size += 16 + ((name.len() + 3) & !3);
            planned.push((entry_at, name, value.len()));
        }
        let mut value_cursor = record.len();
        let mut positions: alloc::vec::Vec<usize> = alloc::vec::Vec::new();
        for (_, _, vlen) in &planned {
            value_cursor = match value_cursor.checked_sub(*vlen) {
                Some(at) => at,
                None => return false,
            };
            positions.push(value_cursor);
            // Values are four-byte aligned in ext4's layout too; rounding the
            // next cursor down keeps each value's start aligned for the common
            // case without changing the byte positions we just chose.
            value_cursor &= !3;
        }
        // The value area must not overlap the entry headers.
        if value_cursor < start + header_size {
            return false;
        }
        set32(record, start, XATTR_MAGIC);
        for (i, ((entry_at, name, vlen), value_at)) in
            planned.iter().zip(positions.iter()).enumerate()
        {
            let _ = i;
            record[*entry_at] = name.len() as u8;
            record[*entry_at + 1] = NAME_INDEX_USER;
            // e_value_offs is relative to the entry's own start in the layout
            // the probe recorded (164 + 0x54 = 248).
            let off = match value_at.checked_sub(*entry_at) {
                Some(off) => off,
                None => return false,
            };
            if off > u16::MAX as usize {
                return false;
            }
            set16(record, *entry_at + 2, off as u16);
            set32(record, *entry_at + 4, 0); // e_value_block: none in-inode
            set32(record, *entry_at + 8, *vlen as u32);
            set32(record, *entry_at + 12, 0); // hash: not used by this kernel
            let name_at = *entry_at + 16;
            record[name_at..name_at + name.len()].copy_from_slice(name);
            record[*value_at..*value_at + *vlen].copy_from_slice(&self.entries[i].1);
        }
        // Terminate the list after the last entry.
        let terminator = start + header_size;
        if terminator < record.len() {
            record[terminator] = 0;
        }
        true
    }
}

#[cfg(all(test, not(target_os = "none")))]
mod write_tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    #[test]
    fn attributes_round_trip_through_an_inode_record() {
        let mut rec = [0u8; 256];
        set16(&mut rec, 128, 32); // a 256-byte inode's extra area
        let attrs = Attributes {
            entries: vec![
                ("user.test".to_string(), b"hello".to_vec()),
                ("user.second".to_string(), b"a longer value".to_vec()),
            ],
        };
        assert!(attrs.store_into(&mut rec));
        assert!(has_area(&rec));
        let back = Attributes::from_record(&rec);
        assert_eq!(back, attrs);
        let (_, value) = find(&rec, b"test").expect("the first attribute");
        assert_eq!(value, b"hello");
    }

    #[test]
    fn removing_the_last_attribute_removes_the_area() {
        let mut rec = [0u8; 256];
        set16(&mut rec, 128, 32);
        let attrs = Attributes {
            entries: vec![("user.test".to_string(), b"hello".to_vec())],
        };
        assert!(attrs.store_into(&mut rec));
        assert!(has_area(&rec));
        assert!(Attributes::default().store_into(&mut rec));
        assert!(!has_area(&rec));
        assert!(Attributes::from_record(&rec).entries.is_empty());
    }

    #[test]
    fn a_value_area_that_cannot_fit_is_refused_not_truncated() {
        let mut rec = [0u8; 256];
        set16(&mut rec, 128, 32);
        let attrs = Attributes {
            entries: vec![("user.big".to_string(), vec![0x5a; 200])],
        };
        assert!(!attrs.store_into(&mut rec));
        assert!(!has_area(&rec), "a refused write leaves no half-built area");
    }
}
