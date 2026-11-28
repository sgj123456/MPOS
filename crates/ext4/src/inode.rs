//! An inode record: parse, store and classify the 128 bytes that describe one node.

use crate::util::{le16, le32, set16, set32};
use alloc::vec::Vec;
use mpos_contracts::debug_requires;
/// How many blocks an inode names directly: the first twelve of `i_block`.
pub const DIRECT_BLOCKS: usize = 12;
/// How much of the 128-byte-plus inode we parse and rewrite. i_block ends at
/// byte 100; byte 108 is ext2's `i_dir_acl` and ext4's high half of a file's
/// size, and it is the last byte range this driver owns.
pub const INODE_PARSED: usize = 112;
/// Offset of `i_size_high`, which ext2 reads as `i_dir_acl`. Only a regular
/// file's size is split across the two; for anything else the word means
/// something else entirely and is preserved, not interpreted.
pub const INODE_SIZE_HIGH: usize = 108;
/// The superblock's magic, at byte 56: what makes a block an ext superblock.
pub const MAGIC: u16 = 0xef53;
/// `d_type` for a regular file.
pub const FT_REG: u8 = 1;
/// `d_type` for a directory.
pub const FT_DIR: u8 = 2;
/// `d_type` for a character device.
pub const FT_CHRDEV: u8 = 3;
/// `d_type` for a symbolic link.
pub const FT_SYMLINK: u8 = 7;
/// The mask over `i_mode`'s file-type bits.
pub const S_IFMT: u16 = 0xf000;
/// `i_mode`'s type for a regular file.
pub const S_IFREG: u16 = 0x8000;
/// `i_mode`'s type for a directory.
pub const S_IFDIR: u16 = 0x4000;
/// `i_mode`'s type for a symbolic link.
pub const S_IFLNK: u16 = 0xa000;
/// `i_mode`'s type for a character device.
pub const S_IFCHR: u16 = 0x2000;
/// `S_IFBLK`: a block device. ext4 stores it beside a character device in
/// `i_mode`, and both carry their number in the block-pointer area.
pub const S_IFBLK: u16 = 0x6000;
/// The most a "fast" symbolic link can hold: the target lives in the fifteen
/// four-byte block pointers, so the format's own ceiling is 60 bytes. Alpine's
/// userland is built almost entirely out of links shorter than that -
/// `/bin/sh -> /bin/busybox` is twelve - so the fast form is the common one,
/// not an optimisation.
pub const FAST_SYMLINK_MAX: u32 = 60;

// The three names below are the *disk format's* names for three of `i_flags`'
// bits - e2fsprogs spells them this way, and `<linux/fs.h>` spells the same bits
// `FS_HUGE_FILE_FL`, `FS_EXTENT_FL` and `FS_INDEX_FL`. Both names are real; the
// driver uses the format's because these are the bits it decides the on-disk
// layout by, while `crate::vfs`'s vocabulary is what a caller passes through
// `FS_IOC_SETFLAGS`. A reader comparing the two lists should know they are the
// same three bits and not six.

/// `i_blocks` is counted in filesystem blocks rather than 512-byte sectors.
/// It applies per inode, and the filesystem-wide feature is what lets Linux
/// set the flag - a file that needs it says so on itself.
pub const INODE_HUGE_FILE_FL: u32 = 1 << 18;
/// The inode's block pointers are an extent tree, not a block map.
pub const INODE_EXTENTS_FL: u32 = 1 << 19;
/// The directory is htree-indexed: block 0 is an index root rather than a
/// plain list of entries, so inserts have to maintain the tree. Reads are
/// immune - the index bytes hide in the slack of `..` and of whole-block
/// fake dirents, which every linear dirent walker skips - and so is removal,
/// which never moves an entry between leaves. Only insertion cares.
pub const INODE_INDEX_FL: u32 = 1 << 12;

