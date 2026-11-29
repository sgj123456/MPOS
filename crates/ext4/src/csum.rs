//! The two checksums the ext4 on-disk format carries, and nothing else.
//!
//! ext4's metadata integrity rests on two CRCs, both defined by what they
//! stream over rather than by a textbook name:
//!
//! * `crc32c` - Castagnoli's polynomial, reflected (the `0x82F63B78` of iSCSI
//!   and SSE4.2), used *seeded and chained*: a caller passes the previous
//!   CRC in and reads the next one out, so a long structure is one fold of
//!   the running value. The final XOR that the RFC 3720 check value carries
//!   is the *framing* convention, not the primitive; here the primitive is
//!   what the format uses, and the one test pins both.
//! * `crc16` - the reflected `0xA001` of e2fsprogs' `crc16()`, which the
//!   older `uninit_bg`/`GDT_CSUM` spelling puts in each group descriptor.
//!
//! Both tables build themselves in a `const` block, so there is one copy of
//! the truth and no `static` initializer to get wrong.

/// Advance the reflected CRC-32C over `bytes`, starting from a caller's
/// running value. This is the raw streaming primitive the kernel's
/// `crc32c` and e2fsprogs' `ext2fs_crc32c` both mean: no initial ones, no
/// final complement - those belong to whoever frames a message.
pub fn crc32c(seed: u32, bytes: &[u8]) -> u32 {
    let mut crc = seed;
    for &b in bytes {
        crc = (crc >> 8) ^ CRC32C_TABLE[((crc ^ b as u32) & 0xFF) as usize];
    }
    crc
}

/// The RFC-3720 framing: complement in, complement out. A digest of one
/// buffer, where the streaming fold has to begin and end at a constant.
#[cfg(test)]
pub fn crc32c_of(bytes: &[u8]) -> u32 {
    !crc32c(!0, bytes)
}

const CRC32C_TABLE: [u32; 256] = build_crc32c_table();

