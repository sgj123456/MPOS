//! The superblock and its group descriptors: the geometry every other reader needs.

use crate::inode::MAGIC;

/// Where the superblock sits: 1024 bytes into the filesystem, because block 0
/// holds the boot sector on every ext filesystem that was ever made.
pub const SUPERBLOCK_AT: u64 = 1024;
/// How many bytes a primary superblock occupies.
pub const SUPERBLOCK_BYTES: usize = 1024;
/// A group descriptor's size before `64BIT`: 32 bytes on disk.
pub const GROUP_DESC_BYTES: usize = 32;
/// The largest descriptor a 64-bit filesystem may use.
pub const GROUP_DESC_BYTES_MAX: usize = 64;
use crate::util::{le16, le32};
/// Directory entries carry a type byte.
pub const INCOMPAT_FILETYPE: u32 = 1 << 1;
/// The journal holds transactions that were never applied. A filesystem in
/// this state is not merely one we choose not to write - it is mid-repair,
/// and writing over it is the one thing guaranteed to lose data.
pub const INCOMPAT_RECOVER: u32 = 1 << 2;
/// Inodes map their data with extent trees instead of block maps.
pub const INCOMPAT_EXTENTS: u32 = 1 << 6;
/// Block numbers are 64 bits wide: group descriptors grow to 64 bytes to hold
/// the high halves, and the superblock's block count grows a high word.
pub const INCOMPAT_64BIT: u32 = 1 << 7;
/// The group descriptors are not one contiguous table: they are cut into
/// meta groups of `block_size / desc_size` descriptors, and each meta
/// group's descriptor block sits at the first block of that meta group's
/// first group - so a descriptor's home is a different multiply, not the
/// block after the superblock. The descriptors still name where every
/// bitmap and inode table is, so reads are served; the mount is read-only,
/// because writing a meta_bg volume also has to lay the backup copies the
/// format scatters beyond the primary table (§3.118).
pub const INCOMPAT_META_BG: u32 = 1 << 4;
/// A group's bitmaps and inode table may live outside the group itself. That
/// is harmless here because every reader starts from the descriptor, which
/// still names where they went - unlike `META_BG`, which moves the
/// descriptors themselves out of the block following the superblock.
pub const INCOMPAT_FLEX_BG: u32 = 1 << 9;
/// A filesystem may keep a checksum seed in the superblock. It only matters
/// to whoever recomputes metadata checksums, which the write paths do.
pub const INCOMPAT_CSUM_SEED: u32 = 1 << 13;
/// Directory indexes may grow deeper than the one intermediate level this
/// driver maintains. Reads are a linear walk and do not care; only insertion
/// into a directory that actually needs the extra level would.
pub const INCOMPAT_LARGEDIR: u32 = 1 << 14;
/// An attribute value too large for the inode's extra area or for one xattr
/// block lives in an inode of its own, which the entry names by number
/// (`e_value_inum`) instead of by offset. The driver reads and writes that
/// shape, always at the reference count a single owner has: the hidden inode's
/// link count is its number of owners, so sharing one value between inodes is
/// a separate promise this driver does not make.
pub const INCOMPAT_EA_INODE: u32 = 1 << 10;
/// A small enough file or directory keeps its bytes inside the inode record
/// itself: a regular file's first 60 bytes are the raw `i_block` area and any
/// tail is the value of a `system.data` attribute; a directory starts with its
/// parent's inode number followed by the entries, and carries no `.`/`..`
/// entries at all (the reader has to supply those). The bodies are read here;
/// growing one past its room converts it to an extent-mapped inode, which this
/// driver does not write - so the volume mounts read-only (§3.59).
pub const INCOMPAT_INLINE_DATA: u32 = 1 << 15;
/// The incompatible features this driver understands and can honour.
pub const INCOMPAT_SUPPORTED: u32 = INCOMPAT_FILETYPE
    | INCOMPAT_RECOVER
    | INCOMPAT_META_BG
    | INCOMPAT_EXTENTS
    | INCOMPAT_64BIT
    | INCOMPAT_FLEX_BG
    | INCOMPAT_CSUM_SEED
    | INCOMPAT_LARGEDIR
    | INCOMPAT_EA_INODE
    | INCOMPAT_INLINE_DATA;
/// The ones it understands well enough to refuse: each of them redefines what
/// a block or an inode *means* - compressed, encrypted - so reading past the
/// refusal would hand back the wrong bytes, and refusing costs one error at
/// mount. (Inline bodies left this list when this driver learned to read them:
/// an inline volume now mounts read-only, because growing an inline body into
/// an extent-mapped one is the write this driver does not have.)
pub const INCOMPAT_REFUSED: u32 = (1 << 0)    // COMPRESSION
    | (1 << 3)                            // JOURNAL_DEV
    | (1 << 8)                            // MMP
    | (1 << 12)                           // DIRDATA
    | (1 << 16)                           // ENCRYPT
    | (1 << 17); // CASEFOLD
/// The volume allocates in clusters rather than blocks: a block bitmap bit is
/// a cluster, the descriptor's free count is clusters, and the superblock's
/// total is blocks. This driver reads such a volume, but its allocator is
/// block-based, so the mount is read-only (§3.72).
pub const ROCOMPAT_BIGALLOC: u32 = 1 << 9;
/// The superblock and group descriptors are backed up only in groups 0, 1 and
/// the powers of 3, 5 and 7 - not in every group - so laying down a group's
/// bitmap has to know which groups carry a copy of the metadata the volume's
/// own accounting leaves out of its free count.
pub const ROCOMPAT_SPARSE_SUPER: u32 = 1 << 0;
/// Everything this driver can at least read unchanged: directory indexes,
/// files past 2 GiB, directories past 65000 links, inodes with extra space.
pub const ROCOMPAT_SUPPORTED: u32 = (1 << 0)  // SPARSE_SUPER
    | (1 << 1)                            // LARGE_FILE
    | (1 << 2)                            // BTREE_DIR (DIR_INDEX)
    | (1 << 3)                            // HUGE_FILE
    | (1 << 4)                            // GDT_CSUM
    | (1 << 5)                            // DIR_NLINK
    | (1 << 6)                            // EXTRA_ISIZE
    | (1 << 8)                            // QUOTA
    | (1 << 10)                           // METADATA_CSUM
    | (1 << 13)                           // PROJECT
    | ROCOMPAT_BIGALLOC
    | ROCOMPAT_ORPHAN_PRESENT;
/// Read-only-compatible features that change the unit of allocation or the
/// meaning of a file's contents, and so cannot be read correctly by a driver
/// that does not implement them.
pub const ROCOMPAT_REFUSED: u32 = (1 << 7)    // HAS_SNAPSHOT
    | (1 << 11)                           // REPLICA
    | (1 << 15); // VERITY