/// What an inode's `mode` says it is.
///
/// A format-level fact, not a VFS one: `i_mode`'s type bits *are* the
/// classification, and a reader deciding whether a record is a directory has
/// only these bytes to go on. The kernel's `vfs::NodeKind` is a different
/// enum because it carries the VFS's own extra cases (a device node's kind, an
/// anonymous fd); the conversion between them is `vfs`'s job, and keeping them
/// apart is why this crate can be used by a tool that has no VFS at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    /// `S_IFREG`: a regular file.
    File,
    /// `S_IFDIR`: a directory.
    Dir,
    /// `S_IFLNK`: a symbolic link.
    Symlink,
    /// Any other type - a device, a socket, a FIFO.
    Other,
}

/// Whether `i_mode` names a device node, whose first two block words hold a
/// number rather than pointers.
fn kind_is_device(mode: u16) -> bool {
    matches!(mode & S_IFMT, S_IFCHR | S_IFBLK)
}

/// Decode the device number from an inode's block-pointer area.
///
/// Measured against a real `mke2fs` ext4 (`build/rdev-probe`, read back with
/// `debugfs -R stat` and raw bytes at `i_block`): `mknod ... c 1 3` stores
/// `0x0103` in `i_block[0]`, while `c 136 300` stores the full 32-bit
/// `new_encode_dev` word `0x0010882c` in `i_block[1]`; `b 8 1` uses the old
/// half and `c 4095 1048575` the new. The old form is `(major << 8) | minor`
/// in sixteen bits, which only fits while both halves are below 256; anything
/// wider is in the second word. That is Linux's `old_encode_dev`/`new_encode_dev`
/// split, and a reader that used only one word answered a *different* device
/// for every wide minor - which is most ptys above 255.
pub(crate) fn decode_rdev(bytes: &[u8], mode: u16) -> Option<(u32, u32)> {
    if !kind_is_device(mode) {
        return None;
    }
    let first = crate::util::le32(bytes, 40);
    let second = crate::util::le32(bytes, 44);
    if second != 0 {
        let word = second;
        Some((
            (word & 0x000f_ff00) >> 8,
            (word & 0xff) | ((word >> 12) & 0x000f_ff00),
        ))
    } else {
        // The old encoding: eight bits of major above eight of minor.
        Some(((first >> 8) & 0xff, first & 0xff))
    }
}

/// Store a device number the way ext4 does. The inverse of [`decode_rdev`].
///
/// An old-encoded pair fits in the first word's low sixteen bits; a pair that
/// needs more goes in the second word as the full 32-bit `new_encode_dev`
/// value. `i_block[0]` is left zero in the new shape - that is what the
/// measured image has, and what a reader uses to tell the two apart.
pub(crate) fn encode_rdev(bytes: &mut [u8], (major, minor): (u32, u32)) {
    if major < 256 && minor < 256 {
        crate::util::set32(bytes, 40, (major << 8) | minor);
        crate::util::set32(bytes, 44, 0);
    } else {
        let word = (minor & 0xff) | ((major & 0xfff) << 8) | ((minor & !0xff) << 12);
        crate::util::set32(bytes, 40, 0);
        crate::util::set32(bytes, 44, word);
    }
}

impl InodeData {
    /// An all-zero header: what a handle whose number has been recycled reports
    /// through the doors whose signature carries no error (the stat/timestamp
    /// getters). Zero is not a plausible inode - a live one has a mode - so a
    /// caller sees "nothing here" rather than another file's numbers.
    pub const EMPTY: InodeData = InodeData {
        mode: 0,
        uid: 0,
        gid: 0,
        flags: 0,
        size: 0,
        dir_acl: 0,
        links: 0,
        blocks: 0,
        block: [0; 15],
        rdev: None,
        atime: 0,
        mtime: 0,
        ctime: 0,
        dtime: 0,
        generation: 0,
        file_acl: 0,
    };
}

