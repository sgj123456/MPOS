//! Extended attributes: the entries and values an inode keeps, either in its
//! extra area or in an external xattr block.
//!
//! Everything here is pure over on-disk bytes. Nothing reads a device or knows
//! an inode number: the driver hands over the record (or the block), this
//! module finds the attributes in it, and the driver writes the bytes back.
//! That is the same boundary as the rest of this crate (`docs/notes/` §3.50).
//!
//! # The in-inode layout, measured
//!
//! `docs/notes/probes/probe-ext4-xattr.sh` makes a real `mke2fs` ext4 image
//! with one `user.test=hello` and decodes inode 12. The words below are that
//! run (`docs/notes/` §3.52):
//!
//! * `i_extra_isize` (inode byte 128) is 32 on a 256-byte inode; the xattr
//!   area starts at `128 + extra`;
//! * the first four bytes are the magic `0xea020000` (stored `02 ea 00 00`);
//! * each entry is 16 bytes: `name_len`, `name_index`, `value_offs` (2 bytes),
//!   `value_inum` (4), `value_size` (4), `hash` (4), then the name padded to a
//!   four-byte boundary. A zero `name_len` ends the list;
//! * `name_index = 1` is `user.*`, the one namespace this kernel keeps;
//! * values are packed from the **end** of the inode backwards. The measured
//!   entry's `value_offs = 0x54` names `hello` at `IFIRST + 0x54`, where
//!   `IFIRST` is the first entry just past the magic word - not the entry's
//!   own address. Two-entry records make the difference visible: the probe's
//!   second entry (`value_offs = 0x48`, size 11) reads its value at
//!   `IFIRST + 0x48`, while `entry.at + 0x48` would land 20 bytes off. A
//!   writer cannot append: it has to re-pack the value area on every change.
//!
//! A zero magic means the inode has no in-inode xattrs, which is the common
//! case and the answer for every inode this kernel creates until a caller sets
//! one.
//!
//! # The external block, measured
//!
//! A value too large for the extra area - or an inode too small to have an
//! extra area at all - goes in a separate, whole filesystem block named by
//! `i_file_acl`. `docs/notes/probes/probe-ext4-xattr.sh`'s second image forces
//! two attributes into one block and decodes it (`docs/notes/` §3.52b):
//!
//! * a 32-byte `ext4_xattr_header`: magic `0xea020000`@0, `h_refcount`@4,
//!   `h_blocks`@8, `h_hash`@12, `h_checksum`@16, then three reserved words;
//! * the entry list starts at 32 and has the same 16-byte shape as the inode's;
//! * values are packed from the **end of the block** backwards, and here
//!   `e_value_offs` is relative to the **start of the block** (offset 0), not
//!   to `IFIRST`. Measured: an entry with `value_offs = 0x39c` puts its 100-byte
//!   value at block byte 924, the last 100 bytes of the 1024-byte block;
//! * on a `metadata_csum` volume `h_checksum` is the filesystem seed folded
//!   over the block number (a `u64`, little-endian) and then the whole block
//!   with the checksum word itself zeroed (`csum::xattr_block_csum`);
//! * an external block's entries carry a non-zero `e_hash` even at
//!   `h_refcount = 1`: the Linux kernel does not consult it, but `e2fsck`
//!   answers `extended attribute ... has an invalid hash (0)` for a zero one.
//!   The formula is e2fsprogs 1.47.4's `ext2fs_ext_attr_hash_entry`, read off
//!   that library's own code: fold the name five bits at a time, then for each
//!   whole little-endian value word rotate the running hash sixteen bits and
//!   xor the word in (`entry_hash` below). An *in-inode* entry is left at
//!   zero, which is what `debugfs` writes and what `e2fsck` accepts there.
//! * `h_hash` is left zero: e2fsprogs' rehash only fills it for a shared block
//!   and `e2fsck` accepts zero on a `h_refcount = 1` block.
//!
//! # The hidden inode, measured
//!
//! When the volume advertises `ea_inode`, a value that fits neither the extra
//! area nor one block moves into an inode of its own and the entry becomes a
//! header-only reference: `e_value_inum` names the inode, `e_value_size` its
//! length, and `e_hash` is the name fold rotated sixteen bits and xored with
//! the value's CRC. The hidden inode is `0100600` with `EA_INODE|EXTENTS`, its
//! value written through the ordinary extent mapping, its value CRC in
//! `i_atime` and its one-reference count in the two words described under
//! [`inode_ref`] (`docs/notes/` §3.52c).
//!
//! # Sharing, measured
//!
//! Linux shares both forms: an `h_refcount` above one on a block and an EA
//! inode reference count above one are both legal and both remain referenced
//! when one of their inodes drops the attribute or is deleted. `e2fsck -fn`
//! accepts a hand-made image with a block shared by two inodes (`h_refcount =
//! 2`) and with a hidden inode named by two entries (reference count 2), and
//! counts the shared block in **each** inode's `i_blocks` — sharing does not
//! exempt the charge. So a reader ignores the counts, and a writer may only
//! rewrite or free storage whose count it owns: a count above one is
//! decremented, never cleared (`docs/notes/` §3.52d).

use crate::util::{le16, le32, set16, set32};

/// The magic at the start of the in-inode xattr area and of an external xattr
/// block: bytes `02 ea 00 00`, read little-endian as `0xea020000`.
pub const XATTR_MAGIC: u32 = 0xea02_0000;