/// The volume has orphan-file entries a mount must release: inodes that were
/// unlinked while still open when the machine went down. The mount reads the
/// file, frees every inode the entries name, clears them and clears this bit
/// (§3.70) - so the feature is a cleanup job, not a refusal.
pub const ROCOMPAT_ORPHAN_PRESENT: u32 = 1 << 16;
/// Metadata carries checksums this driver neither verifies nor recomputes.
/// Reading is fine - a checksum is not data - but every write would leave a
/// stale one behind, and a Linux that later mounts the image would trust it.
pub const ROCOMPAT_METADATA_CSUM: u32 = 1 << 10;
/// Group descriptors carry a checksum, for the same reason and with the same
/// consequence: `bump_free` rewrites a descriptor on every allocation.
pub const ROCOMPAT_GDT_CSUM: u32 = 1 << 4;
/// The compatible features, which by their own definition a reader may
/// ignore - except the two that decide whether writing is safe at all:
/// a filesystem with a journal must not be written by a driver that does not
/// maintain the journal, and one whose mount state says it was not unmounted
/// cleanly may be mid-repair. Both force the read-only answer below.
pub const COMPAT_DIR_PREALLOC: u32 = 1 << 0;
/// The obsolete "imagic inodes" feature, which changes what an inode's bytes
/// mean.
pub const COMPAT_IMAGIC_INODES: u32 = 1 << 1;
/// A journal is present. Readable without replay, as long as the filesystem
/// was left clean - which the mount checks.
pub const COMPAT_HAS_JOURNAL: u32 = 1 << 2;
/// Inodes may carry extended attributes in their overflow space.
pub const COMPAT_EXTENDED_ATTR: u32 = 1 << 3;
/// The reserved inode that lets the filesystem grow online.
pub const COMPAT_RESIZE_INODE: u32 = 1 << 4;
/// Directories may carry a hash tree instead of being one linear list.
pub const COMPAT_DIR_INDEX: u32 = 1 << 5;
/// The modern orphan tracking: deleted-open inodes chained through inode 11
/// instead of the classic list head. This driver frees at unlink and never
/// writes either form, so seeing the bit costs nothing - but it is a named
/// bit, not a mystery, and the mount table stays honest about it.
pub const COMPAT_ORPHAN_FILE: u32 = 1 << 12;
/// The superblock and descriptor backups live only in group 0 and the two
/// groups `s_backup_bgs` names (bytes 0x24C and 0x250), not in every power of
/// 3, 5 and 7. `mke2fs` sets it *with* `sparse_super`, so a reader that only
/// looked at `sparse_super` would mark six phantom backup groups on an
/// eight-group image and leave the real ones' copies out of their bitmaps.
pub const COMPAT_SPARSE_SUPER2: u32 = 1 << 9;
/// The compat bits this driver can see and still honour: prealloc and attr
/// and dir-index and resize are writes it simply does not make use of;
/// a journal's own blocks are read by the mount's replay (§3.60, §3.61). `imagic`
/// redefines what the reserved inodes *are*, so it joins the refused set
/// below rather than this one.
pub const COMPAT_SUPPORTED: u32 = COMPAT_DIR_PREALLOC
    | COMPAT_HAS_JOURNAL
    | COMPAT_EXTENDED_ATTR
    | COMPAT_RESIZE_INODE
    | COMPAT_DIR_INDEX
    | COMPAT_ORPHAN_FILE
    | COMPAT_SPARSE_SUPER2;
/// Compatible features this reader refuses, because honouring them would mean
/// interpreting bytes differently than it does.
pub const COMPAT_REFUSED: u32 = COMPAT_IMAGIC_INODES;
/// `EXT2_VALID_FS`: `s_state` without it means the volume was not unmounted
/// cleanly - the crash marker every fsck honors.
pub const STATE_VALID_FS: u16 = 0x0001;

/// `EXT2_FLAGS_UNSIGNED_HASH` in the superblock: the tree's hashes were made
/// with unsigned character semantics, which renumbers the stored hash
/// version from the signed variants onto the unsigned ones.
pub const SB_FLAGS_UNSIGNED_HASH: u32 = 1 << 1;