/// The inode fields this driver reads and writes, decoded out of the table.
#[derive(Clone, Copy)]
pub struct InodeData {
    /// The permission bits and the file type, together as `i_mode` holds them.
    pub mode: u16,
    /// The owner, `i_uid` and `i_gid` - the low sixteen bits of each, which
    /// is all the 128-byte inode has room for and all a user id needs here.
    /// Every node used to answer as root's because nothing wrote these.
    pub uid: u16,
    /// The group, `i_gid`'s low sixteen bits.
    pub gid: u16,
    /// `i_flags`: whether the inode is extent-mapped, indexed, immutable.
    pub flags: u32,
    /// Size in bytes. ext4 splits it across two words four bytes apart in
    /// meaning and a hundred apart on disk: the low one at 4, the high one at
    /// 108 - which is where ext2 keeps `i_dir_acl`. Only a regular file has a
    /// size up there, so any other inode carries the word it came with and
    /// hands it back unchanged.
    pub size: u64,
    /// That word, for everything that is not a regular file.
    pub dir_acl: u32,
    /// In 512-byte sectors, as ext2 counts them - or in filesystem blocks when
    /// the inode is marked `huge_file`.
    pub links: u16,
    /// The blocks this inode occupies, in 512-byte sectors as ext2 counts them.
    pub blocks: u32,
    /// The fifteen block pointers: twelve direct, one indirect, one doubly and
    /// one triply - or, when `flags` says extents, the root of a tree. On a
    /// device node the first one or two words hold `i_rdev` instead
    /// ([`decode_rdev`]); the two uses are exclusive by `i_mode`.
    pub block: [u32; 15],
    /// The device number a character or block node carries, decoded from the
    /// block-pointer area. Linux keeps it in two shapes: the old one in
    /// `i_block[0]` for a pair that fits, and the full `new_encode_dev` word in
    /// `i_block[1]` when either half is too wide. `None` for every other kind -
    /// a node that is not a device has no number to report.
    pub rdev: Option<(u32, u32)>,
    /// Unix seconds, the ext2 on-disk words at 8, 12 and 16. `mtime` is the
    /// one callers decide by - apk judges a cached index fresh by it, and an
    /// epoch of zero read as 1970 sent every `apk add` back to the network.
    /// `atime` is carried but never bumped: no read path here updates it, and
    /// carrying it is what keeps a foreign atime from being zeroed by a
    /// metadata write this driver makes for other reasons.
    pub atime: u32,
    /// When the metadata last changed, in unix seconds.
    pub ctime: u32,
    /// When the contents last changed, in unix seconds. The one callers decide
    /// by: a package tool judges a cached index fresh by it.
    pub mtime: u32,
    /// `i_dtime`, the word at 20: when the inode was released. Linux's
    /// `ext4_free_inode` stamps it as it zeroes the record, and `e2fsck` reads
    /// it to tell a freed inode from one that was never used. It is a field of
    /// this struct rather than a word `parse` skips because `store` rewrites
    /// all 112 parsed bytes on every metadata edit - a word the struct does not
    /// carry is one every write *erases*, which is why live inodes answered
    /// `dtime 0` before it was here.
    pub dtime: u32,
    /// `i_generation`, the word at 100: a cookie tying a directory block's
    /// metadata checksum (and any rename racing an open) to the inode's
    /// history. Carried and written back so a metadata edit neither zeroes
    /// it nor invalidates the checksum folded from it.
    pub generation: u32,
    /// `i_file_acl`, the word at 104: the block holding this inode's external
    /// xattr block, or zero when every attribute fits the inode's extra area.
    /// Carried because `store` rewrites the parsed bytes on every metadata
    /// edit - a word the struct does not carry is one every write erases, and
    /// erasing this one would orphan the external block (leak) or turn the
    /// inode's attributes into ENOENT. The high half of the 48-bit number is
    /// at 118, outside [`INODE_PARSED`]; the driver writes it beside this one
    /// when it allocates or frees an external block.
    pub file_acl: u32,
}