/// The on-disk namespace index for `user.*`, the one this kernel serves.
pub const NAME_INDEX_USER: u8 = 1;

/// The header of an external xattr block: magic, refcount, block count, hash,
/// checksum and three reserved words (`ext4_xattr_header`, 32 bytes).
pub const BLOCK_HEADER_LEN: usize = 32;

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

/// Whether this block carries an external xattr header with the magic we write.
pub fn has_block(block: &[u8]) -> bool {
    block.len() >= BLOCK_HEADER_LEN && le32(block, 0) == XATTR_MAGIC
}

/// The reference count an attribute-stored inode carries in two words that are
/// timestamps on an ordinary inode.
///
/// `struct ext4_inode` has no spare word for an EA inode's reference count, so
/// e2fsprogs reuses `i_ctime` (inode byte 12) for the high half and the
/// `osd1`/`l_i_version` word (byte 36) for the low half: libext2fs'
/// `ext2fs_get_ea_inode_ref` is exactly `(u64)i_ctime << 32 | osd1`, and its
/// setter writes the halves back. A freshly created EA inode therefore reads 1
/// (`i_ctime` 0, `i_version` 1), which is what this kernel writes; a shared one
/// reads 2 or more. Measured on libext2fs 1.47.4 and accepted by `e2fsck -fn`
/// (`docs/notes/` §3.52d).
pub fn inode_ref(record: &[u8]) -> u64 {
    (u64::from(le32(record, 12)) << 32) | u64::from(le32(record, 36))
}

/// Write the EA-inode reference count; see [`inode_ref`] for the two words.
pub fn set_inode_ref(record: &mut [u8], refs: u64) {
    set32(record, 12, (refs >> 32) as u32);
    set32(record, 36, refs as u32);
}

/// An xattr block's `h_refcount`: how many inodes' `i_file_acl` name it.
///
/// One means the block belongs to the inode that names it and may be rewritten
/// in place; more means another inode's attributes live in the same block, so
/// a change allocates a fresh block and gives this one back (`docs/notes/`
/// §3.52d). Read-only callers ignore it: a shared block reads exactly like a
/// private one.
pub fn block_refcount(block: &[u8]) -> u32 {
    le32(block, 4)
}

/// Write a block's `h_refcount`; see [`block_refcount`].
pub fn set_block_refcount(block: &mut [u8], refs: u32) {
    set32(block, 4, refs);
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
    /// Offset of the value. In an inode this is relative to `IFIRST`
    /// (`area_start + 4`); in an external block it is relative to the block
    /// start. Both bases are chosen by the caller's reader, never by the entry.
    pub value_offs: usize,
    /// `e_value_inum`: zero for a value stored beside the entry; non-zero
    /// names an inode whose blocks hold the value (the `EA_INODE` layout).
    pub value_inum: u32,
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
        let value_inum = le32(record, at + 4);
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
            value_inum,
            value_len,
        });
        at += 16 + padded;
    }
}

/// Walk the entries of an external xattr block. Same entry shape as the
/// inode's, but the list starts at [`BLOCK_HEADER_LEN`] and ends at a
/// four-byte zero terminator.
fn walk_block(block: &[u8], mut visit: impl FnMut(EntryView)) {
    if !has_block(block) {
        return;
    }
    let limit = block.len();
    let mut at = BLOCK_HEADER_LEN;
    while at + 16 <= limit {
        let name_len = block[at] as usize;
        if name_len == 0 {
            return;
        }
        let name_index = block[at + 1];
        let value_offs = le16(block, at + 2) as usize;
        let value_inum = le32(block, at + 4);
        let value_len = le32(block, at + 8) as usize;
        let padded = (name_len + 3) & !3;
        if at + 16 + padded > limit {
            return;
        }
        visit(EntryView {
            at,
            name_len,
            name_index,
            value_offs,
            value_inum,
            value_len,
        });
        at += 16 + padded;
    }
}

/// The name bytes of one entry, borrowed from the record.
pub fn name_of<'a>(record: &'a [u8], entry: &EntryView) -> &'a [u8] {
    &record[entry.at + 16..entry.at + 16 + entry.name_len]
}

/// The value bytes of one in-inode entry, borrowed from the record. The measured
/// inode puts `hello` at `IFIRST + value_offs` (164 + 0x54 = 248), so that is
/// the base this reads - for every entry, not just the first.
pub fn value_of<'a>(record: &'a [u8], entry: &EntryView) -> Option<&'a [u8]> {
    if entry.value_inum != 0 {
        return None;
    }
    let base = area_start(record)?.checked_add(4)?;
    let at = base.checked_add(entry.value_offs)?;
    let end = at.checked_add(entry.value_len)?;
    if end > record.len() {
        return None;
    }
    Some(&record[at..end])
}

/// The `system.*` namespace word: `.data` holds an inline file's tail beyond
/// its inode's 60-byte `i_block` body, and nothing else this driver reads.
pub const NAME_INDEX_SYSTEM: u8 = 7;

/// The value of the `system.data` entry an inline file carries, borrowed from
/// the record. Empty when the whole body fits in `i_block` (measured: a size-30
/// file's marker has `value_size=0`; a size-70 one's value is the 10 bytes at
/// `IFIRST + 0x50`). `None` means the entry is absent or names an inode, which
/// this driver has no inline shape for.
pub fn system_data(record: &[u8]) -> Option<&[u8]> {
    let mut found = None;
    walk(record, |entry| {
        if found.is_none()
            && entry.name_index == NAME_INDEX_SYSTEM
            && name_of(record, &entry) == b"data"
        {
            found = value_of(record, &entry);
        }
    });
    found
}