/// The fields of the on-disk superblock this driver keeps.
pub struct Super {
    /// The inode count the superblock advertises.
    pub inodes_count: u32,
    /// Blocks in the whole filesystem, high word included. A 64-bit image
    /// writes its size in two places, and a driver that reads only the low
    /// one sees a 4 TiB filesystem as a zero-block one - or, worse, as a
    /// plausible small one whose every block number is past its own end.
    pub blocks_count: u64,
    /// The first block that holds data: 1 on a 1 KiB filesystem (block 0 holds
    /// the boot sector), 0 on every larger one.
    pub first_data_block: u32,
    /// `log2` of the block size, so block size is `1024 << this`.
    pub log_block_size: u32,
    /// `log2` of the allocation cluster relative to 1024 bytes, present only
    /// on a `bigalloc` volume: one bitmap bit and one allocation covers
    /// `1 << (log_cluster_size - log_block_size)` blocks. Read here so the
    /// group checks fold the right number of bits and `statfs` reports blocks
    /// while the descriptor counts clusters (§3.72).
    pub log_cluster_size: u32,
    /// Blocks in each block group.
    pub blocks_per_group: u32,
    /// Inodes in each block group.
    pub inodes_per_group: u32,
    /// The first inode number a caller may allocate; below it are reserved.
    pub first_ino: u32,
    /// Bytes per inode record - 128, or more when xattrs need the room.
    pub inode_size: u16,
    /// Bytes per group descriptor: 32 for ext2, 64 once `64bit` is on, which
    /// is where the high halves of the bitmap and inode-table pointers live.
    /// Every walk of the descriptor table is strided by this, not by 32.
    pub desc_size: u16,
    /// The descriptor table is cut into meta block groups rather than being
    /// one contiguous run (`meta_bg`, incompat bit 4). Reads ask
    /// `Super::group_desc_loc` instead of assuming the block after the
    /// superblock; the mount is read-only (§3.118).
    pub has_meta_bg: bool,
    /// The first meta block group laid out the `meta_bg` way
    /// (`s_first_meta_bg`, byte 260): the groups before it still sit in the
    /// old contiguous table, so a driver that honours the feature must read
    /// both shapes from one volume.
    pub first_meta_bg: u32,
    /// Inodes map data with extent trees. It is a property of the filesystem,
    /// not of an inode: a file created here has to be born extent-mapped or a
    /// Linux that later mounts the image finds a block map where the feature
    /// flags promised a tree.
    pub has_extents: bool,
    /// Block numbers and block counts are 64 bits wide.
    pub has_64bit: bool,
    /// An oversized attribute value may live in an inode of its own, named by
    /// the entry's `e_value_inum`. Writing one is a promise the filesystem
    /// makes with this bit, so a value too large for the inline layouts is
    /// only moved there when it is set; otherwise the honest answer is
    /// `ENOSPC`.
    pub has_ea_inode: bool,
    /// Inline data is allowed: a regular file or a directory small enough keeps
    /// its body in the inode record instead of in blocks, and a directory's
    /// body carries no `.`/`..` entries. Read here so the mount can serve the
    /// bodies and refuse the writes that would grow one (§3.59).
    pub has_inline_data: bool,
    /// Allocation and the group bitmaps count **clusters** while the file's
    /// extents keep block numbers; `i_blocks` charges whole clusters. Writes
    /// are cluster-allocated since §3.89, so such a volume mounts read-write;
    /// kept as a field because both the allocator and the accounting ask.
    pub has_bigalloc: bool,
    /// Whether this filesystem must stay read-only however it was mounted.
    /// Checksums this driver cannot recompute, or a journal with unapplied
    /// transactions, make every write a corruption - so the mount that asked
    /// for read-write gets read-only, and says so through `statfs` and every
    /// refused write rather than by failing outright: an image worth reading
    /// is worth reading.
    pub must_read_only: bool,
    /// Whether this filesystem carries a journal at all. Read here so the
    /// mount can replay a committed log before it hands the volume out.
    pub has_journal: bool,
    /// Whether the journal (or the volume, in the journal's absence) says a
    /// transaction may be unapplied: `RECOVER`, or a volume that never
    /// recorded a clean unmount. The mount replays when this is set and keeps
    /// the volume read-only when the log cannot be read (§3.61).
    pub needs_recovery: bool,
    /// Whether the superblock's own checksum is the one its bytes produce.
    /// A stale one keeps the volume read-only even after a journal replay:
    /// the replay does not repair a volume that arrived disagreeing with
    /// itself (§3.61).
    pub metadata_csum_ok: bool,
    /// `metadata_csum`: every structure's checksum is the CRC-32C chain
    /// below. `GDT_CSUM` (`uninit_bg`): the same idea in the older, weaker
    /// CRC-16 spelling. The write paths branch on these constantly.
    pub has_metadata_csum: bool,
    /// Whether the group descriptors carry checksums, which a writer must
    /// recompute when it edits one.
    pub has_gdt_csum: bool,
    /// The filesystem's UUID (`s_uuid`, offset 104). Every metadata checksum
    /// seeds from it - the group descriptors' CRC-16 literally folds its
    /// bytes in - so a driver that recomputes checksums has to know it, and
    /// a driver that reads them cannot place the descriptors' tails without
    /// it either.
    pub uuid: [u8; 16],
    /// The seed the metadata checksums start from: `s_checksum_seed` (offset
    /// 624, where the grown rev-1 superblock carries it) when the
    /// `metadata_csum_seed` bit says it is written down, and
    /// otherwise the CRC-32C of the UUID itself - the same answer from two
    /// places, which is why an image copied with a new UUID and the old seed
    /// left in place fails every checksum inside it.
    pub csum_seed: u32,
    /// The htree hash seed: four words at `s_hash_seed` (offset 236, past
    /// the journal fields the rev-1 layout grew), salt shared by every
    /// directory index on this filesystem.
    pub hash_seed: [u32; 4],
    /// Whether those indexes were built with unsigned character semantics -
    /// the `s_flags` bit (offset 352) Linux records the first time it mounts
    /// a filesystem whose hash flavor was never written down. A filesystem
    /// that says nothing, like this image's, reads as signed.
    pub hash_unsigned: bool,
    /// The superblock's own home: block and offset within it. It moves with
    /// the block size, so the free counters can be rewritten in place later.
    pub sb_block: u64,
    /// Where the superblock was found, relative to the filesystem's start.
    pub sb_off: usize,
    /// The inode that holds the orphan file (`s_orphan_file_inum`, byte 640);
    /// zero when the volume carries no orphan file.
    pub orphan_file_ino: u32,
    /// Blocks a `resize_inode` volume reserves in pieces beside the primary
    /// descriptor table so it can grow without moving anything
    /// (`s_reserved_gdt_blocks`, byte 206). They are allocated when the
    /// volume is made - a backup group lays one descriptor table plus this
    /// many blocks of room - so laying a group's bitmap down has to count
    /// them.
    pub reserved_gdt_blocks: u16,
    /// `log2` of the groups that share one allocation bitmap/tables family
    /// (`s_log_groups_per_flex`, byte 372) on a `flex_bg` volume: the
    /// metadata of a flex's members lives in the flex's first group, so a
    /// member's own bitmap may contain no metadata at all. Zero on every
    /// volume without the feature.
    pub log_groups_per_flex: u8,
    /// Whether the metadata backups are sparse (see `ROCOMPAT_SPARSE_SUPER`).
    pub has_sparse_super: bool,
    /// Whether the backups are *sparse_super2*: only group 0 and the two
    /// groups `backup_bgs` names carry a copy, overriding `has_sparse_super`'s
    /// powers-of-3/5/7 rule (the two bits are set together by `mke2fs`).
    pub has_sparse_super2: bool,
    /// The two groups besides 0 that carry a backup under `sparse_super2`
    /// (`s_backup_bgs`, bytes 0x24C and 0x250).
    pub backup_bgs: [u32; 2],
    /// Whether groups of a flex share one family of metadata blocks.
    pub has_flex_bg: bool,
    /// The orphan file has entries a mount must release before the volume may
    /// be used (`orphan_present`, ro_compat bit 16). The mount frees every
    /// inode the entries name, clears them and clears this bit (§3.70).
    pub orphan_present: bool,
    /// The head of the classic orphan list (`s_last_orphan`, byte 232): an
    /// inode whose `i_dtime` names the next orphan and zero ends the list.
    /// The mount releases the chain before the volume is handed out (§3.71).
    pub last_orphan: u32,
}

impl Super {
    /// The block size this superblock describes: `1024 << log_block_size`.
    ///
    /// The unit every other offset in the format is relative to, which is why
    /// it is a method here rather than a constant a caller recomputes.
    pub fn block_size(&self) -> usize {
        1024usize << self.log_block_size
    }

    /// Blocks per allocation cluster: one on every volume without `bigalloc`.
    pub fn blocks_per_cluster(&self) -> u32 {
        1u32 << (self.log_cluster_size - self.log_block_size)
    }