/// The wall clock, in unix seconds - what an inode timestamp is written in.
///
/// A crate that parses and writes ext4 must not own the clock: the kernel reads
/// its RTC anchor, a test wants a deterministic count, and a tool that checks a
/// disk wants the host's. So the clock is a **parameter**, and this is its
/// shape - a plain function pointer, because there is nothing to be generic
/// about and a `dyn` would put an indirection on a path that runs once per
/// metadata write.
///
/// It is deliberately not `Default`-ed to a global: a library whose timestamps
/// silently come from a `static` is the shape that made the kernel's own
/// `now()` need a `#[cfg]` on two architectures.
pub type Clock = fn() -> u32;

/// A clock that never moves: every timestamp is the epoch.
///
/// What a caller gets when it does not care, and what a test gets before it
/// installs one. A file created under it has `mtime = 0` - which is a *lie* on
/// disk (Linux reads 0 as 1970), so the kernel never uses it; it is here for
/// the parsers, whose subject is byte layouts rather than time.
pub fn no_clock() -> u32 {
    0
}

/// The clock the tests use: a counter, so that a created file has an `mtime`
/// and writing it moves the `mtime` - the relation a timestamp test asks about
/// - without depending on the host's wall clock.
///
/// Deterministic beats real: a test that asserted "the mtime is near now()"
/// fails on a machine whose clock is skewed, and proves nothing either way.
#[cfg(any(test, feature = "test-clock"))]
pub fn counting_clock() -> u32 {
    use core::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(1_700_000_000);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl InodeData {
    /// Read an inode record from its on-disk bytes.
    ///
    /// The caller must hand a slice holding every field [`store`](Self::store)
    /// writes - [`INODE_PARSED`] bytes - because the words below are read at
    /// fixed offsets. That is a *caller* contract rather than a disk fact: the
    /// driver reads a whole inode from the table and so always has them, and a
    /// tool that handed a truncated record is asking the wrong question.
    #[debug_requires(
        bytes.len() >= INODE_PARSED,
        "an inode record is parsed from at least INODE_PARSED bytes"
    )]
    pub fn parse(bytes: &[u8]) -> InodeData {
        let mode = le16(bytes, 0);
        let uid = le16(bytes, 2);
        let gid = le16(bytes, 24);
        let high = le32(bytes, INODE_SIZE_HIGH);
        let regular = mode & S_IFMT == S_IFREG;
        InodeData {
            mode,
            uid,
            gid,
            flags: le32(bytes, 32),
            size: if regular {
                le32(bytes, 4) as u64 | ((high as u64) << 32)
            } else {
                le32(bytes, 4) as u64
            },
            dir_acl: high,
            links: le16(bytes, 26),
            blocks: le32(bytes, 28),
            // On a device node the first two words are the number, not block
            // pointers. Keep them zero in the parsed view so a metadata write
            // that re-stores `block` cannot turn a device's number into a
            // pointer to an unrelated block; `rdev` carries the value.
            block: core::array::from_fn(|i| {
                if kind_is_device(mode) && i < 2 {
                    0
                } else {
                    crate::util::le32(bytes, 40 + 4 * i)
                }
            }),
            rdev: decode_rdev(bytes, mode),
            atime: le32(bytes, 8),
            ctime: le32(bytes, 12),
            mtime: le32(bytes, 16),
            dtime: le32(bytes, 20),
            generation: le32(bytes, 100),
            file_acl: le32(bytes, 104),
        }
    }

    /// Write back exactly the fields this driver owns, leaving the rest of the
    /// on-disk inode (times, reserved space) untouched.
    pub fn store(&self, bytes: &mut [u8]) {
        set16(bytes, 0, self.mode);
        set16(bytes, 2, self.uid);
        set16(bytes, 24, self.gid);
        set32(bytes, 4, self.size as u32);
        // The high half of a size, or the word that was there before: writing
        // a directory's ACL field as if it were the top of a size would give
        // every directory a size in exabytes the next time it is read.
        set32(
            bytes,
            INODE_SIZE_HIGH,
            if self.mode & S_IFMT == S_IFREG {
                (self.size >> 32) as u32
            } else {
                self.dir_acl
            },
        );
        set32(bytes, 28, self.blocks);
        set16(bytes, 26, self.links);
        set32(bytes, 32, self.flags);
        // The times ride along parsed-and-stored, so a metadata write this
        // driver makes for its own reasons does not zero what the filesystem
        // had. Which of them move is decided by the operation, not here.
        set32(bytes, 8, self.atime);
        set32(bytes, 12, self.ctime);
        set32(bytes, 16, self.mtime);
        set32(bytes, 20, self.dtime);
        set32(bytes, 100, self.generation);
        set32(bytes, 104, self.file_acl);
        for (i, value) in self.block.iter().enumerate() {
            set32(bytes, 40 + 4 * i, *value);
        }
        if let Some(pair) = self.rdev {
            encode_rdev(bytes, pair);
        }
    }

    /// What this inode is, from its mode's type bits.
    pub fn kind(&self) -> NodeKind {
        match self.mode & S_IFMT {
            S_IFDIR => NodeKind::Dir,
            S_IFCHR | S_IFBLK => NodeKind::Other,
            // A link is a node in its own right, not a file that happens to
            // hold text: resolution treats it as a name to follow, and the
            // fifteen block pointers hold its target rather than data.
            S_IFLNK => NodeKind::Symlink,
            // Regular files, and the node types this kernel has no use for -
            // fifos, sockets, block devices - which read as plain files until
            // something opens one and finds out otherwise.
            _ => NodeKind::File,
        }
    }

    /// Whether the target of a symbolic link lives inside the inode itself.
    ///
    /// The format's rule: a link that fits in the block-pointer area is stored
    /// there and has no blocks allocated, which is exactly what `i_blocks == 0`
    /// says. A longer target is written into data blocks like a file's, and
    /// `i_blocks` counts them.
    pub fn is_fast_symlink(&self) -> bool {
        self.size <= FAST_SYMLINK_MAX as u64 && self.blocks == 0
    }
}