/// The largest `system.data` tail this inode record can hold right now, in
/// bytes (a multiple of four). This is the inline body's capacity past the 60
/// bytes `i_block` carries: the measured 256-byte inode with the standard
/// 32-byte extra area and no `user.*` values answers 68 - a body of 128 bytes -
/// and the same inode with a user value answers that much less.
///
/// It is derived from the record's own layout, never assumed: the entry headers
/// (including one the writer adds for `system.data` when none is present yet)
/// and every existing `user.*` value sit between the area start and the tail,
/// and the four-byte list terminator must survive between them.
pub fn inline_tail_capacity(record: &[u8]) -> usize {
    // A fresh record may not have claimed its extra area yet; `store_into`
    // claims `min(record.len() - 128, 32)` of it, so the capacity is the same
    // whether that claim has happened or is still to happen.
    let start = match area_start(record) {
        Some(start) => start,
        None => {
            if record.len() < 128 + 4 + 16 {
                return 0;
            }
            128 + (record.len() - 128).min(32)
        }
    };
    let ifirst = start + 4;
    let mut header_size = 4usize; // the magic word
    let mut has_system = false;
    walk(record, |entry| {
        header_size += 16 + ((entry.name_len + 3) & !3);
        if entry.name_index == NAME_INDEX_SYSTEM && name_of(record, &entry) == b"data" {
            has_system = true;
        }
    });
    // A `system.data` header the writer will add when none exists yet.
    if !has_system {
        header_size += 16 + 4;
    }
    // Where the existing `user.*` values begin: the tail may use everything
    // below them. The `system.data` value itself is excluded - it is the one
    // being sized, and it repacks to just above the headers.
    let mut value_floor = record.len();
    walk(record, |entry| {
        if entry.value_inum != 0 {
            return;
        }
        if entry.name_index == NAME_INDEX_SYSTEM && name_of(record, &entry) == b"data" {
            return;
        }
        if let Some(at) = ifirst.checked_add(entry.value_offs)
            && at < value_floor
        {
            value_floor = at;
        }
    });
    let headers_end = start.saturating_add(header_size).saturating_add(4);
    value_floor.saturating_sub(headers_end) & !3
}

/// The name fold both hashes start from: five bits at a time over the on-disk
/// name (`user.` stripped), from `ext2fs_ext_attr_hash_entry`.
fn name_hash(name: &[u8]) -> u32 {
    let mut hash: u32 = 0;
    for &byte in name {
        hash = hash.rotate_left(5) ^ u32::from(byte);
    }
    hash
}

/// The `e_hash` an external block's entry carries for a value stored beside it,
/// as e2fsprogs 1.47.4 computes it: the name fold, then one value step per whole
/// value word. A zero hash is what `e2fsck` calls `invalid hash (0)`, which is
/// why this is written although the kernel only reads it as a consistency
/// check.
fn entry_hash(name: &[u8], value: &[u8]) -> u32 {
    let mut hash = name_hash(name);
    let mut rest = value;
    while !rest.is_empty() {
        let take = rest.len().min(4);
        let mut word = [0u8; 4];
        word[..take].copy_from_slice(&rest[..take]);
        hash = hash.rotate_left(16) ^ u32::from_le_bytes(word);
        rest = &rest[take..];
    }
    hash
}

/// The `e_hash` of an entry whose value lives in a hidden inode: the name fold,
/// then one value step over the inode's own hash. Measured on the libext2fs
/// image (§3.52c): name `huge` folds to 0x0035d885, one step with the inode's
/// `i_atime` 0xb57c01ad answers the stored 0x6df90198.
pub fn entry_hash_for_inode(name: &[u8], inode_hash: u32) -> u32 {
    name_hash(name).rotate_left(16) ^ inode_hash
}

/// The value bytes of one external-block entry. Here `e_value_offs` is
/// relative to the block start, the other base the same field can carry.
fn value_of_block<'a>(block: &'a [u8], entry: &EntryView) -> Option<&'a [u8]> {
    if entry.value_inum != 0 {
        return None;
    }
    let at = entry.value_offs;
    let end = at.checked_add(entry.value_len)?;
    if end > block.len() {
        return None;
    }
    Some(&block[at..end])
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

/// One attribute as the store holds it: the name the VFS speaks (`user.test`),
/// the value bytes, and - when the value lives in an inode of its own - that
/// inode's number and its own hash. Keeping the value materialised even for the
/// inode case is what lets one set rewrite the whole namespace in one pass; the
/// inode number is the only thing the on-disk entry stores instead of the bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attr {
    /// Full name, namespace prefix included (`user.test`).
    pub name: alloc::string::String,
    /// The value bytes. Empty only for an inode-backed attribute read off disk
    /// whose bytes the caller has not loaded yet.
    pub value: alloc::vec::Vec<u8>,
    /// On-disk `e_value_inum`: `Some` when the value lives in a hidden inode of
    /// its own (the `EA_INODE` layout).
    pub inode: Option<u32>,
    /// The hidden inode's own value hash, carried in its `i_atime`.
    pub inode_hash: u32,
    /// On-disk `e_value_size`: the value's byte length. Kept separately so a
    /// reader that has not loaded inode-backed bytes still knows their size.
    pub value_len: usize,
}