    /// Where a group's own descriptor lives: the block and the byte within
    /// it. Without `meta_bg` the descriptor table is one contiguous run in
    /// the block after the superblock, strided by `desc_size`. With it the
    /// table is cut into meta groups of `block_size / desc_size` descriptors,
    /// and each meta group's block sits at the **first block of that meta
    /// group's first group** - so a descriptor's home is a different multiply,
    /// not `index * desc_size`. `s_first_meta_bg` names the first meta group
    /// laid out that way; the ones before it still sit in the old place. This
    /// is the single place both the driver and any reader of an image should
    /// ask (§3.118).
    pub fn group_desc_loc(&self, group: u32) -> (u64, usize) {
        let bs = self.block_size();
        let ds = self.desc_size as usize;
        if self.has_meta_bg {
            let per_block = bs / ds;
            let meta = group as usize / per_block;
            if meta >= self.first_meta_bg as usize {
                let first_group = (meta * per_block) as u64;
                let block = if first_group == 0 {
                    // Group 0's first block is the superblock's home; its
                    // descriptor block is the next one.
                    self.sb_block + 1
                } else {
                    u64::from(self.first_data_block)
                        + first_group * u64::from(self.blocks_per_group)
                };
                return (block, (group as usize % per_block) * ds);
            }
        }
        let at = group as usize * ds;
        (self.sb_block + 1 + (at / bs) as u64, at % bs)
    }

    /// Whether group `g` carries a copy of the superblock and the descriptor
    /// table, i.e. whether its first blocks are metadata the volume's own
    /// accounting leaves out of its free count.
    ///
    /// Two rules are recorded, and the second wins because `mke2fs` sets its
    /// bits together with the first's:
    ///
    ///   * `sparse_super` leaves copies in groups 0, 1 and the powers of 3, 5
    ///     and 7; without the bit every group carries one.
    ///   * `sparse_super2` leaves them only in group 0 and the two groups
    ///     `backup_bgs` names - measured: an eight-group image names 1 and 7,
    ///     and a raw magic scan finds copies at 0, 1 and 7 and nowhere else.
    ///     A reader that only looked at `sparse_super` would mark the powers
    ///     of 3, 5 and 7 as backups and miss the real ones (§3.120).
    ///
    /// This is the single place a group's backup-ness is decided; the driver's
    /// allocator and an image-inspecting example both ask it.
    pub fn is_backup_group(&self, group: u32) -> bool {
        if self.has_sparse_super2 {
            return group == 0 || group == self.backup_bgs[0] || group == self.backup_bgs[1];
        }
        if !self.has_sparse_super {
            return true;
        }
        let is_power = |mut n: u32, p: u32| {
            if n < p {
                return false;
            }
            while n.is_multiple_of(p) {
                n /= p;
            }
            n == 1
        };
        group <= 1 || is_power(group, 3) || is_power(group, 5) || is_power(group, 7)
    }