const fn build_crc32c_table() -> [u32; 256] {
    // The reflected form of the Castagnoli polynomial 0x1EDC6F41.
    const POLY: u32 = 0x82F6_3B78;
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ POLY
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// The hash a hidden attribute inode carries in its `i_atime` (`EA_INODE`
/// layout): the filesystem's checksum seed streamed over the whole value with
/// the same raw CRC-32C primitive every other checksum uses. Measured on the
/// libext2fs image (`docs/notes/` §3.52c): seed 0x05a0b900 over 60000 bytes of
/// `0x5a` answers the stored `0x7986f58c`, and seed 0x0f9d2ab7 over 1000 bytes
/// of the same byte answers `0x7714d392`.
pub fn ea_inode_hash(seed: u32, value: &[u8]) -> u32 {
    crc32c(seed, value)
}

/// e2fsprogs' `crc16()`: the reflected `0xA001` (0x8005 un-reflected, the
/// polynomial of the old CRC-16-IBM), seeded by the caller's running value
/// and without final XOR. Group descriptors under `GDT_CSUM` fold the
/// superblock's UUID, the group number and the descriptor bytes through
/// exactly this.
pub fn crc16(seed: u16, bytes: &[u8]) -> u16 {
    let mut crc = seed;
    for &b in bytes {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

// ---------------------------------------------------------------------------
// The metadata checksums, per the format's own definitions (e2fsprogs
// lib/ext2fs/csum.c and fs/ext4 - kept in agreement by the same e2fsck; the
// FileDev tests over a real `mke2fs -t ext4` image pin each against the
// bytes that program writes).
// ---------------------------------------------------------------------------

/// The checksum seed as both implementations compute it: the superblock's
/// written-down seed when `metadata_csum_seed` names its location, and the
/// raw streaming fold of `!0` through the UUID otherwise.
pub fn csum_seed(written: Option<u32>, uuid: &[u8; 16]) -> u32 {
    written.unwrap_or_else(|| crc32c(!0, uuid))
}

/// One group descriptor's `metadata_csum` checksum, stored in the 16 bits
/// at `bg_checksum` (offset 30 of the descriptor): the seed, the group
/// number as a little-endian word, then the descriptor itself with its own
/// checksum field zeroed.
pub fn gdt_csum(seed: u32, group: u32, desc: &mut [u8]) -> u16 {
    let old = (desc[30], desc[31]);
    desc[30] = 0;
    desc[31] = 0;
    let crc = crc32c(crc32c(seed, &group.to_le_bytes()), desc);
    desc[30] = old.0;
    desc[31] = old.1;
    (crc & 0xFFFF) as u16
}

/// The same descriptor under the older `GDT_CSUM`/`uninit_bg` spelling: a
/// CRC-16 over UUID, group number, and the first 32 bytes of the descriptor
/// with its checksum field (offset 30 of that layout) zeroed.
pub fn gdt_csum16(uuid: &[u8; 16], group: u32, desc: &mut [u8]) -> u16 {
    // The 16-bit fold stops *before* the checksum field: e2fsprogs'
    // `ext2fs_group_desc_csum` folds `desc[..30]` and does not feed the two
    // checksum octets in as zeros (measured: a clean `uninit_bg` image's
    // group 0 descriptor answers `0x993e` for the prefix fold, while folding
    // the zeroed field answers `0xad0` - the mount refused the clean image
    // before this, `docs/notes/` §3.79). The 32-bit metadata_csum fold does
    // the opposite (checksum bytes zeroed, not skipped), so the two paths
    // keep their own shapes.
    let cut = 30.min(desc.len());
    let mut crc = crc16(crc16(crc16(!0, uuid), &group.to_le_bytes()), &desc[..cut]);
    // A 64-byte descriptor's second half is folded too, after the checksum
    // field: measured on a `-O uninit_bg,64bit,^metadata_csum` image, group 0
    // answers `0x262b` for the prefix alone and `0xc576` - the word mke2fs
    // wrote - once the tail from byte 32 is folded in (§3.79).
    if desc.len() > 32 {
        crc = crc16(crc, &desc[32..]);
    }
    crc
}

/// A bitmap block's checksum, stored as the descriptor's 16+16 block/inode
/// bitmap halves: the seed and the bitmap bytes, nothing else - neither the
/// group number nor an inode.
pub fn bitmap_csum(seed: u32, bitmap: &[u8]) -> u32 {
    crc32c(seed, bitmap)
}

/// The same under the older `GDT_CSUM` spelling: a 16-bit fold of UUID,
/// group number, and the bitmap.
pub fn bitmap_csum16(uuid: &[u8; 16], group: u32, bitmap: &[u8]) -> u16 {
    crc16(crc16(crc16(!0, uuid), &group.to_le_bytes()), bitmap)
}

/// The superblock's own checksum: a crc32c over its first 1020 bytes from a
/// raw all-ones start - not the volume's seed - stored at 1020 of the
/// superblock's own area.
pub fn sb_csum(head: &[u8]) -> u32 {
    crc32c(!0, head)
}

/// An external xattr block's checksum: the volume seed, the block number as a
/// **64-bit** little-endian word, then the whole block with its own
/// `h_checksum` word (bytes 16..20) zeroed. Measured against e2fsprogs 1.47.4's
/// own block (probe B, `docs/notes/` §3.52b): seed `0xd6490f44`, block 1173
/// gives `0xacd7c138`. The block number is a `u64` on purpose - a 32-bit fold
/// does not reproduce the reference.
pub fn xattr_block_csum(seed: u32, block_nr: u64, block: &mut [u8]) -> u32 {
    if block.len() < 20 {
        return 0;
    }
    let saved = [block[16], block[17], block[18], block[19]];
    block[16..20].fill(0);
    let s = crc32c(seed, &block_nr.to_le_bytes());
    let crc = crc32c(s, block);
    block[16..20].copy_from_slice(&saved);
    crc
}

/// The leaf directory block's trailer checksum: seed, the directory's inode
/// number and generation, then every octet up to the 12-byte fake entry
/// that hosts the result - the tail's own front (`det_reserved_zero1`) is
/// part of the covered region only as far as the tail begins; the checksum
/// word lives in the tail's last four octets.
pub fn dir_csum(seed: u32, dir_ino: u32, dir_gen: u32, block: &[u8]) -> u32 {
    let body = &block[..block.len().saturating_sub(12)];
    let s = crc32c(seed, &dir_ino.to_le_bytes());
    let s = crc32c(s, &dir_gen.to_le_bytes());
    crc32c(s, body)
}

/// An indexed directory block's checksum: the same folds, but the covered
/// bytes run only through the live index entries, then the four octets of
/// the tail that precede its checksum, then a zero word standing where the
/// checksum itself will be written.
pub fn dx_csum(
    seed: u32,
    dir_ino: u32,
    dir_gen: u32,
    head: &[u8],
    entries_end: usize,
    tail_first4: &[u8],
) -> u32 {
    let s = crc32c(seed, &dir_ino.to_le_bytes());
    let s = crc32c(s, &dir_gen.to_le_bytes());
    let s = crc32c(s, &head[..entries_end]);
    let s = crc32c(s, &tail_first4[..tail_first4.len().min(4)]);
    crc32c(s, &0u32.to_le_bytes())
}

/// An inode's checksum: seed, inode number, generation (offset 100), then
/// the whole on-disk record with its own checksum fields zeroed - the low
/// half's four-byte osd2 word at 124 and the high half at 130, the positions
/// fingerprinted against debugfs's own re-stamping. The answer splits: low
/// half at 124, high half at 130 once the extra area reaches it. An inode
/// with no extra space carries no checksum anywhere; both implementations
/// read that as nothing to verify, and a record whose stored fields are
/// zero alike.
pub fn inode_csum(seed: u32, ino: u32, gen_: u32, rec: &mut [u8]) -> (u16, u16) {
    let (lo0, lo1) = (rec[124], rec[125]);
    // A 128-byte inode ends where the extra area would begin: its checksum is
    // the low half alone, and the bytes at 130 belong to the next record.
    let has_high = rec.len() >= 130;
    let (h0, h1) = if has_high {
        (rec[130], rec[131])
    } else {
        (0, 0)
    };
    // **Only the two checksum fields are zeroed.** The two bytes between the
    // low checksum and `i_extra_isize` (`l_i_reserved`, 126..128) are part of
    // the fold as stored - measured, because the obvious reading of the
    // structure is that the whole word around the checksum is borrowed. A
    // real image with 0xa5 0xa5 there and the checksum e2fsprogs computes is
    // accepted by `e2fsck -fn`; a fold that zeroes those bytes too answers a
    // different number and e2fsck says `其校验和与 inode 不符` (§3.57).
    rec[124] = 0;
    rec[125] = 0;
    if has_high {
        rec[130] = 0;
        rec[131] = 0;
    }
    let s = crc32c(seed, &ino.to_le_bytes());
    let s = crc32c(s, &gen_.to_le_bytes());
    let c = crc32c(s, rec);
    rec[124] = lo0;
    rec[125] = lo1;
    if has_high {
        rec[130] = h0;
        rec[131] = h1;
    }
    ((c & 0xFFFF) as u16, (c >> 16) as u16)
}

/// Whether an inode record carries the checksum its own bytes and identity
/// produce.
///
/// The record's three identity words are its number, its generation
/// (`i_generation`, offset 100) and the seed; the checksum is the 32-bit fold
/// `inode_csum` computes, stored as `i_checksum_lo` at 124 and - when the extra
/// area reaches it - `i_checksum_hi` at 130. A 128-byte inode has the low half
/// only (there is no `i_extra_isize` field at all), so a high half may only be
/// compared when `i_extra_isize >= 4` and the record is long enough to carry
/// it.
///
/// Measured against e2fsprogs: a real image whose inode checksum low byte is
/// flipped by one bit is refused by `e2fsck -fn` with
/// `Inode 12 通过检验，但其校验和与 inode 不符。修复？否` (rc 4), while the
/// untouched image is clean (rc 0) - `docs/notes/` §3.64.
pub fn inode_checksum_matches(rec: &[u8], seed: u32, ino: u32) -> bool {
    if rec.len() < 128 {
        return false;
    }
    let gen_ = u32::from_le_bytes([rec[100], rec[101], rec[102], rec[103]]);
    let mut copy = rec.to_vec();
    let (lo, hi) = inode_csum(seed, ino, gen_, &mut copy);
    let stored_lo = u16::from_le_bytes([rec[124], rec[125]]);
    if stored_lo != lo {
        return false;
    }
    if rec.len() < 130 {
        return true;
    }
    let extra = u16::from_le_bytes([rec[128], rec[129]]);
    if extra >= 4 {
        let stored_hi = u16::from_le_bytes([rec[130], rec[131]]);
        return stored_hi == hi;
    }
    true
}

/// Whether a leaf directory block carries the trailer checksum its bytes
/// produce.
///
/// `dir_csum` folds the directory's inode number and generation, then every
/// octet before the twelve-byte fake entry; the stored word is that fake
/// entry's last four octets. A block whose bytes no longer match is damage -
/// `e2fsck -fn` refuses a one-bit change there with
/// `目录 inode 2，块 #0：目录通过了检查，但校验和错误。` while the image it was
/// taken from is clean (`docs/notes/` §3.64, §3.65). The answer a caller gets
/// is `EUCLEAN`, not `EIO` (measured precedent §3.33).
pub fn dir_checksum_matches(page: &[u8], seed: u32, dir_ino: u32, dir_gen: u32) -> bool {
    if page.len() < 12 {
        return false;
    }
    let stored = u32::from_le_bytes([
        page[page.len() - 4],
        page[page.len() - 3],
        page[page.len() - 2],
        page[page.len() - 1],
    ]);
    dir_csum(seed, dir_ino, dir_gen, page) == stored
}

/// Whether an extent-tree block carries the tail checksum its bytes produce.
///
/// `ext_csum` folds the owning inode's number and generation, then every
/// octet before the stored word at the block's end. The measured vector
/// (`build/xprobe-ex/ex.img`, 1 KiB blocks, metadata_csum on, seed
/// `0x2dd9f98e`): inode 13's leaf block 1174 carries seven entries and the
/// stored word `0x8d2b7e00`, which the fold reproduces. `e2fsck -fn` refuses
/// a one-bit change there with
/// `Inode 13 extent 块通过了检查，但其校验和与 extent 不符（逻辑块 27，物理块
/// 1215，长度 133）` while the image it was taken from is clean (§3.66).
pub fn ext_checksum_matches(node: &[u8], seed: u32, ino: u32, gen_: u32) -> bool {
    if node.len() < 8 {
        return false;
    }
    let tail = node.len() - 4;
    let stored = u32::from_le_bytes([node[tail], node[tail + 1], node[tail + 2], node[tail + 3]]);
    ext_csum(seed, ino, gen_, &node[..tail]) == stored
}

/// An extent block's tail checksum: the same inode folds, then the header
/// and live entries up to where the tail's checksum word goes. Where that
/// end falls (twelve header bytes plus twelve per entry) is the caller's
/// arithmetic; this folds what it hands over.
pub fn ext_csum(seed: u32, ino: u32, gen_: u32, covered: &[u8]) -> u32 {
    let s = crc32c(seed, &ino.to_le_bytes());
    let s = crc32c(s, &gen_.to_le_bytes());
    crc32c(s, covered)
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::{
        bitmap_csum, crc16, crc32c, crc32c_of, csum_seed, dir_checksum_matches, dir_csum,
        ext_checksum_matches, ext_csum, gdt_csum, gdt_csum16, inode_checksum_matches, inode_csum,
        xattr_block_csum,
    };

    /// A record the fold itself stamped is accepted until a byte it covers
    /// changes; a 128-byte inode's low half is the whole checksum there.
    #[test]
    fn a_record_matches_its_own_checksum_until_a_covered_byte_changes() {
        let seed = 0x48de_a015;
        let ino = 12;
        let mut rec = [0u8; 256];
        rec[40] = 0xAA;
        rec[128..130].copy_from_slice(&32u16.to_le_bytes());
        let mut zeroed = rec;
        let (lo, hi) = inode_csum(seed, ino, 0, &mut zeroed);
        rec[124..126].copy_from_slice(&lo.to_le_bytes());
        rec[130..132].copy_from_slice(&hi.to_le_bytes());
        assert!(
            inode_checksum_matches(&rec, seed, ino),
            "the record it stamped is accepted"
        );
        let mut bad = rec;
        bad[40] ^= 1;
        assert!(
            !inode_checksum_matches(&bad, seed, ino),
            "a changed byte disagrees"
        );
        let mut other = rec;
        assert!(
            !inode_checksum_matches(&other, seed, ino + 1),
            "another inode's number disagrees"
        );
        other[100] ^= 1;
        assert!(
            !inode_checksum_matches(&other, seed, ino),
            "another generation disagrees"
        );

        // A 128-byte inode ends before the high half exists; its low half is
        // the whole checksum, and the extra-area field must not be read.
        let mut small = [0u8; 128];
        small[40] = 0xAA;
        let mut zeroed = small;
        let (lo, _) = inode_csum(seed, ino, 0, &mut zeroed);
        small[124..126].copy_from_slice(&lo.to_le_bytes());
        assert!(inode_checksum_matches(&small, seed, ino));
    }

    /// A leaf page the fold itself stamped is accepted until a byte it covers
    /// changes; the stored word lives in the trailer's last four octets.
    #[test]
    fn a_directory_page_matches_its_own_trailer_until_a_byte_changes() {
        let seed = 0x48de_a015;
        let mut page = [0u8; 1024];
        page[0..8].copy_from_slice(&[2, 0, 0, 0, 12, 0, 1, 2]);
        let c = dir_csum(seed, 2, 7, &page);
        page[1020..1024].copy_from_slice(&c.to_le_bytes());
        assert!(dir_checksum_matches(&page, seed, 2, 7));
        let mut bad = page;
        bad[1] ^= 1;
        assert!(
            !dir_checksum_matches(&bad, seed, 2, 7),
            "a covered byte disagrees"
        );
        assert!(
            !dir_checksum_matches(&page, seed, 3, 7),
            "another inode disagrees"
        );
        assert!(
            !dir_checksum_matches(&page, seed, 2, 8),
            "another generation disagrees"
        );
    }

    /// An extent node the fold itself stamped is accepted until a byte it
    /// covers changes; the stored word is the node's last four octets.
    #[test]
    fn an_extent_node_matches_its_own_tail_until_a_byte_changes() {
        let seed = 0x2dd9_f98e;
        let mut node = [0u8; 1024];
        node[0..2].copy_from_slice(&0xf30a_u16.to_le_bytes());
        node[2..4].copy_from_slice(&1_u16.to_le_bytes());
        node[12..16].copy_from_slice(&0_u32.to_le_bytes());
        node[16..20].copy_from_slice(&1172_u32.to_le_bytes());
        let covered = 1020;
        let c = ext_csum(seed, 13, 0, &node[..covered]);
        node[covered..].copy_from_slice(&c.to_le_bytes());
        assert!(ext_checksum_matches(&node, seed, 13, 0));
        let mut bad = node;
        bad[13] ^= 1;
        assert!(
            !ext_checksum_matches(&bad, seed, 13, 0),
            "a covered byte disagrees"
        );
        assert!(
            !ext_checksum_matches(&node, seed, 14, 0),
            "another inode disagrees"
        );
        assert!(
            !ext_checksum_matches(&node, seed, 13, 1),
            "another generation disagrees"
        );
    }

    /// The external xattr block probe B wrote, rebuilt byte for byte from the
    /// debugfs dump (`docs/notes/` §3.52b): two `user.*` values packed from the
    /// block's tail, `e_hash` as e2fsprogs filled it, and the stored checksum
    /// word. The 64-bit block number is load-bearing - a 32-bit fold gives a
    /// different number, which this pin would catch.
    #[test]
    fn an_xattr_blocks_checksum_matches_the_one_e2fsprogs_wrote() {
        let mut block = [0u8; 1024];
        let put32 =
            |b: &mut [u8], at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let put16 =
            |b: &mut [u8], at: usize, v: u16| b[at..at + 2].copy_from_slice(&v.to_le_bytes());
        put32(&mut block, 0, 0xea02_0000); // h_magic
        put32(&mut block, 4, 1); // h_refcount
        put32(&mut block, 8, 1); // h_blocks
        put32(&mut block, 16, 0xacd7_c138); // h_checksum, as written
        // entry 'a' at 32: value_offs 0x39c, size 100, hash as e2fsprogs left it
        block[32] = 1;
        block[33] = 1;
        put16(&mut block, 34, 0x39c);
        put32(&mut block, 40, 100);
        put32(&mut block, 44, 0x4120_4141);
        block[48] = b'a';
        // entry 'b' at 52: value_offs 0x324, size 120
        block[52] = 1;
        block[53] = 1;
        put16(&mut block, 54, 0x324);
        put32(&mut block, 60, 120);
        put32(&mut block, 64, 0x62);
        block[68] = b'b';
        // values: b's 120 bytes at 804..924, a's 100 bytes at 924..1024
        block[804..924].fill(b'B');
        block[924..1024].fill(b'A');
        let got = xattr_block_csum(0xd649_0f44, 1173, &mut block);
        assert_eq!(got, 0xacd7_c138);
        // The borrow-and-restore leaves the word it found in place.
        assert_eq!(&block[16..20], &0xacd7_c138u32.to_le_bytes());
    }

    /// The primitive is the streaming fold; the RFC's value is what its
    /// framing of that fold produces. Pinning both keeps a future "fix"
    /// that adds complements inside `crc32c` from silently changing every
    /// seeded call site.
    #[test]
    fn crc32c_matches_its_reference_value_under_the_rfc_framing() {
        assert_eq!(crc32c_of(b"123456789"), 0xE306_9283);
        // Streaming is associative across the fold, raw: two passes carry
        // the running value forward untouched - no complements in between.
        let a = crc32c(0, b"1234567");
        assert_eq!(crc32c(a, b"89"), crc32c(0, b"123456789"));
    }

    /// e2fsprogs' CRC-16 carries the standard `"123456789"` check value of
    /// 0xBB3D with a zero seed and no final XOR - the spelling the
    /// `GDT_CSUM` checksum was built from.
    #[test]
    fn crc16_matches_e2fsprogs_check_value() {
        assert_eq!(crc16(0, b"123456789"), 0xBB3D);
    }

    /// The seed: a written-down value is taken as-is, and the fallback is
    /// the all-ones fold of the UUID - the two spellings every
    /// `metadata_csum` structure chains from.
    #[test]
    fn the_seed_is_the_written_value_or_the_uuid_fold_from_all_ones() {
        let uuid = *b"0123456789abcdef";
        assert_eq!(csum_seed(Some(7), &uuid), 7);
        assert_eq!(csum_seed(None, &uuid), crc32c(!0, &uuid));
    }

    /// The shape of each chain - which octets fold in which order, and that
    /// a checksum call restores what it borrowed to zero the field. The
    /// byte-exact agreement with `mke2fs` is the FileDev tests' job; these
    /// fail when a call site reshuffles the fold.
    #[test]
    fn each_checksum_is_the_documented_fold_chain() {
        let seed = 0x9436_1cb2;
        let mut desc = [0u8; 64];
        desc[0] = 3;
        desc[30] = 0x77;
        let expect = {
            let mut d = desc;
            d[30] = 0;
            d[31] = 0;
            (crc32c(crc32c(seed, &0u32.to_le_bytes()), &d) & 0xFFFF) as u16
        };
        assert_eq!(gdt_csum(seed, 0, &mut desc), expect);
        assert_eq!(desc[30], 0x77, "the borrowed zeroing is put back");

        assert_eq!(bitmap_csum(seed, &[9u8; 128]), crc32c(seed, &[9u8; 128]));

        let block = [7u8; 1024];
        let folded = {
            let s = crc32c(seed, &2u32.to_le_bytes());
            let s = crc32c(s, &5u32.to_le_bytes());
            crc32c(s, &block[..1012])
        };
        assert_eq!(dir_csum(seed, 2, 5, &block), folded);

        let mut rec = [4u8; 256];
        rec[124] = 0xAA;
        rec[130] = 0xBB;
        let (lo, hi) = inode_csum(seed, 13, 9, &mut rec);
        let expect = {
            let mut r = rec;
            // Only the checksum fields are borrowed; the reserved word
            // between them (0x04 0x04 here) is folded as stored.
            r[124] = 0;
            r[125] = 0;
            r[130] = 0;
            r[131] = 0;
            let s = crc32c(seed, &13u32.to_le_bytes());
            let s = crc32c(s, &9u32.to_le_bytes());
            crc32c(s, &r)
        };
        assert_eq!((hi, lo), ((expect >> 16) as u16, (expect & 0xFFFF) as u16));
        assert_eq!(
            (rec[124], rec[130]),
            (0xAA, 0xBB),
            "and the record survives"
        );
    }

    /// The root inode of a `mkfs.ext4 -b 4096` volume with `metadata_csum`
    /// and `metadata_csum_seed`, kept byte for byte as the format's own
    /// tools wrote it, together with that volume's checksum seed. `debugfs`
    /// reads this inode's checksum off the record as 0xff9c1069; a fold that
    /// does not say the same number has the seed, a field offset, or the
    /// zeroed window wrong - and only one of those at a time would.
    #[test]
    fn an_inodes_checksum_matches_the_one_debugfs_reads_off_a_real_volume() {
        let hex = "ed4100000010000073edb36a73edb36a73edb36a00000000000003000800000000000800000000000af3010004000000000000000000000001000000251000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000006910000020009cff00000000000000000000000073edb36a000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";
        let rec_bytes = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
            .collect::<alloc::vec::Vec<u8>>();
        assert_eq!(rec_bytes.len(), 256);
        let mut rec = [0u8; 256];
        rec.copy_from_slice(&rec_bytes);
        let (lo, hi) = inode_csum(0x822f_1421, 2, 0, &mut rec);
        assert_eq!((lo, hi), (0x1069, 0xff9c));
    }

    /// The reserved word between the checksum's halves is part of the fold:
    /// a real 1 KiB volume's inode 12 with 0xa5 0xa5 written into
    /// `l_i_reserved` (126..128) and the checksum recomputed the way
    /// e2fsprogs does it is accepted by `e2fsck -fn`. This is that record
    /// byte for byte, with the seed `metadata_csum_seed` gave the volume and
    /// the answer e2fsck accepted (`0x5e401285`). A fold that zeroes
    /// 126..128 as well answers `0xd5567b17` - which is why the two bytes are
    /// left in (§3.57).
    #[test]
    fn an_inode_with_a_nonzero_reserved_word_folds_it_as_stored() {
        let hex = "a4810000030000002cd20a6b2cd20a6b2cd20a6b00000000000001000200000000000800000000000af3010004000000000000000000000001000000940400000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000008512a5a52000405e0000000000000000000000002cd20a6b000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";
        let rec_bytes = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
            .collect::<alloc::vec::Vec<u8>>();
        assert_eq!(rec_bytes.len(), 256);
        let mut rec = [0u8; 256];
        rec.copy_from_slice(&rec_bytes);
        assert_eq!(&rec[126..128], &[0xa5, 0xa5], "the measured reserved word");
        let (lo, hi) = inode_csum(0xdc94_34b7, 12, 0, &mut rec);
        assert_eq!((lo, hi), (0x1285, 0x5e40));
        assert_eq!(&rec[126..128], &[0xa5, 0xa5], "and it survives the fold");
    }

    /// A clean `uninit_bg` volume's group descriptor answers the 16-bit fold
    /// with the checksum octets left **out**, not folded in as zeros. The
    /// vector is group 0 of a `mke2fs -q -F -t ext4 -b 1024 -I 256 -O
    /// uninit_bg,^metadata_csum,^64bit` image (`docs/notes/` §3.79): uuid
    /// `3f63bf46...`, descriptor `82000000...3e99`; folding the two checksum
    /// octets as zeros answers `0x0ad0`, and a mount refused this clean image
    /// with `ext4 group descriptor checksum does not match` until the fold
    /// stopped before the field.
    #[test]
    fn a_sixteen_bit_descriptor_fold_skips_its_checksum_field() {
        let uuid = [
            0x3f, 0x63, 0xbf, 0x46, 0x95, 0x05, 0x45, 0xcb, 0x84, 0xfb, 0x59, 0xce, 0xee, 0x6d,
            0x52, 0x96,
        ];
        let mut desc = [
            0x82, 0x00, 0x00, 0x00, 0x86, 0x00, 0x00, 0x00, 0x8a, 0x00, 0x00, 0x00, 0x68, 0x17,
            0xf4, 0x07, 0x02, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0xf4, 0x07, 0x3e, 0x99,
        ];
        let stored = u16::from(desc[30]) | (u16::from(desc[31]) << 8);
        assert_eq!(stored, 0x993e, "the word mke2fs wrote");
        assert_eq!(
            gdt_csum16(&uuid, 0, &mut desc),
            0x993e,
            "the fold stops before the checksum field"
        );
        desc[30] = 0;
        desc[31] = 0;
        assert_eq!(
            gdt_csum16(&uuid, 0, &mut desc),
            0x993e,
            "a zeroed field folds the same way - it is not read at all"
        );
    }

    #[test]
    fn a_64_byte_descriptor_fold_covers_its_tail() {
        // Measured on a `-O uninit_bg,64bit,^metadata_csum` volume: the
        // stored word is the prefix fold and then the tail (bytes 32..64),
        // with the checksum field itself still skipped (§3.79).
        let uuid = [
            0x34, 0xa5, 0x8f, 0x59, 0x73, 0xb1, 0x48, 0xf1, 0x98, 0xbd, 0xed, 0x58, 0x6a, 0xf0,
            0xc1, 0xd5,
        ];
        let mut desc = [
            0x03, 0x01, 0x00, 0x00, 0x0b, 0x01, 0x00, 0x00, 0x13, 0x01, 0x00, 0x00, 0xe0, 0x0e,
            0xf5, 0x07, 0x02, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0xf5, 0x07, 0x76, 0xc5, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        assert_eq!(
            u16::from(desc[30]) | (u16::from(desc[31]) << 8),
            0xc576,
            "the word mke2fs wrote"
        );
        assert_eq!(
            gdt_csum16(&uuid, 0, &mut desc),
            0xc576,
            "the tail is folded after the skipped field"
        );
        assert_eq!(
            gdt_csum16(&uuid, 0, &mut desc[..32]),
            0x262b,
            "without the tail the prefix alone answers a different word"
        );
    }
}