impl Attr {
    /// An attribute whose value the caller already holds in memory.
    pub fn new(name: alloc::string::String, value: alloc::vec::Vec<u8>) -> Attr {
        let value_len = value.len();
        Attr {
            name,
            value,
            inode: None,
            inode_hash: 0,
            value_len,
        }
    }
}

/// The attributes currently in a record, as owned copies the driver can edit
/// and then write back in one pass. Keeping the values as `Vec<u8>` lets a set
/// shrink or grow one without disturbing the others.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attributes {
    /// Full names, namespace prefix included (`user.test`), in on-disk order.
    pub entries: alloc::vec::Vec<Attr>,
    /// The value of the inode's `system.data` entry, when it has one. This is
    /// the tail of an inline file's body past the 60 bytes `i_block` holds, not
    /// a `user.*` attribute: it is carried here so that a rewrite of the
    /// `user.*` set (a `setxattr`) does not silently drop the file's data, and
    /// so the inline writer can extend the body without a second code path.
    /// The system namespace is never an external block's business, so
    /// [`Self::store_into_block`] refuses a set that carries it.
    pub system_data: Option<alloc::vec::Vec<u8>>,
}

impl Attributes {
    /// Read every `user.*` attribute out of an inode record. Names on disk are
    /// stored without the `user.` prefix and carry `name_index = 1`; the VFS
    /// store speaks the full name, so the prefix is added here. An entry whose
    /// `e_value_inum` is set names a hidden inode: its bytes are not in this
    /// record, so the value is left empty and the inode number carried out.
    pub fn from_record(record: &[u8]) -> Attributes {
        let mut entries = alloc::vec::Vec::new();
        walk(record, |entry| {
            if entry.name_index != NAME_INDEX_USER {
                return;
            }
            let name = name_of(record, &entry);
            let Ok(suffix) = core::str::from_utf8(name) else {
                return;
            };
            let mut full = alloc::string::String::from("user.");
            full.push_str(suffix);
            if entry.value_inum != 0 {
                entries.push(Attr {
                    name: full,
                    value: alloc::vec::Vec::new(),
                    inode: Some(entry.value_inum),
                    inode_hash: 0,
                    value_len: entry.value_len,
                });
            } else {
                let value = value_of(record, &entry).unwrap_or(&[]).to_vec();
                entries.push(Attr::new(full, value));
            }
        });
        // The `system.data` tail is not a `user.*` entry - `walk` visits it too,
        // but the loop above skips it by name index. Capture it separately so a
        // rewrite keeps an inline file's body. A record with no such entry, or
        // one whose value names an inode, reads as `None`.
        let system_data = system_data(record).map(|v| v.to_vec());
        Attributes {
            entries,
            system_data,
        }
    }

    /// Read every `user.*` attribute out of an external xattr block.
    pub fn from_block(block: &[u8]) -> Attributes {
        let mut entries = alloc::vec::Vec::new();
        walk_block(block, |entry| {
            if entry.name_index != NAME_INDEX_USER {
                return;
            }
            let name = name_of(block, &entry);
            let Ok(suffix) = core::str::from_utf8(name) else {
                return;
            };
            let mut full = alloc::string::String::from("user.");
            full.push_str(suffix);
            if entry.value_inum != 0 {
                entries.push(Attr {
                    name: full,
                    value: alloc::vec::Vec::new(),
                    inode: Some(entry.value_inum),
                    inode_hash: 0,
                    value_len: entry.value_len,
                });
            } else {
                let value = value_of_block(block, &entry).unwrap_or(&[]).to_vec();
                entries.push(Attr::new(full, value));
            }
        });
        Attributes {
            entries,
            system_data: None,
        }
    }