    /// Decode and validate a superblock.
    ///
    /// The error is a static string because its whole purpose is a boot log line
    /// saying which feature or which inconsistency refused the mount.
    pub fn parse(bytes: &[u8]) -> Result<Super, &'static str> {
        if le16(bytes, 56) != MAGIC {
            return Err("no ext2 magic at byte 1024");
        }
        let log_block_size = le32(bytes, 24);
        if log_block_size > 2 {
            return Err("ext2 block size above 4096 is unsupported");
        }
        // Feature negotiation. Three answers instead of two: a feature this
        // driver cannot read is a refused mount, but one it can read and not
        // maintain - checksums, an unrecovered journal - is a read-only
        // mount. A filesystem worth reading is worth reading, and the answer
        // has to be decided once, here, where the bits are still on screen.
        let incompat = le32(bytes, 96);
        let ro_compat = le32(bytes, 100);
        let compat = le32(bytes, 92);
        if incompat & INCOMPAT_REFUSED != 0
            || ro_compat & ROCOMPAT_REFUSED != 0
            || compat & COMPAT_REFUSED != 0
        {
            return Err("ext4 carries features this driver refuses rather than misreads");
        }
        if incompat & !INCOMPAT_SUPPORTED != 0 || ro_compat & !ROCOMPAT_SUPPORTED != 0 {
            return Err("ext4 carries features this driver does not know about");
        }
        if compat & !COMPAT_SUPPORTED != 0 {
            return Err("ext4 carries compatible features this driver does not know about");
        }
        let has_64bit = incompat & INCOMPAT_64BIT != 0;
        // The UUID on disk is the textual bytes, in order (e2fsprogs writes
        // it as a string, not the mixed-endian of a `uuid_t`), and it is the
        // seed's source as well as the descriptors' salt.
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&bytes[104..120]);
        // `metadata_csum_seed` (incompat 13) means the seed is written down
        // far out in the superblock's grown region - byte 624, where
        // e2fsprogs put it and where `dumpe2fs` reads it from. Without the
        // bit, the seed is the CRC-32C of the UUID from an all-ones start,
        // which is how old images and new agree.
        let csum_seed = crate::csum::csum_seed(
            if incompat & INCOMPAT_CSUM_SEED != 0 {
                Some(le32(bytes, 624))
            } else {
                None
            },
            &uuid,
        );
        // A dirty volume is one a write would finish corrupting: a volume
        // that never recorded a clean unmount may be mid-repair, and a
        // journal with unapplied transactions is a log the mount must read
        // before it may write (§3.60, §3.61). Both answer read-only. A
        // volume carrying a journal that is clean is writable: this driver
        // replays the log's committed prefix at mount today, and its own
        // writes are still unjournaled, which is the named gap.
        let has_journal = compat & COMPAT_HAS_JOURNAL != 0;
        let state = le16(bytes, 58);
        let needs_recovery = incompat & INCOMPAT_RECOVER != 0 || state & STATE_VALID_FS == 0;
        let has_inline_data = incompat & INCOMPAT_INLINE_DATA != 0;
        let has_meta_bg = incompat & INCOMPAT_META_BG != 0;
        let first_meta_bg = le32(bytes, 260);
        let has_bigalloc = ro_compat & ROCOMPAT_BIGALLOC != 0;
        if !has_bigalloc && le32(bytes, 28) != log_block_size {
            return Err("ext2 fragments are unsupported");
        }
        // `s_log_cluster_size` reuses the low byte of the fragment word; the
        // other three are the old fragment size and must stay zero when the
        // feature is set, or the volume is describing two layouts at once.
        let log_cluster_size = u32::from(bytes[28]);
        if has_bigalloc {
            if le32(bytes, 28) >> 8 != 0 {
                return Err("ext4 cluster-size word carries a fragment size");
            }
            // The word is a power of two: the cluster is `1024 << word` bytes,
            // and ext4's ceiling is 256 MiB (e2fsprogs answers "invalid cluster
            // size" at 1 GiB and allocates fine at 8 MiB with 1 KiB blocks).
            // This used to refuse anything over 256 *blocks*, which was a
            // measurement's shadow rather than the format: `mke2fs -b 1024
            // -C 524288` (a 512-block cluster) and `-C 8388608` (8192 blocks)
            // are valid volumes, and the allocator's own arithmetic is in the
            // cluster unit (`docs/notes/` §3.108).
            if log_cluster_size <= log_block_size || log_cluster_size > 18 {
                return Err("ext4 carries a cluster size its block size cannot form");
            }
        }
        let has_orphan_file = compat & COMPAT_ORPHAN_FILE != 0;
        let orphan_present = ro_compat & ROCOMPAT_ORPHAN_PRESENT != 0;
        let orphan_file_ino = le32(bytes, 640);
        let last_orphan = le32(bytes, 232);
        if orphan_present && (!has_orphan_file || orphan_file_ino == 0) {
            return Err("ext4 says orphan_present without an orphan file");
        }
        let metadata_csum_ok = ro_compat & ROCOMPAT_METADATA_CSUM == 0
            || le32(bytes, 1020) == crate::csum::sb_csum(&bytes[..1020]);
        let must_read_only = needs_recovery
            // A `meta_bg` volume's descriptor table is scattered into meta
            // block groups. Reading it is a different multiply (§3.118) and
            // is served here; writing it would also have to lay the backup
            // descriptor copies the format places beyond the primary table,
            // which this driver does not do - so such a volume mounts
            // read-only rather than being refused outright.
            || has_meta_bg
            // An inline body has a ceiling - the inode record's own room - and
            // crossing it converts the inode to extent mapping. The driver now
            // writes that conversion (§3.114, item 442): a body that fits the
            // record is rewritten in place, one that grows past it is moved to
            // blocks and its `system.data` tail dropped. The mount is therefore
            // writable; what remains read-only is a volume whose superblock
            // checksum cannot be trusted or whose log could not be replayed.
            || !metadata_csum_ok
            // The superblock carries a crc32c of its own first 1020 bytes,
            // from a raw all-ones start rather than the volume's seed. A
            // stale one means those bytes already disagree with whoever
            // wrote them; the recompute-on-write that makes fresh writes
            // honest is no reason to trust a volume that arrived lying.
            ;
        let (inode_size, first_ino) = match le32(bytes, 76) {
            0 => (128, 11),
            _ => (le16(bytes, 88) as usize, le32(bytes, 84)),
        };
        if inode_size < 128 {
            return Err("ext2 inode size below 128 bytes is corrupt");
        }
        let first_data_block = le32(bytes, 20);
        let block_size = 1024usize << log_block_size;
        // `s_first_data_block` is 0 or 1 by the format - the block the
        // superblock sits in, which is the first one on a 1024-byte filesystem
        // and the second on the layouts that reserve block 0 for a boot sector.
        // Both halves matter here rather than being tidiness: the recorded
        // position of the superblock is the distance from that block's start to
        // byte 1024, so a claim larger than that distance is not an unusual
        // layout but an underflow, and the pair (1, 4096) is exactly that.
        if first_data_block > 1 || first_data_block as usize * block_size > SUPERBLOCK_AT as usize {
            return Err("ext2 superblock does not sit inside its own first block");
        }
        // The same arithmetic runs the other way when the allocator starts
        // reserving inodes: group 0's first candidate is `s_first_ino` minus
        // one, and a superblock that says nothing is reserved answers zero,
        // which has no minus one.
        if first_ino == 0 {
            return Err("ext2 reserves no inodes, which its own layout cannot mean");
        }
        // The descriptor stride is written down from rev 1 onwards; before
        // that it is 32 by definition, and a zero means "not written down"
        // rather than "no descriptors".
        let desc_size = if le32(bytes, 76) >= 1 && le16(bytes, 254) != 0 {
            le16(bytes, 254)
        } else {
            GROUP_DESC_BYTES as u16
        };
        if !(GROUP_DESC_BYTES as u16..=GROUP_DESC_BYTES_MAX as u16).contains(&desc_size)
            || desc_size % 4 != 0
            || desc_size as usize > block_size
        {
            return Err("ext4 group descriptor size is unusable");
        }
        let sb = Super {
            inodes_count: le32(bytes, 0),
            blocks_count: le32(bytes, 4) as u64
                | if has_64bit {
                    (le32(bytes, 336) as u64) << 32
                } else {
                    0
                },
            first_data_block,
            log_block_size,
            log_cluster_size,
            blocks_per_group: le32(bytes, 32),
            inodes_per_group: le32(bytes, 40),
            first_ino,
            inode_size: inode_size as u16,
            desc_size,
            has_meta_bg,
            first_meta_bg,
            has_extents: incompat & INCOMPAT_EXTENTS != 0,
            has_64bit,
            has_ea_inode: incompat & INCOMPAT_EA_INODE != 0,
            has_inline_data,
            has_bigalloc,
            must_read_only,
            has_journal,
            orphan_file_ino,
            reserved_gdt_blocks: le16(bytes, 206),
            log_groups_per_flex: bytes[372],
            has_sparse_super: ro_compat & ROCOMPAT_SPARSE_SUPER != 0,
            has_sparse_super2: compat & COMPAT_SPARSE_SUPER2 != 0,
            backup_bgs: [le32(bytes, 588), le32(bytes, 592)],
            has_flex_bg: incompat & INCOMPAT_FLEX_BG != 0,
            orphan_present,
            last_orphan,
            needs_recovery,
            metadata_csum_ok,
            has_metadata_csum: ro_compat & ROCOMPAT_METADATA_CSUM != 0,
            has_gdt_csum: ro_compat & ROCOMPAT_GDT_CSUM != 0,
            uuid,
            csum_seed,
            hash_seed: [
                le32(bytes, 236),
                le32(bytes, 240),
                le32(bytes, 244),
                le32(bytes, 248),
            ],
            hash_unsigned: le32(bytes, 352) & SB_FLAGS_UNSIGNED_HASH != 0,
            // The superblock always sits at byte 1024: inside block 1 on a
            // 1 KiB filesystem, inside block 0 on the larger ones. A
            // `bigalloc` 1 KiB volume reports `s_first_data_block = 0`
            // (clusters start at block 0) while its superblock is still in
            // block 1, so the position comes from the block size, not from
            // that word (§3.72).
            sb_block: SUPERBLOCK_AT / block_size as u64,
            sb_off: SUPERBLOCK_AT as usize % block_size,
        };
        // The standard group is eight units per KiB: blocks normally, but
        // clusters on a `bigalloc` volume, where the block count is the
        // cluster count times the ratio.
        let units = sb.blocks_per_group / sb.blocks_per_cluster();
        // The group is a whole number of units and holds at most the standard
        // eight per KiB - but the exact count is the tool's choice, not the
        // format's (`mke2fs` asks 8 per KiB and then steps down in whole
        // eights when a group at the volume's tail cannot hold one: measured
        // 8184 units on a 1 KiB volume with a 256 MiB cluster, §3.110).
        if !sb.blocks_per_group.is_multiple_of(sb.blocks_per_cluster())
            || units < 8
            || units % 8 != 0
            || units > 8 * block_size as u32
        {
            return Err(if sb.blocks_per_cluster() > 1 {
                "ext4 clusters-per-group is not a whole number of units at most eight per KiB"
            } else {
                "ext2 blocks-per-group is not a whole number of units at most eight per KiB"
            });
        }
        if sb.inodes_per_group == 0 {
            return Err("ext2 superblock claims zero inodes per group");
        }
        Ok(sb)
    }
}

