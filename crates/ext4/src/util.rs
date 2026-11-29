//! Little-endian word access at an offset - the whole of the byte-order rule.

/// Count the one bits of the first `bits` bits of `bytes` (little-endian bit
/// order, as every ext4 bitmap uses): the door the mount's free-count
/// cross-check reads. Bits past the volume's end are not asked about, which
/// is the point - a last group's bitmap has bits no inode or block uses.
pub fn bits_set(bytes: &[u8], bits: usize) -> u32 {
    let full = (bits / 8).min(bytes.len());
    let mut n: u32 = bytes[..full].iter().map(|b| b.count_ones()).sum();
    let rem = bits % 8;
    if rem != 0
        && let Some(&last) = bytes.get(full)
    {
        n += (last & ((1u8 << rem) - 1)).count_ones();
    }
    n
}

/// A little-endian `u16` at byte `at`.
///
/// Panics when the word does not fit: every caller here has already checked
/// the block size it is indexing into, so a short buffer is a bug in the
/// caller rather than a fact about the disk.
pub fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().expect("in-bounds u16"))
}

/// A little-endian `u32` at byte `at`, under the same contract as [`le16`].
pub fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("in-bounds u32"))
}

/// Write a little-endian `u16` at byte `at`, touching only those two bytes.
pub fn set16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

/// Write a little-endian `u32` at byte `at`, touching only those four bytes.
pub fn set32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    /// The four helpers are one idea in four spellings: an on-disk word is
    /// little-endian, reads and writes agree, and a word at an offset is the
    /// bytes there and nothing else.
    #[test]
    fn a_word_reads_and_writes_back_at_its_own_offset() {
        let mut buf = [0u8; 8];
        set16(&mut buf, 0, 0x1234);
        set32(&mut buf, 4, 0xdead_beef);
        assert_eq!(&buf, &[0x34, 0x12, 0, 0, 0xef, 0xbe, 0xad, 0xde]);
        assert_eq!(le16(&buf, 0), 0x1234);
        assert_eq!(le32(&buf, 4), 0xdead_beef);
    }

    #[test]
    fn an_offset_word_is_the_bytes_there_and_nothing_else() {
        let buf = [0xff, 0x34, 0x12, 0xff, 0xff, 0x78, 0x56, 0x34, 0x12];
        assert_eq!(le16(&buf, 1), 0x1234);
        assert_eq!(le32(&buf, 5), 0x1234_5678);
    }

    /// A write touches exactly the bytes its word occupies - the neighbours
    /// are how a node image's other fields survive an in-place edit.
    #[test]
    fn a_write_leaves_its_neighbours_alone() {
        let mut buf = [0xaa; 8];
        set16(&mut buf, 2, 0x0102);
        assert_eq!(&buf, &[0xaa, 0xaa, 0x02, 0x01, 0xaa, 0xaa, 0xaa, 0xaa]);
    }

    #[cfg(test)]
    mod bits_tests {
        use super::bits_set;

        #[test]
        fn a_bitmap_counts_only_the_bits_it_is_asked_about() {
            assert_eq!(bits_set(&[0xff, 0x0f], 12), 12);
            assert_eq!(bits_set(&[0xff, 0x0f], 8), 8);
            assert_eq!(bits_set(&[0b1010_1010], 4), 2);
            assert_eq!(bits_set(&[0xff], 0), 0);
            assert_eq!(bits_set(&[], 9), 0);
        }
    }
}