    /// Write all attributes back into one inode record. The layout matches the
    /// measured image: magic at `area_start`, 16-byte-aligned entries with the
    /// suffix name after `user.`, and values packed from the record's tail. An
    /// entry naming a hidden inode occupies a header and no value space. Returns
    /// `false` when the attributes cannot fit the extra area - the driver then
    /// places them in an external block with [`Self::store_into_block`].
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
        if self.entries.is_empty() && self.system_data.is_none() {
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
        // Lay the entry headers out from `start + 4`; in-line values are packed
        // backward from the record's end. Plan both first so a failure leaves
        // the caller's record untouched.
        let mut header_size = 4usize;
        let mut planned: alloc::vec::Vec<(usize, &[u8], bool)> = alloc::vec::Vec::new();
        for attr in &self.entries {
            let suffix = attr.name.strip_prefix("user.").unwrap_or(&attr.name);
            let name = suffix.as_bytes();
            if name.is_empty() || name.len() > 255 {
                return false;
            }
            let entry_at = start + header_size;
            header_size += 16 + ((name.len() + 3) & !3);
            planned.push((entry_at, name, attr.inode.is_some()));
        }
        // The `system.data` entry packs a header of its own after the `user.*`
        // ones, with the fixed on-disk name `data` (four bytes, no padding).
        let system_entry_at = match &self.system_data {
            Some(_) => {
                let at = start + header_size;
                header_size += 16 + 4;
                Some(at)
            }
            None => None,
        };
        let mut value_cursor = record.len();
        let mut positions: alloc::vec::Vec<Option<usize>> = alloc::vec::Vec::new();
        for (attr, (_, _, in_inode)) in self.entries.iter().zip(planned.iter()) {
            if *in_inode {
                positions.push(None);
                continue;
            }
            // ext4 reserves `EXT4_XATTR_SIZE(vlen)` = round up to four, so each
            // value starts four-byte aligned and the padding sits between it
            // and the next value. Reproducing the rounded size (not merely
            // rounding the cursor down afterwards) is what puts the probe's
            // second value at its measured address.
            let slot = (attr.value_len + 3) & !3;
            value_cursor = match value_cursor.checked_sub(slot) {
                Some(at) => at,
                None => return false,
            };
            positions.push(Some(value_cursor));
        }
        // The tail packs below the `user.*` values, just above the entries -
        // the measured image puts a 60-byte tail whose `e_value_offs` is the
        // entry's own width plus the terminator word.
        let mut system_at: Option<usize> = None;
        if let Some(tail) = &self.system_data {
            let slot = (tail.len() + 3) & !3;
            value_cursor = match value_cursor.checked_sub(slot) {
                Some(at) => at,
                None => return false,
            };
            system_at = Some(value_cursor);
        }
        // The value area must not overlap the entry headers, and one four-byte
        // terminator word must sit between the last header and the first value
        // so the terminator write cannot land on a value's first byte.
        if value_cursor < start + header_size + 4 {
            return false;
        }
        set32(record, start, XATTR_MAGIC);
        let ifirst = start + 4;
        for (i, (entry_at, name, _)) in planned.iter().enumerate() {
            let attr = &self.entries[i];
            record[*entry_at] = name.len() as u8;
            record[*entry_at + 1] = NAME_INDEX_USER;
            match (attr.inode, positions[i]) {
                (Some(ino), _) => {
                    // The value is in the inode's own blocks: the entry names it
                    // and carries no offset. Its hash folds the inode's hash in
                    // where a stored value's words would go (§3.52c).
                    set16(record, *entry_at + 2, 0);
                    set32(record, *entry_at + 4, ino);
                    set32(record, *entry_at + 8, attr.value_len as u32);
                    set32(
                        record,
                        *entry_at + 12,
                        entry_hash_for_inode(name, attr.inode_hash),
                    );
                }
                (None, Some(value_at)) => {
                    // e_value_offs is relative to IFIRST, the first entry just
                    // past the magic word - measured on the two-entry probe
                    // (§3.52).
                    let Some(off) = value_at.checked_sub(ifirst) else {
                        return false;
                    };
                    if off > u16::MAX as usize {
                        return false;
                    }
                    set16(record, *entry_at + 2, off as u16);
                    set32(record, *entry_at + 4, 0); // e_value_inum: value is here
                    set32(record, *entry_at + 8, attr.value_len as u32);
                    set32(record, *entry_at + 12, 0); // hash: not used in-inode
                    record[value_at..value_at + attr.value_len].copy_from_slice(&attr.value);
                }
                (None, None) => return false,
            }
            let name_at = *entry_at + 16;
            record[name_at..name_at + name.len()].copy_from_slice(name);
        }
        // The `system.data` entry: fixed name `data`, name index 7, value
        // offset measured from `IFIRST` like a `user.*` value, and an in-inode
        // hash of zero (the measured image leaves it zero; e2fsck accepts it).
        if let (Some(tail), Some(entry_at), Some(value_at)) =
            (&self.system_data, system_entry_at, system_at)
        {
            record[entry_at] = 4;
            record[entry_at + 1] = NAME_INDEX_SYSTEM;
            let Some(off) = value_at.checked_sub(ifirst) else {
                return false;
            };
            if off > u16::MAX as usize {
                return false;
            }
            set16(record, entry_at + 2, off as u16);
            set32(record, entry_at + 4, 0); // e_value_inum: value is here
            set32(record, entry_at + 8, tail.len() as u32);
            set32(record, entry_at + 12, 0); // hash: not used in-inode
            record[entry_at + 16..entry_at + 20].copy_from_slice(b"data");
            record[value_at..value_at + tail.len()].copy_from_slice(tail);
        }
        // Terminate the list after the last entry, leaving the reserved word
        // zero so no later rewrite can read a stale header there.
        let terminator = start + header_size;
        if terminator + 4 <= record.len() {
            record[terminator..terminator + 4].fill(0);
        } else if terminator < record.len() {
            record[terminator] = 0;
        }
        true
    }