/// One group descriptor: where the group's metadata lives, and how much of it
/// is free. Kept as a value read fresh from disk whenever needed - the disk is
/// the authority, and the cache makes re-reading cheap.
#[derive(Clone, Copy)]
pub struct Group {
    /// Where this group's block bitmap lives.
    pub block_bitmap: u64,
    /// Where this group's inode bitmap lives.
    pub inode_bitmap: u64,
    /// The first block of this group's inode table.
    pub inode_table: u64,
    /// Free counts as u32 because `64bit` splits each of them across two
    /// u16s, and a driver that reads only the low one reports a nearly-full
    /// group for one that is nearly empty.
    pub free_blocks: u32,
    /// Inodes free in this group, as its descriptor counts them.
    pub free_inodes: u32,
    /// The descriptor's state word (`bg_flags`): whether its inode bitmap and
    /// table have been laid down yet, and whether its block bitmap has.
    pub flags: u16,
}

/// `bg_flags` bit 0: the group's **inode bitmap and table** are not yet
/// initialized - the descriptor's counts describe a virgin group, and the
/// first inode taken from it must lay them down (§3.102).
pub const GROUP_INODE_UNINIT: u16 = 1 << 0;
/// `bg_flags` bit 1: the group's block bitmap is not yet initialized.
pub const GROUP_BLOCK_UNINIT: u16 = 1 << 1;
/// `bg_flags` bit 2: the group's inode table has been zeroed.
pub const GROUP_INODE_ZEROED: u16 = 1 << 2;

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;
    use crate::csum;
    use crate::util::{set16, set32};
    use alloc::vec;
    use alloc::vec::Vec;

    /// A superblock that parses: revision 0, 1 KiB blocks, no feature bits at
    /// all - the shape an old ext2 has, and the least a driver can be asked
    /// to read. Every test below is this image with one word changed, so what
    /// it refuses is attributable to that word.
    fn minimal() -> Vec<u8> {
        let mut bytes = vec![0u8; SUPERBLOCK_AT as usize];
        set16(&mut bytes, 56, MAGIC);
        set16(&mut bytes, 58, STATE_VALID_FS);
        set32(&mut bytes, 32, 8 * 1024); // blocks_per_group
        set32(&mut bytes, 40, 1024); // inodes_per_group
        bytes
    }

    /// The refusal message of a superblock that does not parse. `Super` has no
    /// `Debug` to hand `unwrap_err`, and the message is the whole answer
    /// anyway.
    fn refusal(bytes: &[u8]) -> &'static str {
        match Super::parse(bytes) {
            Ok(_) => panic!("the superblock parsed, and this test expected a refusal"),
            Err(e) => e,
        }
    }

    /// `meta_bg` moves the descriptor blocks out of the one run that follows
    /// the superblock: each meta group of `block_size / desc_size`
    /// descriptors keeps its block at the **first block of that meta group's
    /// first group**, so a descriptor's home is a different multiply. This is
    /// the arithmetic every reader shares (`Super::group_desc_loc`), pinned on
    /// a synthetic volume rather than an image so the failure names the rule.
    #[test]
    fn a_meta_bg_table_puts_a_descriptor_in_its_meta_groups_first_block() {
        let mut bytes = minimal();
        set32(&mut bytes, 20, 1); // first_data_block: a 1 KiB volume
        set32(&mut bytes, 96, INCOMPAT_META_BG);
        set32(&mut bytes, 260, 0); // s_first_meta_bg: every meta group is new
        let sb = Super::parse(&bytes).expect("a meta_bg volume parses");
        assert!(sb.has_meta_bg);
        assert!(
            sb.must_read_only,
            "writing a meta_bg volume needs the backup layout, so it mounts read-only"
        );
        // 32-byte descriptors on 1 KiB blocks: 32 per block, one meta group
        // every 32 groups, first_meta_bg 0 so group 0 is already the new
        // shape. Group 0's descriptor follows the superblock; group 31 is the
        // last of that block; group 32's block is the first block of group 32,
        // not the next block of a contiguous table.
        assert_eq!(sb.group_desc_loc(0), (sb.sb_block + 1, 0));
        assert_eq!(sb.group_desc_loc(31), (sb.sb_block + 1, 31 * 32));
        let want = u64::from(sb.first_data_block) + 32 * u64::from(sb.blocks_per_group);
        assert_eq!(sb.group_desc_loc(32), (want, 0));
        assert_eq!(sb.group_desc_loc(33), (want, 32));
        // A volume without the bit keeps the old contiguous run.
        let mut plain = minimal();
        set32(&mut plain, 20, 1);
        let plain = Super::parse(&plain).expect("a plain volume parses");
        assert!(!plain.has_meta_bg);
        assert_eq!(plain.group_desc_loc(32), (plain.sb_block + 1 + 1, 0));
    }

    /// Which groups carry a metadata copy is one rule with two shapes, and
    /// the shallow one is wrong when both bits are set: `sparse_super2` names
    /// its two groups beside group 0, and `mke2fs` sets it *with*
    /// `sparse_super`, so the power-of-3/5/7 rule must yield (§3.120, §3.121).
    #[test]
    fn a_backup_group_is_named_by_the_sparse_rule_the_superblock_carries() {
        // No sparse bit at all: every group carries a copy.
        let plain = Super::parse(&minimal()).expect("a plain volume parses");
        assert!(plain.is_backup_group(0) && plain.is_backup_group(7) && plain.is_backup_group(13));

        // `sparse_super`: 0, 1 and the powers of 3, 5 and 7.
        let mut bytes = minimal();
        set32(&mut bytes, 100, ROCOMPAT_SPARSE_SUPER);
        let sb = Super::parse(&bytes).expect("a sparse_super volume parses");
        for g in [0u32, 1, 3, 5, 7, 9, 25, 27] {
            assert!(sb.is_backup_group(g), "group {g} carries a copy");
        }
        for g in [2u32, 4, 6, 8, 10, 26, 28, 31] {
            assert!(!sb.is_backup_group(g), "group {g} carries no copy");
        }

        // `sparse_super2` set beside it: only 0 and the two named groups.
        let mut bytes = minimal();
        set32(&mut bytes, 100, ROCOMPAT_SPARSE_SUPER);
        set32(&mut bytes, 92, COMPAT_SPARSE_SUPER2);
        set32(&mut bytes, 588, 1);
        set32(&mut bytes, 592, 7);
        let sb = Super::parse(&bytes).expect("a sparse_super2 volume parses");
        assert!(sb.has_sparse_super2);
        assert_eq!(sb.backup_bgs, [1, 7]);
        for g in [0u32, 1, 7] {
            assert!(sb.is_backup_group(g), "named group {g} carries a copy");
        }
        for g in [2u32, 3, 5, 6, 9, 25, 27] {
            assert!(!sb.is_backup_group(g), "group {g} carries none");
        }
    }

    /// The block size is a derived word, not an assumed one: ext4 logs it at
    /// byte 24 and its twin (the fragment size) at 28, and a volume may use
    /// 1, 2 or 4 KiB blocks - the driver's arithmetic (`bytes per block`,
    /// `sectors per block`, the inode table's block positions) hangs off it.
    /// The measured reason the word is read rather than assumed: e2fsprogs
    /// happily makes a 4 KiB-block image, and a driver that answered 1024
    /// would index every table and every journal block to the wrong place
    /// (`docs/notes/` §3.76).
    #[test]
    fn a_block_size_is_derived_from_the_superblock_word() {
        let mut bytes = minimal();
        set32(&mut bytes, 24, 2); // 4 KiB
        set32(&mut bytes, 28, 2);
        set32(&mut bytes, 32, 32 * 1024); // blocks per group: eight per KiB
        set32(&mut bytes, 36, 32 * 1024);
        let sb = Super::parse(&bytes).expect("a 4 KiB-block superblock");
        assert_eq!(sb.block_size(), 4096, "4 KiB blocks");
        assert_eq!(sb.blocks_per_cluster(), 1, "no clusters without bigalloc");
        assert_eq!(sb.sb_off, 1024, "the superblock still starts at byte 1024");
        assert_eq!(sb.sb_block, 0, "4 KiB blocks put it in block 0");
        set32(&mut bytes, 24, 1); // 2 KiB
        set32(&mut bytes, 28, 1);
        set32(&mut bytes, 32, 16 * 1024);
        set32(&mut bytes, 36, 16 * 1024);
        assert_eq!(
            Super::parse(&bytes)
                .expect("a 2 KiB-block superblock")
                .block_size(),
            2048,
            "2 KiB blocks"
        );
        set32(&mut bytes, 24, 3); // 8 KiB
        set32(&mut bytes, 28, 3);
        set32(&mut bytes, 32, 64 * 1024);
        set32(&mut bytes, 36, 64 * 1024);
        assert_eq!(
            refusal(&bytes),
            "ext2 block size above 4096 is unsupported",
            "a block size this machine's pages cannot carry is refused, not truncated"
        );
    }

    /// The buffer has to reach the `s_hash_flags` word the parse always reads
    /// (offset 352), which is why it is a whole superblock and not 60 bytes.
    #[test]
    fn a_minimal_superblock_parses_and_says_what_it_is() {
        let sb = Super::parse(&minimal()).expect("a minimal ext2 superblock");
        assert_eq!(sb.log_block_size, 0);
        assert_eq!(sb.inode_size, 128);
        assert_eq!(sb.first_ino, 11);
        assert_eq!(sb.blocks_per_group, 8192);
        assert_eq!(sb.inodes_per_group, 1024);
        assert_eq!(sb.desc_size, GROUP_DESC_BYTES as u16);
        assert!(!sb.has_extents, "no extents bit, no extent trees");
        assert!(!sb.has_64bit);
        assert!(!sb.has_journal);
        assert!(!sb.must_read_only, "a clean ext2 is writable");
        // The superblock is at byte 1024, which on a 1 KiB filesystem is block
        // 1's first byte - wherever `s_first_data_block` points (a `bigalloc`
        // 1 KiB volume says 0, and its superblock is still in block 1).
        assert_eq!(sb.sb_block, 1);
        assert_eq!(sb.sb_off, 0);
    }

    /// The magic is the first word asked about: without it the bytes are not
    /// a superblock at all, and no later field is worth reading.
    #[test]
    fn a_wrong_magic_is_refused_before_anything_else() {
        let mut bytes = minimal();
        set16(&mut bytes, 56, 0x1234);
        assert_eq!(refusal(&bytes), "no ext2 magic at byte 1024");
    }

    /// One word per refusal, so a mount that fails says which word failed.
    #[test]
    fn each_field_the_driver_cannot_read_is_refused_by_its_own_name() {
        let mut bytes = minimal();
        set32(&mut bytes, 24, 3); // 8 KiB blocks
        assert_eq!(refusal(&bytes), "ext2 block size above 4096 is unsupported");

        let mut bytes = minimal();
        set32(&mut bytes, 28, 1); // fragments differ from blocks
        assert_eq!(refusal(&bytes), "ext2 fragments are unsupported");

        // A feature this driver understands well enough to refuse.
        let mut bytes = minimal();
        set32(&mut bytes, 96, 1 << 16); // INCOMPAT_ENCRYPT
        assert_eq!(
            refusal(&bytes),
            "ext4 carries features this driver refuses rather than misreads"
        );

        // A feature nobody here has heard of.
        let mut bytes = minimal();
        set32(&mut bytes, 96, 1 << 20);
        assert_eq!(
            refusal(&bytes),
            "ext4 carries features this driver does not know about"
        );

        let mut bytes = minimal();
        set32(&mut bytes, 100, 1 << 20);
        assert_eq!(
            refusal(&bytes),
            "ext4 carries features this driver does not know about"
        );

        let mut bytes = minimal();
        set32(&mut bytes, 92, 1 << 20);
        assert_eq!(
            refusal(&bytes),
            "ext4 carries compatible features this driver does not know about"
        );
    }

    /// The two group-shape words are not decoration: every walk of the
    /// bitmap and inode table is strided by them.
    #[test]
    fn the_group_shape_is_checked() {
        let mut bytes = minimal();
        set32(&mut bytes, 32, 4095); // not a whole number of units
        assert_eq!(
            refusal(&bytes),
            "ext2 blocks-per-group is not a whole number of units at most eight per KiB"
        );

        let mut bytes = minimal();
        set32(&mut bytes, 40, 0);
        assert_eq!(
            refusal(&bytes),
            "ext2 superblock claims zero inodes per group"
        );
    }

    /// `64bit` puts the high half of the block count - and of every block
    /// number - in a second word, and a driver that ignores it sees a large
    /// filesystem as a small one.
    #[test]
    fn the_64bit_bit_reads_the_high_half_of_the_block_count() {
        let mut bytes = minimal();
        set32(&mut bytes, 96, INCOMPAT_64BIT);
        set32(&mut bytes, 4, 0x1234);
        set32(&mut bytes, 336, 2);
        let sb = Super::parse(&bytes).expect("64bit is a feature it knows");
        assert!(sb.has_64bit);
        assert_eq!(sb.blocks_count, (2u64 << 32) | 0x1234);
    }

    /// The feature bits the driver keeps are read out of the same word.
    #[test]
    fn the_feature_bits_are_read_out_of_their_own_words() {
        let mut bytes = minimal();
        set32(&mut bytes, 96, INCOMPAT_EXTENTS);
        let sb = Super::parse(&bytes).expect("extents are supported");
        assert!(sb.has_extents);

        let mut bytes = minimal();
        set32(&mut bytes, 100, ROCOMPAT_METADATA_CSUM);
        // The superblock's own checksum is the first 1020 bytes from an
        // all-ones start; write the honest one so only the bit is under test.
        let csum = csum::sb_csum(&bytes[..1020]);
        set32(&mut bytes, 1020, csum);
        let sb = Super::parse(&bytes).expect("metadata_csum is readable");
        assert!(sb.has_metadata_csum);
        assert!(!sb.must_read_only, "an honest checksum keeps it writable");
    }

    /// The group's unit count is the **tool's** choice, not the format's: a
    /// 256 MiB cluster on 1 KiB blocks makes `mke2fs` step the group down in
    /// whole eights (8184 units rather than 8192), and the parser must accept
    /// any whole-eight count that fits, while still refusing a group that is
    /// not a whole number of units or exceeds the standard eight per KiB
    /// (`docs/notes/` §3.110).
    #[test]
    fn a_group_steps_down_in_whole_units_and_is_still_a_group() {
        let mut bytes = minimal();
        set32(&mut bytes, 100, ROCOMPAT_BIGALLOC);
        set32(&mut bytes, 4, 8_388_608); // block count
        set32(&mut bytes, 28, 18); // 256 MiB cluster on 1 KiB blocks
        set32(&mut bytes, 32, 8184 * (1 << 18)); // 8184 clusters per group
        let sb = Super::parse(&bytes).expect("a stepped-down group parses");
        assert_eq!(sb.blocks_per_cluster(), 1 << 18, "the 256 MiB cluster");
        // Not a whole number of units is a real refusal.
        set32(&mut bytes, 32, (8184 * (1 << 18)) + 1024);
        assert_eq!(
            refusal(&bytes),
            "ext4 clusters-per-group is not a whole number of units at most eight per KiB"
        );
        // And more than the standard eight units per KiB is refused too.
        set32(&mut bytes, 32, 8192 * (1 << 18) + (1 << 18));
        assert_eq!(
            refusal(&bytes),
            "ext4 clusters-per-group is not a whole number of units at most eight per KiB"
        );
    }

    /// A volume that was not unmounted cleanly is read-only until a mount
    /// replays it; a volume whose journal is clean is writable, because the
    /// replay pass runs before the volume is handed out (§3.61).
    #[test]
    fn a_dirty_volume_waits_for_replay_and_a_clean_journal_does_not() {
        let mut bytes = minimal();
        set16(&mut bytes, 58, 0); // no EXT2_VALID_FS
        let sb = Super::parse(&bytes).expect("a dirty ext2 still parses");
        assert!(sb.needs_recovery, "not cleanly unmounted");
        assert!(sb.must_read_only, "not cleanly unmounted");

        let mut bytes = minimal();
        set32(&mut bytes, 92, COMPAT_HAS_JOURNAL);
        let sb = Super::parse(&bytes).expect("a journalled ext2 still parses");
        assert!(sb.has_journal);
        assert!(!sb.needs_recovery, "the journal is clean");
        assert!(!sb.must_read_only, "a clean journal volume is writable now");

        let mut bytes = minimal();
        set32(&mut bytes, 96, INCOMPAT_RECOVER);
        let sb = Super::parse(&bytes).expect("a pending log still parses");
        assert!(sb.needs_recovery, "a transaction is waiting to be replayed");
        assert!(sb.must_read_only);
    }

    /// A stale `s_checksum` means the first 1020 bytes already disagree with
    /// whoever wrote them, so the volume mounts read-only rather than being
    /// trusted.
    #[test]
    fn a_stale_superblock_checksum_mounts_read_only() {
        let mut bytes = minimal();
        set32(&mut bytes, 100, ROCOMPAT_METADATA_CSUM);
        let csum = csum::sb_csum(&bytes[..1020]);
        set32(&mut bytes, 1020, csum);
        // Change a byte the checksum covers without updating it.
        set32(&mut bytes, 40, 2048);
        let sb = Super::parse(&bytes).expect("the fields still parse");
        assert!(sb.must_read_only);
    }

    /// The recorded position of the superblock is the distance from
    /// `s_first_data_block` to byte 1024; a claim larger than that distance
    /// is not a layout, it is an underflow.
    #[test]
    fn the_superblocks_own_position_is_the_distance_from_its_first_block() {
        let mut bytes = minimal();
        set32(&mut bytes, 20, 1); // 1 KiB blocks: block 1 is the superblock's
        let sb = Super::parse(&bytes).expect("a 1 KiB filesystem may start at 1");
        assert_eq!(sb.sb_block, 1);
        assert_eq!(sb.sb_off, 0, "the superblock sits at the block's start");

        // The same claim on a 4 KiB filesystem puts the superblock 3 KiB
        // before the block it names.
        let mut bytes = minimal();
        set32(&mut bytes, 24, 2); // 4096-byte blocks
        set32(&mut bytes, 28, 2); // fragments agree
        set32(&mut bytes, 32, 8 * 4096);
        set32(&mut bytes, 20, 1);
        assert_eq!(
            refusal(&bytes),
            "ext2 superblock does not sit inside its own first block"
        );
    }

    /// The descriptor stride is written down from revision 1 on; a value
    /// outside the range every format uses is a table no walk can stride.
    #[test]
    fn an_unusable_descriptor_stride_is_refused() {
        let mut bytes = minimal();
        set32(&mut bytes, 76, 1); // revision 1
        set16(&mut bytes, 88, 256); // inode_size
        set32(&mut bytes, 84, 11); // first_ino
        set16(&mut bytes, 254, 100); // not a descriptor size
        assert_eq!(refusal(&bytes), "ext4 group descriptor size is unusable");

        // A revision-1 image with the honest stride reads it from the field.
        let mut bytes = minimal();
        set32(&mut bytes, 76, 1);
        set16(&mut bytes, 254, 64);
        set16(&mut bytes, 88, 256);
        set32(&mut bytes, 84, 11);
        let sb = Super::parse(&bytes).expect("a 64-byte stride is the format's own");
        assert_eq!(sb.desc_size, 64);
        assert_eq!(sb.inode_size, 256);
    }
}