// ---- inline-data bodies, measured on `mke2fs -O inline_data` (§3.59) ----

/// Where the 60 bytes an inline inode keeps in `i_block` begin: right after
/// the 40 bytes of mode, size, times, links, block count and flags.
pub const INLINE_BODY_OFFSET: usize = 40;
/// How many bytes `i_block` gives an inline body: the fifteen block pointers,
/// which an inline inode reads as raw bytes instead.
pub const INLINE_BODY_LEN: usize = 60;

/// The `i_block` bytes of an inline inode.
pub fn inline_body(record: &[u8]) -> Option<&[u8]> {
    if record.len() < INLINE_BODY_OFFSET + INLINE_BODY_LEN {
        return None;
    }
    Some(&record[INLINE_BODY_OFFSET..INLINE_BODY_OFFSET + INLINE_BODY_LEN])
}

/// The body of an inline regular file or symbolic link of `size` bytes: the
/// first 60 are `i_block`, and a tail beyond that is the value of the inode's
/// `system.data` entry (measured: 70 = 60 + 10, 100 = 60 + 40, 120 = 60 + 60).
///
/// `None` is a record that does not carry the tail it promises - the honest
/// answer to a corrupt inline inode, since the bytes to return would otherwise
/// have to be invented.
pub fn inline_data(record: &[u8], size: usize) -> Option<Vec<u8>> {
    let body = inline_body(record)?;
    if size <= INLINE_BODY_LEN {
        return Some(body[..size].to_vec());
    }
    let tail_len = size - INLINE_BODY_LEN;
    let tail = crate::xattr::system_data(record)?;
    if tail.len() != tail_len {
        return None;
    }
    let mut value = body.to_vec();
    value.extend_from_slice(tail);
    Some(value)
}

/// The parent inode number an inline directory keeps in its first four bytes.
pub fn inline_dir_parent(record: &[u8]) -> Option<u32> {
    let body = inline_body(record)?;
    Some(le32(body, 0))
}