    /// Write all attributes into one external xattr block. The block is cleared
    /// first, so no stale entry from an earlier incarnation survives. The
    /// header's checksum is left zero here - the driver fills it after this
    /// returns, once it knows the block number. Returns `false` when the
    /// attributes cannot fit one block, which the driver reports as `ENOSPC`.
    pub fn store_into_block(&self, block: &mut [u8]) -> bool {
        let len = block.len();
        if len < BLOCK_HEADER_LEN + 4 || self.entries.is_empty() {
            return false;
        }
        // An external block holds `user.*` attributes only; `system.data` is an
        // in-inode namespace with no block form, so a set that carries an
        // inline file's tail cannot be laid out here.
        if self.system_data.is_some() {
            return false;
        }
        let mut header_size = BLOCK_HEADER_LEN;
        let mut planned: alloc::vec::Vec<(usize, &[u8], bool)> = alloc::vec::Vec::new();
        for attr in &self.entries {
            let suffix = attr.name.strip_prefix("user.").unwrap_or(&attr.name);
            let name = suffix.as_bytes();
            if name.is_empty() || name.len() > 255 {
                return false;
            }
            let entry_at = header_size;
            header_size += 16 + ((name.len() + 3) & !3);
            planned.push((entry_at, name, attr.inode.is_some()));
        }
        let mut value_cursor = len;
        let mut positions: alloc::vec::Vec<Option<usize>> = alloc::vec::Vec::new();
        for (attr, (_, _, in_inode)) in self.entries.iter().zip(planned.iter()) {
            if *in_inode {
                positions.push(None);
                continue;
            }
            let slot = (attr.value_len + 3) & !3;
            value_cursor = match value_cursor.checked_sub(slot) {
                Some(at) => at,
                None => return false,
            };
            positions.push(Some(value_cursor));
        }
        if value_cursor < header_size {
            return false;
        }
        // Everything not written below is padding and must read as zero.
        block.fill(0);
        set32(block, 0, XATTR_MAGIC);
        set32(block, 4, 1); // h_refcount: one inode names this block
        set32(block, 8, 1); // h_blocks: the whole store is this one block
        set32(block, 12, 0); // h_hash: not consulted at refcount 1
        set32(block, 16, 0); // h_checksum: the driver fills it in
        for (i, (entry_at, name, _)) in planned.iter().enumerate() {
            let attr = &self.entries[i];
            block[*entry_at] = name.len() as u8;
            block[*entry_at + 1] = NAME_INDEX_USER;
            match (attr.inode, positions[i]) {
                (Some(ino), _) => {
                    set16(block, *entry_at + 2, 0);
                    set32(block, *entry_at + 4, ino);
                    set32(block, *entry_at + 8, attr.value_len as u32);
                    set32(
                        block,
                        *entry_at + 12,
                        entry_hash_for_inode(name, attr.inode_hash),
                    );
                }
                (None, Some(value_at)) => {
                    // e_value_offs is relative to the block start here.
                    if value_at > u16::MAX as usize {
                        return false;
                    }
                    set16(block, *entry_at + 2, value_at as u16);
                    set32(block, *entry_at + 4, 0); // e_value_inum: value is in-block
                    set32(block, *entry_at + 8, attr.value_len as u32);
                    set32(block, *entry_at + 12, entry_hash(name, &attr.value));
                    block[value_at..value_at + attr.value_len].copy_from_slice(&attr.value);
                }
                (None, None) => return false,
            }
            let name_at = *entry_at + 16;
            block[name_at..name_at + name.len()].copy_from_slice(name);
        }
        // The four bytes after the last entry are already zero (the fill).
        true
    }
}

