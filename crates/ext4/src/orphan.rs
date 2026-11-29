//! The orphan file: inodes that were unlinked while still open, recorded in
//! one file so a crashed volume can free them without a chain of inode links
//! (the classic `s_last_orphan` list). The mount reads this file, releases
//! every inode it names, clears the entries, and clears the feature bit that
//! said the file was dirty.
//!
//! The shape is measured, not read off a header: a filesystem made by
//! `mke2fs -O orphan_file` carries the file in inode 12 (`s_orphan_file_inum`,
//! superblock byte 640) as an extent-mapped regular file of
//! `default_orphan_file_blocks` blocks; every block is an array of 32-bit
//! inode numbers followed by an eight-byte tail - the magic `0x0b10ca04` and,
//! on a `metadata_csum` volume, a CRC-32C. `e2fsck -fy` on a hand-built entry
//! prints `正在清除孤立的 inode 13 (...)`, clears the entry, clears
//! `orphan_present` and leaves the file itself at its old size, which is the
//! promise this module implements (`docs/notes/03-filesystem.md` §3.70).

/// The tail magic every orphan block ends with.
pub const BLOCK_MAGIC: u32 = 0x0b10_ca04;

/// The tail is two little-endian words: the magic and the checksum.
pub const TAIL_BYTES: usize = 8;

/// The checksum of one orphan block: the volume seed, then the orphan file's
/// inode number, then the file's generation, then the block number as a 64-bit
/// little-endian word, then the entry bytes before the tail. A volume carrying
/// no `metadata_csum` writes zero here rather than the fold.
///
/// Measured on a `mke2fs -O orphan_file` image (seed `0x03ca0147`, inode 12,
/// generation 0, first block 1172): recomputing this over the all-zero entry
/// area yields the stored `0xe1105af6`; over the one-entry area that names
/// inode 13 it yields `0x12124034`, the word e2fsck accepts before it releases
/// that inode.
pub fn block_checksum(seed: u32, ino: u32, generation: u32, block: u64, bytes: &[u8]) -> u32 {
    let entries = &bytes[..bytes.len().saturating_sub(TAIL_BYTES)];
    let mut sum = crate::csum::crc32c(seed, &ino.to_le_bytes());
    sum = crate::csum::crc32c(sum, &generation.to_le_bytes());
    sum = crate::csum::crc32c(sum, &block.to_le_bytes());
    crate::csum::crc32c(sum, entries)
}

/// Whether a block is well formed: enough room for the tail, the right magic,
/// and - when the volume carries checksums - the checksum the tail states.
pub fn block_ok(block: &[u8], seed: Option<u32>, ino: u32, generation: u32, blocknr: u64) -> bool {
    if block.len() < TAIL_BYTES + 4 {
        return false;
    }
    let tail = block.len() - TAIL_BYTES;
    if crate::util::le32(block, tail) != BLOCK_MAGIC {
        return false;
    }
    match seed {
        Some(seed) => {
            crate::util::le32(block, tail + 4)
                == block_checksum(seed, ino, generation, blocknr, block)
        }
        None => true,
    }
}

/// Collect the inode numbers one block names, in order. Refuses a malformed
/// block rather than returning a partial list: an entry area that cannot be
/// read is not the same promise as an empty one.
pub fn inodes(
    block: &[u8],
    seed: Option<u32>,
    ino: u32,
    generation: u32,
    blocknr: u64,
    out: &mut alloc::vec::Vec<u32>,
) -> bool {
    if !block_ok(block, seed, ino, generation, blocknr) {
        return false;
    }
    let entries = block.len() - TAIL_BYTES;
    let mut at = 0;
    while at + 4 <= entries {
        let value = crate::util::le32(block, at);
        if value != 0 {
            out.push(value);
        }
        at += 4;
    }
    true
}

/// Zero the entries and stamp a fresh tail. The caller passes the seed the
/// volume carries (`None` when it carries no `metadata_csum`), exactly as
/// `block_ok` asks for.
pub fn clear(block: &mut [u8], seed: Option<u32>, ino: u32, generation: u32, blocknr: u64) {
    let tail = block.len() - TAIL_BYTES;
    for b in &mut block[..tail] {
        *b = 0;
    }
    crate::util::set32(block, tail, BLOCK_MAGIC);
    let sum = seed
        .map(|seed| block_checksum(seed, ino, generation, blocknr, block))
        .unwrap_or(0);
    crate::util::set32(block, tail + 4, sum);
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;
    use crate::util::{le32, set32};
    use alloc::vec;

    /// The measured first block of a `mke2fs -O orphan_file` volume's file:
    /// all entries zero, magic and checksum as e2fsprogs wrote them.
    fn measured_block() -> [u8; 1024] {
        let mut block = [0u8; 1024];
        set32(&mut block, 1016, BLOCK_MAGIC);
        set32(&mut block, 1020, 0xe110_5af6);
        block
    }

    #[test]
    fn the_measured_zero_block_reads_as_no_inodes() {
        let block = measured_block();
        assert!(block_ok(&block, Some(0x03ca_0147), 12, 0, 1172));
        let mut out = vec![];
        assert!(inodes(&block, Some(0x03ca_0147), 12, 0, 1172, &mut out));
        assert!(out.is_empty());
    }

    #[test]
    fn a_block_naming_an_inode_is_read_in_order() {
        let mut block = measured_block();
        set32(&mut block, 0, 13);
        let sum = block_checksum(0x03ca_0147, 12, 0, 1172, &block);
        assert_eq!(sum, 0x1212_4034, "the measured one-entry checksum");
        set32(&mut block, 1020, sum);
        let mut out = vec![];
        assert!(inodes(&block, Some(0x03ca_0147), 12, 0, 1172, &mut out));
        assert_eq!(out, vec![13]);
        set32(&mut block, 4, 19);
        let sum = block_checksum(0x03ca_0147, 12, 0, 1172, &block);
        set32(&mut block, 1020, sum);
        let mut out = vec![];
        assert!(inodes(&block, Some(0x03ca_0147), 12, 0, 1172, &mut out));
        assert_eq!(out, vec![13, 19]);
    }

    #[test]
    fn a_wrong_magic_or_checksum_refuses_the_block() {
        let mut block = measured_block();
        set32(&mut block, 1016, 0xdead_beef);
        assert!(!block_ok(&block, Some(0x03ca_0147), 12, 0, 1172));
        let mut block = measured_block();
        set32(&mut block, 1000, 7);
        assert!(!block_ok(&block, Some(0x03ca_0147), 12, 0, 1172));
        // Without the checksum feature the magic alone is the promise.
        assert!(block_ok(&block, None, 12, 0, 1172));
    }

    #[test]
    fn clearing_zeroes_the_entries_and_stamps_a_checksum_e2fsprogs_accepts() {
        let mut block = measured_block();
        set32(&mut block, 0, 13);
        clear(&mut block, Some(0x03ca_0147), 12, 0, 1172);
        assert_eq!(le32(&block, 0), 0);
        assert_eq!(le32(&block, 1016), BLOCK_MAGIC);
        assert_eq!(
            le32(&block, 1020),
            0xe110_5af6,
            "the measured clean checksum"
        );
        assert!(block_ok(&block, Some(0x03ca_0147), 12, 0, 1172));
        clear(&mut block, None, 12, 0, 1172);
        assert_eq!(le32(&block, 1020), 0, "no checksum feature, no word");
    }
}