/// The entries an inline directory holds: the bytes after its four-byte parent
/// word, through `size`. There are no `.`/`..` entries on disk (measured: a
/// two-entry directory's body is exactly the parent word then the two real
/// entries), so the reader supplies those itself.
pub fn inline_dir_body(record: &[u8], size: usize) -> Option<&[u8]> {
    let body = inline_body(record)?;
    if !(4..=INLINE_BODY_LEN).contains(&size) {
        return None;
    }
    Some(&body[4..size])
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    /// The precondition fires on a truncated record.
    ///
    /// Without the `#[debug_requires]`, `parse` indexes past the end of a short
    /// slice and panics with "range end index 112 out of range for slice of
    /// length 8" - true, and silent about which caller got what wrong. That is
    /// the difference the contract is for, and it is why this test asserts on
    /// the *message* rather than merely on the panic.
    #[test]
    #[should_panic(expected = "INODE_PARSED")]
    fn a_truncated_inode_record_trips_its_precondition() {
        let _ = InodeData::parse(&[0u8; 8]);
    }

    /// And it does not fire on the length it requires - the half that keeps a
    /// contract from being a check nobody can pass.
    #[test]
    fn a_full_record_passes_it() {
        let _ = InodeData::parse(&[0u8; INODE_PARSED]);
    }
}

#[cfg(test)]
mod device_tests {
    use super::*;

    /// One measured row from a real `mke2fs` ext4 image: `mknod c 1 3` puts the
    /// old-encoded pair `0x0103` in `i_block[0]` and leaves the next word zero;
    /// `c 136 300` puts the full `new_encode_dev` word `0x0010882c` in
    /// `i_block[1]`; `b 8 1` is old; `c 4095 1048575` fills the word. The
    /// counterfactual is a reader that checks only one word: it reads `136:44`
    /// for the pts and `0:0` for the wide node - two other devices.
    #[test]
    fn device_numbers_decode_from_the_word_the_format_chose() {
        for (mode, first, second, want) in [
            (S_IFCHR, 0x0103, 0, Some((1, 3))),
            (S_IFCHR, 0, 0x0010_882c, Some((136, 300))),
            (S_IFBLK, 0x0801, 0, Some((8, 1))),
            (S_IFCHR, 0, 0xffff_ffff, Some((4095, 1_048_575))),
        ] {
            let mut bytes = [0u8; INODE_PARSED];
            crate::util::set16(&mut bytes, 0, mode);
            crate::util::set32(&mut bytes, 40, first);
            crate::util::set32(&mut bytes, 44, second);
            assert_eq!(decode_rdev(&bytes, mode), want, "mode {mode:#x}");
        }
    }

    /// A regular file's first two words are block pointers, not a number: even
    /// when they happen to hold a plausible `0x0103`, asking for `rdev` must
    /// answer `None` or `stat` would describe a file as a device.
    #[test]
    fn a_regular_file_has_no_device_number() {
        let mut bytes = [0u8; INODE_PARSED];
        crate::util::set16(&mut bytes, 0, S_IFREG);
        crate::util::set32(&mut bytes, 40, 0x0103);
        assert_eq!(decode_rdev(&bytes, S_IFREG), None);
    }

    /// Encoding then decoding is a round trip in both shapes, and the words a
    /// store writes are the ones the measured image carries - not merely a
    /// number that decodes back to itself.
    #[test]
    fn a_stored_device_number_round_trips_through_the_format_words() {
        for (pair, want_first, want_second) in [
            ((1, 3), 0x0103, 0),
            ((8, 1), 0x0801, 0),
            ((136, 300), 0, 0x0010_882c),
            ((4095, 1_048_575), 0, 0xffff_ffff),
        ] {
            let mut bytes = [0u8; INODE_PARSED];
            encode_rdev(&mut bytes, pair);
            assert_eq!(crate::util::le32(&bytes, 40), want_first, "first {pair:?}");
            assert_eq!(
                crate::util::le32(&bytes, 44),
                want_second,
                "second {pair:?}"
            );
            assert_eq!(decode_rdev(&bytes, S_IFCHR), Some(pair));
        }
    }
}