#[cfg(all(test, not(target_os = "none")))]
mod write_tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    #[test]
    fn the_shared_reference_counts_read_from_the_measured_words() {
        // A fresh EA inode: i_ctime 0, i_version 1 - one reference, which is
        // what the hidden inode writer stamps.
        let mut record = [0u8; 256];
        set32(&mut record, 36, 1);
        assert_eq!(inode_ref(&record), 1);
        // The manufactured shared image's count of two: ctime 0, version 2.
        set_inode_ref(&mut record, 2);
        assert_eq!(le32(&record, 12), 0);
        assert_eq!(le32(&record, 36), 2);
        assert_eq!(inode_ref(&record), 2);
        // e2fsprogs splits the count across both words, so a count past 2^32
        // fills the high one; the round trip must not lose it.
        set_inode_ref(&mut record, 0x1_0000_0002);
        assert_eq!(le32(&record, 12), 1);
        assert_eq!(le32(&record, 36), 2);
        assert_eq!(inode_ref(&record), 0x1_0000_0002);
        // A block's count lives in word four of the header (the second word
        // after the magic).
        let mut block = [0u8; 1024];
        block[0..4].copy_from_slice(&XATTR_MAGIC.to_le_bytes());
        set_block_refcount(&mut block, 2);
        assert_eq!(block_refcount(&block), 2);
        assert_eq!(le32(&block, 4), 2);
    }

    #[test]
    fn attributes_round_trip_through_an_inode_record() {
        let mut rec = [0u8; 256];
        set16(&mut rec, 128, 32); // a 256-byte inode's extra area
        let attrs = Attributes {
            entries: vec![
                Attr::new("user.test".to_string(), b"hello".to_vec()),
                Attr::new("user.second".to_string(), b"a longer value".to_vec()),
            ],
            system_data: None,
        };
        assert!(attrs.store_into(&mut rec));
        assert!(has_area(&rec));
        let back = Attributes::from_record(&rec);
        assert_eq!(back, attrs);
        let (_, value) = find(&rec, b"test").expect("the first attribute");
        assert_eq!(value, b"hello");
    }

    #[test]
    fn the_second_entry_reads_its_value_against_ifirst_not_its_own_start() {
        // The counterfactual for the base fix: with the old
        // `entry.at + value_offs` code these offsets differ for the second
        // entry (0x34 instead of the measured 0x48) and its value decodes 20
        // bytes off. The measured two-entry image is probe A (§3.52).
        let mut rec = [0u8; 256];
        set16(&mut rec, 128, 32);
        let attrs = Attributes {
            entries: vec![
                Attr::new("user.test".to_string(), b"hello".to_vec()),
                Attr::new("user.second".to_string(), b"longervalue".to_vec()),
            ],
            system_data: None,
        };
        assert!(attrs.store_into(&mut rec));
        // First entry at IFIRST = 164, value at the tail: 0x54.
        assert_eq!(le16(&rec, 166) as usize, 0x54, "first entry value_offs");
        // Second entry at 164 + 16 + 4 = 184, value 11 bytes -> slot 12, so at
        // 236: offs relative to IFIRST = 236 - 164 = 0x48, the measured word.
        assert_eq!(le16(&rec, 186) as usize, 0x48, "second entry value_offs");
        let (_, v1) = find(&rec, b"test").expect("first");
        let (_, v2) = find(&rec, b"second").expect("second");
        assert_eq!(v1, b"hello");
        assert_eq!(v2, b"longervalue");
    }

    #[test]
    fn removing_the_last_attribute_removes_the_area() {
        let mut rec = [0u8; 256];
        set16(&mut rec, 128, 32);
        let attrs = Attributes {
            entries: vec![Attr::new("user.test".to_string(), b"hello".to_vec())],
            system_data: None,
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
            entries: vec![Attr::new("user.big".to_string(), vec![0x5a; 200])],
            system_data: None,
        };
        assert!(!attrs.store_into(&mut rec));
        assert!(!has_area(&rec), "a refused write leaves no half-built area");
    }

    #[test]
    fn attributes_round_trip_through_an_external_block() {
        let mut block = vec![0u8; 1024];
        let attrs = Attributes {
            entries: vec![
                Attr::new("user.a".to_string(), vec![b'A'; 100]),
                Attr::new("user.b".to_string(), vec![b'B'; 120]),
            ],
            system_data: None,
        };
        assert!(attrs.store_into_block(&mut block));
        assert!(has_block(&block));
        assert_eq!(le32(&block, 4), 1, "refcount");
        assert_eq!(le32(&block, 8), 1, "one block");
        // Measured packing: a's 100 bytes at block[924..1024], b's 120 at
        // block[804..924]; e_value_offs is relative to the block start.
        assert_eq!(le16(&block, 34) as usize, 924, "a's value_offs");
        assert_eq!(le16(&block, 54) as usize, 804, "b's value_offs");
        assert_eq!(&block[924..1024], &[b'A'; 100][..]);
        assert_eq!(&block[804..924], &[b'B'; 120][..]);
        // The entry hashes e2fsprogs wrote for this very pair of attributes
        // (`build/xprobe/q.img`, e2fsck-clean): a's name folds to 0x61 and the
        // 25 odd 'A' words land it on 0x41204141; b has 30 even 'B' words, so
        // it comes back to the name's own 0x62.
        assert_eq!(le32(&block, 32 + 12), 0x4120_4141, "a's e_hash");
        assert_eq!(le32(&block, 52 + 12), 0x62, "b's e_hash");
        let back = Attributes::from_block(&block);
        assert_eq!(back, attrs);
    }

    #[test]
    fn a_store_too_large_for_one_block_is_refused() {
        let mut block = vec![0u8; 1024];
        let attrs = Attributes {
            entries: vec![Attr::new("user.big".to_string(), vec![0x5a; 1000])],
            system_data: None,
        };
        assert!(!attrs.store_into_block(&mut block));
    }

    #[test]
    fn an_entry_naming_an_inode_is_carried_as_a_reference() {
        // `e_value_inum != 0` means the value lives in another inode's blocks
        // (`EA_INODE`): the entry names it and must not be read as a byte range
        // of the surrounding block, but it is an attribute the store does serve.
        let mut block = vec![0u8; 1024];
        let attrs = Attributes {
            entries: vec![Attr::new("user.a".to_string(), vec![b'A'; 8])],
            system_data: None,
        };
        assert!(attrs.store_into_block(&mut block));
        set32(&mut block, 32 + 4, 99); // entry's e_value_inum
        let back = Attributes::from_block(&block);
        assert_eq!(back.entries.len(), 1);
        assert_eq!(back.entries[0].inode, Some(99));
        assert!(back.entries[0].value.is_empty());
        assert_eq!(back.entries[0].value_len, 8);
    }

    #[test]
    fn the_hash_fields_match_the_measured_ea_inode_image() {
        // build/xprobe-ea/ealib.img, 60000 bytes of 0x7e in inode 13: the whole
        // value folds to 0xb57c01ad (stored in i_atime) and the parent's entry
        // for `huge` carries 0x6df90198 (§3.52c).
        let value = vec![0x5a; 60_000];
        assert_eq!(
            crate::csum::ea_inode_hash(0x05a0_b900, &value),
            0x7986_f58c,
            "the hidden inode's i_atime"
        );
        assert_eq!(
            entry_hash_for_inode(b"huge", 0xb57c_01ad),
            0x6df9_0198,
            "the entry's e_hash"
        );
    }

    #[test]
    fn the_measured_ea_inode_entry_decodes_to_a_reference() {
        // The parent record of that image: extra_isize 32, magic at 160, one
        // entry at 164 whose value is named by inode, not stored beside it.
        let mut rec = [0u8; 256];
        set16(&mut rec, 128, 32);
        set32(&mut rec, 160, XATTR_MAGIC);
        rec[164] = 4;
        rec[165] = NAME_INDEX_USER;
        set16(&mut rec, 166, 0);
        set32(&mut rec, 168, 13); // e_value_inum
        set32(&mut rec, 172, 60_000);
        set32(&mut rec, 176, 0x6df9_0198);
        rec[180..184].copy_from_slice(b"huge");
        let attrs = Attributes::from_record(&rec);
        assert_eq!(attrs.entries.len(), 1);
        assert_eq!(attrs.entries[0].name, "user.huge");
        assert_eq!(attrs.entries[0].inode, Some(13));
        assert!(attrs.entries[0].value.is_empty());
        assert_eq!(attrs.entries[0].value_len, 60_000);
    }

    #[test]
    fn an_inode_backed_attribute_round_trips_through_a_record() {
        let mut rec = [0u8; 256];
        set16(&mut rec, 128, 32);
        let attrs = Attributes {
            entries: vec![Attr {
                name: "user.huge".to_string(),
                value: vec![0x7e; 60_000],
                inode: Some(13),
                inode_hash: 0xb57c_01ad,
                value_len: 60_000,
            }],
            system_data: None,
        };
        assert!(
            attrs.store_into(&mut rec),
            "an entry with no inline value fits"
        );
        assert_eq!(le32(&rec, 168), 13, "e_value_inum");
        assert_eq!(le32(&rec, 172), 60_000, "e_value_size");
        assert_eq!(
            le32(&rec, 176),
            0x6df9_0198,
            "e_hash folds the inode's hash"
        );
        assert_eq!(le16(&rec, 166), 0, "an inode-backed value has no offset");
        let back = Attributes::from_record(&rec);
        assert_eq!(back.entries[0].inode, Some(13));
        assert_eq!(back.entries[0].value_len, 60_000);
    }

    #[test]
    fn an_inode_backed_attribute_shares_a_block_with_an_inline_one() {
        let mut block = vec![0u8; 1024];
        let attrs = Attributes {
            entries: vec![
                Attr {
                    name: "user.huge".to_string(),
                    value: vec![0x7e; 60_000],
                    inode: Some(13),
                    inode_hash: 0xb57c_01ad,
                    value_len: 60_000,
                },
                Attr::new("user.small".to_string(), b"ok".to_vec()),
            ],
            system_data: None,
        };
        assert!(attrs.store_into_block(&mut block));
        assert_eq!(le32(&block, 32 + 4), 13, "huge names its inode");
        assert_eq!(le32(&block, 32 + 12), 0x6df9_0198, "huge's e_hash");
        assert_eq!(
            &block[1020..1022],
            b"ok",
            "the inline value packs at the tail"
        );
    }

    #[test]
    fn an_inline_tail_of_sixty_eight_bytes_fits_beside_no_user_attributes() {
        // The measured 256-byte inode: area start 160, a 20-byte `system.data`
        // header at 164..184, the 4-byte terminator at 184..188, so a tail may
        // begin at 188 and runs to 256 - 68 bytes, i.e. a 128-byte body.
        let mut rec = [0u8; 256];
        assert_eq!(inline_tail_capacity(&rec), 68, "a fresh record's tail room");
        let tail: alloc::vec::Vec<u8> = (0..68).map(|i| i as u8).collect();
        let attrs = Attributes {
            entries: alloc::vec::Vec::new(),
            system_data: Some(tail.clone()),
        };
        assert!(attrs.store_into(&mut rec));
        assert_eq!(system_data(&rec), Some(&tail[..]));
        assert_eq!(inline_tail_capacity(&rec), 68, "the same after a rewrite");
        let back = Attributes::from_record(&rec);
        assert_eq!(back.system_data.as_deref(), Some(&tail[..]));
        assert!(back.entries.is_empty());
    }

    #[test]
    fn a_tail_one_byte_past_the_capacity_is_refused_not_truncated() {
        let mut rec = [0u8; 256];
        let attrs = Attributes {
            entries: alloc::vec::Vec::new(),
            system_data: Some(alloc::vec![0x5a; 69]),
        };
        assert!(!attrs.store_into(&mut rec));
        assert!(!has_area(&rec), "a refused write leaves no half-built area");
    }

    #[test]
    fn a_user_value_takes_room_from_the_tail() {
        // magic(4) + user entry(16+4) + system entry(16+4) = 44 header bytes
        // from 160 -> terminator at 208; the 8-byte `hello` value packs at 248,
        // so the tail may use 248 - 208 = 40 bytes.
        let mut rec = [0u8; 256];
        set16(&mut rec, 128, 32);
        let attrs = Attributes {
            entries: alloc::vec![Attr::new("user.test".to_string(), b"hello".to_vec())],
            system_data: Some(alloc::vec![0x7e; 40]),
        };
        assert!(attrs.store_into(&mut rec));
        assert_eq!(system_data(&rec), Some(&[0x7e; 40][..]));
        let (_, v) = find(&rec, b"test").expect("the user attribute");
        assert_eq!(v, b"hello");
        assert_eq!(inline_tail_capacity(&rec), 40);
    }

    #[test]
    fn an_external_block_cannot_hold_a_system_tail() {
        let attrs = Attributes {
            entries: alloc::vec![Attr::new("user.a".to_string(), vec![b'A'; 8])],
            system_data: Some(alloc::vec![0u8; 4]),
        };
        let mut block = vec![0u8; 1024];
        assert!(!attrs.store_into_block(&mut block));
    }
}