#[cfg(test)]
mod inline_tests {
    //! The inline bodies, against the exact records a measured
    //! `mke2fs -O inline_data` image holds (§3.59). The bytes are embedded
    //! rather than rebuilt from the format because they are the measurement: a
    //! constructor here would only test this module's reading of itself.

    use super::*;
    use crate::dirent::dir_walk_at;
    use alloc::vec;

    const F_3_BYTES: &str = "a481000003000000d2e40a6bd2e40a6bd2e40a6b0000000000000100000000000000001000000000696e6c0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000d2e40a6b000000000000000000000000000002ea04075c0000000000000000000000000064617461000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";
    const V_70_BYTES: &str = "a48100004600000012e50a6b12e50a6b12e50a6b00000000000001000000000000000010000000004b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b4b000000000000000000000000000000000000000000000000000000002000000000000000000000000000000012e50a6b000000000000000000000000000002ea04075000000000000a00000000000000646174610000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000004b4b4b4b4b4b4b4b4b4b0000";
    const DIR_A_B: &str = "ed4100003c000000d2e40a6bd2e40a6bd2e40a6b0000000000000200000000000000001000000000020000000f0000000c00010161000000100000002c0001016200000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000d2e40a6b000000000000000000000000000002ea04075c0000000000000000000000000064617461000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";

    fn record(hex: &str) -> Vec<u8> {
        (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).expect("measured hex"))
            .collect()
    }

    /// Three bytes fit entirely in `i_block`; the `system.data` marker is there
    /// with `value_size= 0`.
    #[test]
    fn a_three_byte_file_is_its_iblock_bytes() {
        let rec = record(F_3_BYTES);
        assert_eq!(inline_data(&rec, 3), Some(b"inl".to_vec()));
        assert_eq!(
            crate::xattr::system_data(&rec),
            Some(&b""[..]),
            "the marker has no tail"
        );
    }

    /// Seventy bytes: the first sixty are `i_block`, the other ten are the
    /// `system.data` value measured at `IFIRST + 0x50`.
    #[test]
    fn a_seventy_byte_file_splits_at_sixty() {
        let rec = record(V_70_BYTES);
        let tail = crate::xattr::system_data(&rec).expect("system.data");
        assert_eq!(tail.len(), 10);
        assert_eq!(tail, &[0x4b; 10]);
        assert_eq!(inline_data(&rec, 70), Some(vec![0x4b; 70]));
        // The record describes 70 bytes; asking for more is a record whose
        // tail does not match, not a longer body.
        assert_eq!(inline_data(&rec, 150), None);
    }

    /// A directory's body is its parent's number and then the real entries;
    /// there are no `.`/`..` entries to find on disk.
    #[test]
    fn an_inline_directory_stores_no_dot_entries() {
        let rec = record(DIR_A_B);
        assert_eq!(inline_dir_parent(&rec), Some(2));
        let body = inline_dir_body(&rec, 60).expect("60-byte directory body");
        assert_eq!(body.len(), 56);
        assert_eq!(crate::dirent::dir_find(body, "a"), Some(15));
        assert_eq!(crate::dirent::dir_find(body, "b"), Some(16));
        assert_eq!(crate::dirent::dir_find(body, "."), None);
        let mut walked = Vec::new();
        dir_walk_at(body, |at, ino, ftype, name| {
            walked.push((at, ino, ftype, name.to_vec()));
            true
        });
        assert_eq!(
            walked,
            vec![
                (0, 15, FT_REG, b"a".to_vec()),
                (12, 16, FT_REG, b"b".to_vec()),
            ]
        );
        assert_eq!(inline_dir_body(&rec, 61), None, "past the i_block room");
        assert_eq!(inline_dir_body(&rec, 3), None, "below the parent word");
    }
}
