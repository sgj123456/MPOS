use super::*;
/// How many intermediate index levels below the root this driver walks. One is
/// the shape every ext2/ext4 without the `largedir` feature makes; two is what
/// `largedir` (INCOMPAT_LARGEDIR) permits, and the walker below already
/// descends any number of levels - this is the bound it trusts.
pub(crate) const HTREE_MAX_LEVELS: u8 = 2;

// ---- the directory index (dx) ----
//
// Block 0 of an indexed directory is the index root: "." then ".." - the
// latter's record length stretched over the whole of what follows - then a
// small info structure at offset 24, then the entries. Each entry pairs a
// hash with the logical block of the leaf (or of the next index level down)
// that owns every name hashing below it and above the entry before. Entry 0
// is not a real entry: its two halves are the count and the limit, and its
// block field names the first leaf. An intermediate index block is the same
// shape a level down, introduced by one fake dirent covering the whole
// block, with its entries right behind the 8-byte dirent header. Leaves are
// ordinary dirent blocks - which is why every linear walk of an indexed
// directory works unchanged.

/// The info structure every index root carries at offset 24.
pub(crate) struct DxRoot {
    pub(crate) hash_version: u8,
    pub(crate) indirect_levels: u8,
    /// Where the entries begin: right after the info block, whose length is
    /// itself recorded (and always 8 in every tree anyone has made).
    pub(crate) entries_at: usize,
}

impl DxRoot {
    /// Parse the root's info block, or `None` for an index this driver does
    /// not walk. The caller falls back to a linear insert and lets the flag
    /// go, which is what Linux's own checksum-less fallback does.
    pub(crate) fn parse(page: &[u8]) -> Option<DxRoot> {
        if le32(page, 24) != 0 {
            return None;
        }
        let hash_version = page[28];
        let info_length = page[29] as usize;
        let indirect_levels = page[30];
        let unused_flags = page[31];
        if info_length != 8 || unused_flags & 1 != 0 {
            return None;
        }
        if hash_version > 2 || indirect_levels > HTREE_MAX_LEVELS {
            return None;
        }
        Some(DxRoot {
            hash_version,
            indirect_levels,
            entries_at: 24 + info_length,
        })
    }
}

/// One level of the path a hash takes through the index: the logical block
/// holding that level's entries and the slot of the entry that owns the
/// hash - the one whose leaf, or whose child index block, the search
/// descends into.
#[derive(Clone, Copy)]
pub(crate) struct DxFrame {
    pub(crate) block: u64,
    pub(crate) entries_at: usize,
    pub(crate) at: usize,
}

/// The path down the index: every index level walked (the root first, then
/// each intermediate node), and the logical block of the leaf that owns the
/// hash. A two-level tree keeps two frames, which is why a leaf split has to
/// register its new leaf in the *last* frame - the frame that names leaves -
/// and a full last frame splits into the frame above it (§3.100's "split at
/// two levels" gap: one `Option` was enough for a one-level tree and silently
/// pointed a node at a leaf when a `largedir` tree was walked).
pub(crate) struct DxPath {
    pub(crate) frames: alloc::vec::Vec<DxFrame>,
    pub(crate) leaf: u64,
}

pub(crate) fn dx_count(page: &[u8], entries_at: usize) -> usize {
    le16(page, entries_at + 2) as usize
}

pub(crate) fn dx_limit(page: &[u8], entries_at: usize) -> usize {
    le16(page, entries_at) as usize
}

pub(crate) fn dx_entry_hash(page: &[u8], entries_at: usize, i: usize) -> u32 {
    le32(page, entries_at + i * 8)
}

/// The logical block an entry points at. The top four bits are reserved and
/// never part of a block number.
pub(crate) fn dx_entry_block(page: &[u8], entries_at: usize, i: usize) -> u32 {
    le32(page, entries_at + i * 8 + 4) & 0x0fff_ffff
}

pub(crate) fn dx_set_count(page: &mut [u8], entries_at: usize, count: usize) {
    set16(page, entries_at + 2, count as u16);
}

/// How many entries a root can hold: the block less ".", ".." and the info
/// structure, one entry per eight bytes. On a 1 KiB block that is 124 - the
/// number `debugfs htree_dump` prints on a real image, and the number a probe
/// compares the on-disk limit against (item 417: subtracting a tail word here
/// made every real index look foreign, so every insert fell back to linear).
pub(crate) fn dx_root_limit(block_size: usize, info_length: usize, tail: usize) -> usize {
    (block_size - dirent_len(1) - dirent_len(2) - info_length - tail) / 8
}

/// How many entries an intermediate index block can hold: the block less the
/// fake dirent that stands in for the header, less the tail at the end.
pub(crate) fn dx_node_limit(block_size: usize, tail: usize) -> usize {
    (block_size - DIRENT_HEADER - tail) / 8
}

/// The bytes a `metadata_csum` directory keeps at the end of an index block:
/// the eight-byte `dx_tail` (`dt_reserved`, `dt_checksum`). A leaf names its
/// own twelve-byte trailer instead, which is why a real metadata_csum root
/// records a limit of 123 and a node 126 (§3.101).
pub(crate) fn csum_tail(has_metadata_csum: bool) -> usize {
    if has_metadata_csum { 8 } else { 0 }
}

/// Shift the index entries after slot `at` up by one and put
/// `hash -> block` into the gap: the entry a new leaf registers under.
pub(crate) fn dx_insert_entry(
    page: &mut [u8],
    entries_at: usize,
    at: usize,
    hash: u32,
    block: u32,
) {
    let count = dx_count(page, entries_at);
    let from = entries_at + (at + 1) * 8;
    page.copy_within(from..entries_at + count * 8, from + 8);
    set32(page, from, hash);
    set32(page, from + 4, block);
    dx_set_count(page, entries_at, count + 1);
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;

    /// A minimal index root: the two words an htree checks before it walks
    /// anything, then the info block at 24.
    fn root(hash_version: u8, info_length: u8, indirect_levels: u8, unused_flags: u8) -> Vec<u8> {
        let mut page = vec![0u8; 128];
        page[28] = hash_version;
        page[29] = info_length;
        page[30] = indirect_levels;
        page[31] = unused_flags;
        page
    }

    /// A root is walked only when its info block is the shape this driver
    /// knows; anything else falls back to a linear insert rather than walking
    /// a tree it cannot trust.
    #[test]
    fn a_root_parses_only_its_own_shape() {
        let parsed = DxRoot::parse(&root(1, 8, 0, 0)).expect("a well-formed root");
        assert_eq!(parsed.hash_version, 1);
        assert_eq!(parsed.indirect_levels, 0);
        assert_eq!(
            parsed.entries_at, 32,
            "the entries begin past the info block"
        );

        // Hash versions 0..=2 are the ones with a hash this driver computes.
        assert_eq!(
            DxRoot::parse(&root(2, 8, 0, 0)).map(|r| r.hash_version),
            Some(2)
        );
        assert!(
            DxRoot::parse(&root(3, 8, 0, 0)).is_none(),
            "an unknown hash version is not walked"
        );
        // One intermediate level is what an ext2/ext4 without `largedir` has,
        // two is what `largedir` permits, and the walker descends the bound.
        assert!(DxRoot::parse(&root(1, 8, 1, 0)).is_some());
        assert!(
            DxRoot::parse(&root(1, 8, 2, 0)).is_some(),
            "a largedir tree's second intermediate level is walked"
        );
        assert!(
            DxRoot::parse(&root(1, 8, 3, 0)).is_none(),
            "a tree deeper than the format permits"
        );
        // The info length is 8 in every tree anyone has made, and the flag
        // word's low bit is the "this index is broken" marker.
        assert!(
            DxRoot::parse(&root(1, 12, 0, 0)).is_none(),
            "info length other than eight"
        );
        assert!(
            DxRoot::parse(&root(1, 8, 0, 1)).is_none(),
            "an index flagged broken"
        );
    }

    /// The first word of the info block must be zero - anything else is a
    /// block that is not this structure.
    #[test]
    fn a_root_with_a_nonzero_reserved_word_is_not_an_index() {
        let mut page = root(1, 8, 0, 0);
        set32(&mut page, 24, 1);
        assert!(DxRoot::parse(&page).is_none());
    }

    /// Entry 0 is not an entry: its two halves are the count and the limit,
    /// and the real entries begin behind it. Entry `i` beyond that is an
    /// eight-byte pair - the hash, then the block, whose top four bits are
    /// reserved and never part of the number.
    #[test]
    fn an_entry_is_a_hash_and_a_block_behind_a_mask() {
        let mut page = vec![0u8; 64];
        let at = 32;
        dx_set_count(&mut page, at, 2);
        set16(&mut page, at, 9); // the limit word, entry 0's low half
        set32(&mut page, at + 8, 0x1234_5678); // entry 1's hash
        set32(&mut page, at + 12, 0xf000_0001); // its block, reserved bits set
        set32(&mut page, at + 16, 0xffff_ffff); // entry 2's hash

        assert_eq!(dx_count(&page, at), 2);
        assert_eq!(dx_limit(&page, at), 9);
        assert_eq!(dx_entry_hash(&page, at, 1), 0x1234_5678);
        assert_eq!(
            dx_entry_block(&page, at, 1),
            1,
            "the reserved top four bits are not part of the block"
        );
        assert_eq!(dx_entry_hash(&page, at, 2), 0xffff_ffff);
    }

    /// A root holds the block less `.`, `..`, the info block and the
    /// eight-byte tail, one entry per eight bytes - the 123 a real 1 KiB
    /// `mkfs` records.
    #[test]
    fn a_root_holds_what_the_block_leaves_it() {
        // The limit `debugfs htree_dump` prints on a real 1 KiB image: 124
        // entries in the root and 127 in an intermediate block. A probe
        // compares against these, so being one low refuses every real index.
        assert_eq!(dx_root_limit(1024, 8, 0), 124);
        assert_eq!(dx_root_limit(4096, 8, 0), (4096 - 12 - 12 - 8) / 8);
        // An intermediate block has no `.`/`..` - just the fake dirent header
        // that stands in for them.
        assert_eq!(dx_node_limit(1024, 0), 127);
        assert_eq!(dx_node_limit(4096, 0), (4096 - DIRENT_HEADER) / 8);
        assert_eq!(
            dx_root_limit(1024, 8, csum_tail(true)),
            123,
            "a metadata_csum root, as a real image records it"
        );
        assert_eq!(dx_node_limit(1024, csum_tail(true)), 126, "and its nodes");
    }

    /// Inserting puts the new pair in the slot *behind* the one it names and
    /// shifts what follows up - the ordering every probe below relies on.
    /// With entry 0 the header, inserting behind it lands at index 1.
    #[test]
    fn an_insert_puts_the_pair_behind_the_slot_it_names() {
        let mut page = vec![0u8; 64];
        let at = 32;
        dx_set_count(&mut page, at, 2); // the header and one real entry
        set32(&mut page, at + 8, 10);
        set32(&mut page, at + 12, 100);

        dx_insert_entry(&mut page, at, 0, 5, 50);

        assert_eq!(dx_count(&page, at), 3);
        assert_eq!(
            (dx_entry_hash(&page, at, 1), dx_entry_block(&page, at, 1)),
            (5, 50),
            "the new pair went into the slot behind the one named"
        );
        assert_eq!(
            (dx_entry_hash(&page, at, 2), dx_entry_block(&page, at, 2)),
            (10, 100),
            "the entry that was there shifted up"
        );
    }
}

impl Core {
    /// Whether an index block's `dx_tail` checksum agrees with its bytes.
    ///
    /// The fold was measured against e2fsprogs' own index blocks (§3.106):
    /// `crc32c` seeded with `s_checksum_seed`, then the directory's inode
    /// number and generation, then exactly the header and the **used** entries
    /// (`entries_at + count * 8`, not the limit - a spare slot beyond the last
    /// entry is not folded), then the tail's `dt_reserved` word, then one zero
    /// word. The stored answer sits four bytes past `dt_reserved`, at the
    /// block's end of the index region.
    ///
    /// A volume without `metadata_csum` has no tail to check, and its index
    /// pages read as they always did.
    fn dx_tail_ok(&self, page: &[u8], entries_at: usize, dir_ino: u32, dir_gen: u32) -> bool {
        if !self.sb.has_metadata_csum {
            return true;
        }
        let limit = dx_limit(page, entries_at);
        let count = dx_count(page, entries_at);
        let tail = entries_at + limit * 8;
        let entries_end = entries_at + count * 8;
        if tail + 8 > page.len() || entries_end > tail {
            return false;
        }
        let stored = u32::from_le_bytes([
            page[tail + 4],
            page[tail + 5],
            page[tail + 6],
            page[tail + 7],
        ]);
        let reserved = [page[tail], page[tail + 1], page[tail + 2], page[tail + 3]];
        csum::dx_csum(
            self.sb.csum_seed,
            dir_ino,
            dir_gen,
            page,
            entries_end,
            &reserved,
        ) == stored
    }

    /// Walk the index to the leaf that owns `hash`, validating every level
    /// against the shape it must have. `Err` is "not a tree this driver
    /// walks" - a corrupt or foreign index, which the insert path answers by
    /// dropping the flag and going linear, as Linux does for a tree it
    /// cannot trust and cannot checksum.
    pub(crate) fn dx_probe(&self, dir: &InodeData, dir_ino: u32, hash: u32) -> Result<DxPath, ()> {
        let block_size = self.block_size();
        if dir.size == 0 {
            return Err(());
        }
        let mut page = vec![0u8; block_size];
        let root_disk = match self.bmap_lookup(dir, 0) {
            Some(b) => b,
            None => return Err(()),
        };
        self.read_bytes(root_disk, 0, &mut page);
        let root = match DxRoot::parse(&page) {
            Some(r) => r,
            None => return Err(()),
        };
        if dx_limit(&page, root.entries_at)
            != dx_root_limit(block_size, 8, csum_tail(self.sb.has_metadata_csum))
        {
            return Err(());
        }
        // A checksummed index whose root disagrees with its own tail is a
        // tree no hash can be trusted to name a leaf in (§3.106).
        if !self.dx_tail_ok(&page, root.entries_at, dir_ino, dir.generation) {
            return Err(());
        }

        let mut frames: Vec<DxFrame> = Vec::new();
        let mut frame = DxFrame {
            block: 0,
            entries_at: root.entries_at,
            at: 0,
        };
        let leaf = loop {
            let count = dx_count(&page, frame.entries_at);
            if count == 0 || count > dx_limit(&page, frame.entries_at) {
                return Err(());
            }
            // Binary search the real entries (1..count) for the last one
            // hashing at or below the target; entry 0 - the count-limit
            // alias - is the floor, and its block names the first leaf.
            let mut p = 1usize;
            let mut q = count - 1;
            while p <= q {
                let m = p + (q - p) / 2;
                if dx_entry_hash(&page, frame.entries_at, m) > hash {
                    q = m - 1;
                } else {
                    p = m + 1;
                }
            }
            frame.at = p - 1;
            let next = dx_entry_block(&page, frame.entries_at, frame.at) as u64;
            frames.push(frame);
            if frames.len() as u8 > root.indirect_levels {
                break next;
            }
            // One more index level to descend - its block must not point
            // back at block 0, which is the cycle a damaged tree makes.
            if next == 0 {
                return Err(());
            }
            let node_disk = match self.bmap_lookup(dir, next) {
                Some(b) => b,
                None => return Err(()),
            };
            self.read_bytes(node_disk, 0, &mut page);
            frame = DxFrame {
                block: next,
                entries_at: DIRENT_HEADER,
                at: 0,
            };
            if dx_limit(&page, frame.entries_at)
                != dx_node_limit(block_size, csum_tail(self.sb.has_metadata_csum))
            {
                return Err(());
            }
            if !self.dx_tail_ok(&page, frame.entries_at, dir_ino, dir.generation) {
                return Err(());
            }
        };
        Ok(DxPath { frames, leaf })
    }

    /// Read the directory's index root, or `None` when its first block is not
    /// a tree this driver walks.
    fn dx_root(&self, dir: &InodeData, dir_ino: u32) -> Option<DxRoot> {
        if dir.size == 0 {
            return None;
        }
        let mut page = vec![0u8; self.block_size()];
        let disk = self.bmap_lookup(dir, 0)?;
        self.read_bytes(disk, 0, &mut page);
        let root = DxRoot::parse(&page)?;
        if !self.dx_tail_ok(&page, root.entries_at, dir_ino, dir.generation) {
            return None;
        }
        Some(root)
    }

    /// The one leaf a name's hash belongs to, for a lookup. `None` means the
    /// index is not a tree this driver walks; the caller falls back to the
    /// linear walk, which on a `metadata_csum` volume then answers `Unclean`
    /// at the first index block - the honest refusal, not a stale read.
    pub(crate) fn dx_leaf_for_name(
        &self,
        dir: &InodeData,
        dir_ino: u32,
        name: &str,
    ) -> Option<u64> {
        let root = self.dx_root(dir, dir_ino)?;
        let hash = dx_hash_name(
            name.as_bytes(),
            root.hash_version,
            self.sb.hash_seed,
            self.sb.hash_unsigned,
        )?;
        self.dx_probe(dir, dir_ino, hash).ok().map(|path| path.leaf)
    }

    /// Every leaf block of an indexed directory, in index order (entry 0 then
    /// entries 1..), so a listing never hands an index block to the leaf
    /// checksum - an index block's `dx_tail` is a different fold (§3.101).
    pub(crate) fn dx_leaf_blocks(&self, dir: &InodeData, dir_ino: u32) -> Option<Vec<u64>> {
        let root = self.dx_root(dir, dir_ino)?;
        let mut leaves = Vec::new();
        self.dx_collect_leaves(
            dir,
            dir_ino,
            0,
            root.indirect_levels,
            root.entries_at,
            &mut leaves,
        )?;
        Some(leaves)
    }

    /// Depth-first: a frame at `level` names its children; at level zero the
    /// children are leaves. The root is logical block 0.
    fn dx_collect_leaves(
        &self,
        dir: &InodeData,
        dir_ino: u32,
        block: u64,
        level: u8,
        entries_at: usize,
        out: &mut Vec<u64>,
    ) -> Option<()> {
        let mut page = vec![0u8; self.block_size()];
        let disk = self.bmap_lookup(dir, block)?;
        self.read_bytes(disk, 0, &mut page);
        let count = dx_count(&page, entries_at);
        if count == 0 || count > dx_limit(&page, entries_at) {
            return None;
        }
        if !self.dx_tail_ok(&page, entries_at, dir_ino, dir.generation) {
            return None;
        }
        for at in 0..count {
            let child = dx_entry_block(&page, entries_at, at) as u64;
            if level == 0 {
                out.push(child);
            } else {
                if child == 0 {
                    return None;
                }
                self.dx_collect_leaves(dir, dir_ino, child, level - 1, DIRENT_HEADER, out)?;
            }
        }
        Some(())
    }

    /// Append `name -> child` to an indexed directory.
    pub(crate) fn dir_add_indexed(
        &self,
        dir: &mut InodeData,
        dir_ino: u32,
        name: &str,
        child: u32,
        ftype: u8,
    ) -> VfsResult<()> {
        let block_size = self.block_size();
        let root_disk = match self.bmap_lookup(dir, 0) {
            Some(block) => block,
            None => return self.dir_add_fallback(dir, dir_ino, name, child, ftype),
        };
        let mut root_page = vec![0u8; block_size];
        self.read_bytes(root_disk, 0, &mut root_page);
        let root = match DxRoot::parse(&root_page) {
            Some(root) => root,
            None => return self.dir_add_fallback(dir, dir_ino, name, child, ftype),
        };
        let Some(hash) = dx_hash_name(
            name.as_bytes(),
            root.hash_version,
            self.sb.hash_seed,
            self.sb.hash_unsigned,
        ) else {
            return self.dir_add_fallback(dir, dir_ino, name, child, ftype);
        };

        loop {
            let path = match self.dx_probe(dir, dir_ino, hash) {
                Ok(path) => path,
                Err(()) => return self.dir_add_fallback(dir, dir_ino, name, child, ftype),
            };
            let leaf_disk = match self.bmap_lookup(dir, path.leaf) {
                Some(b) => b,
                None => return Err(VfsError::NoSpace),
            };
            let mut leaf_page = vec![0u8; block_size];
            self.read_bytes(leaf_disk, 0, &mut leaf_page);
            trim_dir_tail(&mut leaf_page, self.leaf_limit(block_size));
            if dir_try_insert(
                &mut leaf_page,
                self.leaf_limit(block_size),
                name,
                child,
                ftype,
            ) {
                self.stamp_leaf_tail(&mut leaf_page, dir_ino, dir.generation);
                self.write_bytes(leaf_disk, 0, &leaf_page);
                return Ok(());
            }

            // The leaf is full. Its parent frame - the one whose entries
            // name leaves - takes the sibling if it has a slot. When it is
            // full too, the sibling lifts one frame up, and the first frame
            // with room is the one that takes it: a full node two levels
            // below the root splits into the spine, and a full spine splits
            // into the root (whose frame is `frames[0]`, with `block` 0).
            // Only a full root is the answer this driver does not have -
            // growing a new root level is the `largedir` growth it names as
            // unimplemented, and a third level is not in the format either,
            // so the refusal is the ENOSPC Linux itself gives for
            // "directory index full".
            let last = path.frames.len() - 1;
            let leaf_parent = path.frames[last];
            let leaf_parent_disk = match self.bmap_lookup(dir, leaf_parent.block) {
                Some(block) => block,
                None => return Err(VfsError::NoSpace),
            };
            let mut leaf_parent_page = vec![0u8; block_size];
            self.read_bytes(leaf_parent_disk, 0, &mut leaf_parent_page);
            if dx_count(&leaf_parent_page, leaf_parent.entries_at)
                < dx_limit(&leaf_parent_page, leaf_parent.entries_at)
            {
                return self.dx_split_leaf(
                    dir,
                    dir_ino,
                    name,
                    child,
                    ftype,
                    root.hash_version,
                    hash,
                    path.leaf,
                    leaf_parent,
                );
            }
            if last == 0 {
                // A one-level tree whose root has no slot left: grow the
                // second level. The root page is re-read: an earlier pass of
                // this loop may already have grown it.
                let rd = self.bmap_lookup(dir, 0).ok_or(VfsError::Corrupt)?;
                let mut rp = vec![0u8; block_size];
                self.read_bytes(rd, 0, &mut rp);
                let r = DxRoot::parse(&rp).ok_or(VfsError::Corrupt)?;
                self.dx_split_root(dir, dir_ino, rd, &mut rp, r)?;
                continue;
            }
            let mut i = last;
            loop {
                let split = path.frames[i];
                let parent = path.frames[i - 1];
                let parent_disk = match self.bmap_lookup(dir, parent.block) {
                    Some(block) => block,
                    None => return Err(VfsError::NoSpace),
                };
                let mut parent_page = vec![0u8; block_size];
                self.read_bytes(parent_disk, 0, &mut parent_page);
                if dx_count(&parent_page, parent.entries_at)
                    < dx_limit(&parent_page, parent.entries_at)
                {
                    self.dx_split_node(dir, dir_ino, parent_disk, &mut parent_page, parent, split)?;
                    break;
                }
                if i == 1 {
                    // The frame that would take the split is the root, and
                    // it is full too: grow one level, root included.
                    let rd = self.bmap_lookup(dir, 0).ok_or(VfsError::Corrupt)?;
                    let mut rp = vec![0u8; block_size];
                    self.read_bytes(rd, 0, &mut rp);
                    let r = DxRoot::parse(&rp).ok_or(VfsError::Corrupt)?;
                    self.dx_split_root(dir, dir_ino, rd, &mut rp, r)?;
                    break;
                }
                i -= 1;
            }
            // The tree changed shape under the search; find the leaf again.
            continue;
        }
    }

    /// Grow a one-level index root into a second level: its own entries
    /// become two fresh interior nodes, and the root above them names the
    /// pair (`.`/`..` stay where they are). This is the growth `largedir`
    /// describes; the root's page records the new `indirect_levels` and must
    /// be written back as part of the split - a root page left unwritten is
    /// a split the next probe cannot see, and the insert would split again
    /// for ever, one allocation at a time (`docs/notes/`, item 437).
    pub(crate) fn dx_split_root(
        &self,
        dir: &mut InodeData,
        dir_ino: u32,
        root_disk: u64,
        root_page: &mut [u8],
        root: DxRoot,
    ) -> VfsResult<()> {
        let block_size = self.block_size();
        let at = root.entries_at;
        let count = dx_count(root_page, at);
        if count < 2 {
            return Err(VfsError::NoSpace);
        }
        let half = count / 2;
        let rest = count - half;
        // The second node's key is the hash the entry it start with carried:
        // an index entry names its child's **minimum** hash (§3.104).
        let hash_new = dx_entry_hash(root_page, at, half);

        let mut new_disk = [0u64; 2];
        let mut new_logical = [0u64; 2];
        for slot in 0..2 {
            new_logical[slot] = dir.size / block_size as u64;
            new_disk[slot] = self.bmap_ensure(dir, dir_ino, new_logical[slot])?.0;
            dir.size += block_size as u64;
            dir.blocks += self.block_units(dir.flags);
        }

        // A node's entry 0 is its count/limit pair and the first child's
        // block word; the rest are (hash, block) pairs from DIRENT_HEADER+8.
        let limit = dx_node_limit(block_size, csum_tail(self.sb.has_metadata_csum)) as u16;
        let mut pages = [vec![0u8; block_size], vec![0u8; block_size]];
        for (slot, (from, n)) in [(0usize, (0usize, half)), (1usize, (half, rest))] {
            let page = &mut pages[slot];
            set16(page, 4, block_size as u16);
            for k in 0..n {
                let src = at + 8 * (from + k);
                let dst = DIRENT_HEADER + 8 * k;
                page[dst..dst + 8].copy_from_slice(&root_page[src..src + 8]);
            }
            set16(page, DIRENT_HEADER, limit);
            dx_set_count(page, DIRENT_HEADER, n);
            self.stamp_dx_tail(page, DIRENT_HEADER, dir_ino, dir.generation);
        }

        // The root becomes a two-entry root above the pair. Its entry 0 has
        // no hash slot (the count/limit alias lives there); entry 1 carries
        // the second node's subtree minimum.
        let entries_end = at + 8 * count;
        // The first four bytes of a root's entry area are the limit/count
        // pair, not an entry: clearing from `at` would zero the limit the
        // probe checks against. Clear the entries behind it and write the
        // pair back explicitly.
        root_page[at + 4..entries_end].fill(0);
        root_page[30] = root_page[30].saturating_add(1);
        set16(
            root_page,
            at,
            dx_root_limit(block_size, 8, csum_tail(self.sb.has_metadata_csum)) as u16,
        );
        dx_set_count(root_page, at, 2);
        set32(root_page, at + 4, new_logical[0] as u32);
        set32(root_page, at + 8, hash_new);
        set32(root_page, at + 12, new_logical[1] as u32);
        self.stamp_dx_tail(root_page, at, dir_ino, dir.generation);

        self.write_bytes_fresh(new_disk[0], 0, &pages[0]);
        self.write_bytes_fresh(new_disk[1], 0, &pages[1]);
        self.write_bytes(root_disk, 0, root_page);
        Ok(())
    }

    /// Split a full leaf: append a fresh one at the end of the directory,
    /// deal the entries out by hash so neither half is over half full, and
    /// register the new leaf in the index level above (`parent`) right after
    /// the old one. Then put the new entry into whichever half its hash
    /// belongs to.
    ///
    /// Splitting is the one operation that needs every part of the node at
    /// once - the directory, its inode number, the entry being added, the
    /// hash the level is keyed by and the hash being inserted - because each
    /// half of the pair is written from the other's state.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dx_split_leaf(
        &self,
        dir: &mut InodeData,
        dir_ino: u32,
        name: &str,
        child: u32,
        ftype: u8,
        hash_version: u8,
        name_hash: u32,
        leaf_logical: u64,
        parent: DxFrame,
    ) -> VfsResult<()> {
        let block_size = self.block_size();
        let leaf_disk = self
            .bmap_lookup(dir, leaf_logical)
            .ok_or(VfsError::NoSpace)?;
        let mut leaf_page = vec![0u8; block_size];
        self.read_bytes(leaf_disk, 0, &mut leaf_page);
        let parent_disk = self
            .bmap_lookup(dir, parent.block)
            .ok_or(VfsError::NoSpace)?;
        let mut parent_page = vec![0u8; block_size];
        self.read_bytes(parent_disk, 0, &mut parent_page);

        // The new leaf is the block after every current one.
        let new_logical = dir.size / block_size as u64;
        let new_disk = self.bmap_ensure(dir, dir_ino, new_logical)?.0;
        dir.size += block_size as u64;
        dir.blocks += self.block_units(dir.flags);
        let mut new_page = vec![0u8; block_size];

        // Map the live entries and sort them by hash. The usable block ends
        // where the checksum trailer begins, and the last live entry's
        // record ends there too.
        let limit = self.leaf_limit(block_size);
        trim_dir_tail(&mut leaf_page, limit);
        let mut map: Vec<(u32, usize, usize)> = Vec::new();
        let mut at = 0;
        let mut tiled = true;
        while at < limit {
            let Some(rec) = entry_rec(&leaf_page, at, limit) else {
                tiled = false;
                break;
            };
            let ino = le32(&leaf_page, at);
            let name = entry_name(&leaf_page, at, rec);
            if ino != 0 && !name.is_empty() {
                let hash =
                    dx_hash_name(name, hash_version, self.sb.hash_seed, self.sb.hash_unsigned)
                        .unwrap_or(0);
                map.push((hash, at, rec));
            }
            at += rec;
        }
        // A leaf whose entries do not tile the block cannot be split: the
        // operation moves every entry in it, and an entry the walk could not
        // reach would simply be gone from the directory afterwards. `Corrupt`
        // refuses the insert and leaves the block alone, which is the whole
        // reason the walk above stops rather than asserting.
        if !tiled {
            return Err(VfsError::Corrupt);
        }
        map.sort_by_key(|entry| entry.0);

        // Take entries from the top while half a block still holds them, so
        // both halves come out with room to spare; if even the first does
        // not fit, fall back to splitting by count.
        let count = map.len();
        let (mut size, mut moved) = (0usize, 0usize);
        for entry in map.iter().rev() {
            if size + entry.2 / 2 > block_size / 2 {
                break;
            }
            size += entry.2;
            moved += 1;
        }
        let split = if moved > 0 { count - moved } else { count / 2 };
        let split = split.max(1);
        let hash2 = map[split].0;
        // When equal hashes straddle the split, the index key is bumped by
        // one: its low bit marks a leaf that *continues* the previous one,
        // and a Linux looking for either half finds both.
        let continued = u32::from(map[split - 1].0 == hash2);

        dx_move_dirents(&mut leaf_page, &mut new_page, &map[split..], limit);
        dx_pack_dirents(&mut leaf_page, limit);
        // An index entry names its child by the hash of the child's *first*
        // entry - the minimum of its subtree, measured: the clean tree's
        // entry for a leaf equals `dx_hash` of the leaf's first name. The
        // lower half keeps the original first entry, so the entry that named
        // it keeps its hash; only the new leaf gets one, keyed by the first
        // hash that moved.
        dx_insert_entry(
            &mut parent_page,
            parent.entries_at,
            parent.at,
            hash2.wrapping_add(continued),
            new_logical as u32,
        );

        // Which half takes the new entry: the one its hash belongs in. Both
        // halves are at most half full, so the insert cannot fail - but a
        // refused insert tries the other half rather than leave the name off
        // a tree that already lists both leaves.
        let into_new = name_hash >= hash2;
        let mut placed = if into_new {
            dir_try_insert(&mut new_page, limit, name, child, ftype)
        } else {
            dir_try_insert(&mut leaf_page, limit, name, child, ftype)
        };
        if !placed {
            placed = if into_new {
                dir_try_insert(&mut leaf_page, limit, name, child, ftype)
            } else {
                dir_try_insert(&mut new_page, limit, name, child, ftype)
            };
        }
        if !placed {
            return Err(VfsError::NoSpace);
        }
        self.stamp_leaf_tail(&mut leaf_page, dir_ino, dir.generation);
        self.stamp_leaf_tail(&mut new_page, dir_ino, dir.generation);
        self.stamp_dx_tail(&mut parent_page, parent.entries_at, dir_ino, dir.generation);
        self.write_bytes(leaf_disk, 0, &leaf_page);
        self.write_bytes_fresh(new_disk, 0, &new_page);
        self.write_bytes(parent_disk, 0, &parent_page);
        Ok(())
    }

    /// Split a full intermediate index node. The caller has checked the root
    /// has a slot: the node's upper half of entries moves to a fresh block,
    /// and the root's entry naming the old node gains a sibling for the new
    /// one, keyed by the first hash that moved.
    ///
    /// The same reason as the leaf split below: the two blocks that trade
    /// entries are each described by a node, a disk address and a page, and
    /// all six have to be in hand at once.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dx_split_node(
        &self,
        dir: &mut InodeData,
        dir_ino: u32,
        parent_disk: u64,
        parent_page: &mut [u8],
        parent_frame: DxFrame,
        node_frame: DxFrame,
    ) -> VfsResult<()> {
        let block_size = self.block_size();
        let node_disk = self
            .bmap_lookup(dir, node_frame.block)
            .ok_or(VfsError::NoSpace)?;
        let mut node_page = vec![0u8; block_size];
        self.read_bytes(node_disk, 0, &mut node_page);
        let icount = dx_count(&node_page, node_frame.entries_at);
        if icount < 2 {
            // Not a block the caller can halve - a node this small is either
            // an alias-only page or damage; no split can make it legal.
            return Err(VfsError::NoSpace);
        }
        let icount1 = icount / 2;
        let icount2 = icount - icount1;
        // The parent's entry for this node carries the *maximum* hash of the
        // node's subtree. After the split the old node stops at entry
        // icount1-1, and the new node - which takes the old maximum - is the
        // entry after it. Rewriting the old one first keeps the parent's
        // entries ascending; the insert then places the new one at `at+1`.
        // The entry's hash is the minimum of the subtree it names: the old
        // node's does not move, and the new node's minimum is the hash of the
        // first entry that moved.
        let hash_new = dx_entry_hash(&node_page, node_frame.entries_at, icount1);

        let new_logical = dir.size / block_size as u64;
        let new_disk = self.bmap_ensure(dir, dir_ino, new_logical)?.0;
        dir.size += block_size as u64;
        dir.blocks += self.block_units(dir.flags);

        // The new node: one fake dirent covering the whole block, entries
        // behind the 8-byte header. The upper half moves over; entry 0 of
        // the copy is then overwritten by the count-limit pair, its block
        // field left naming the first leaf of the upper half - exactly the
        // alias shape a probe expects to find.
        let mut new_page = vec![0u8; block_size];
        set16(&mut new_page, 4, block_size as u16);
        new_page[DIRENT_HEADER..DIRENT_HEADER + 8 * icount2].copy_from_slice(
            &node_page[node_frame.entries_at + 8 * icount1..node_frame.entries_at + 8 * icount],
        );
        set16(
            &mut new_page,
            DIRENT_HEADER,
            dx_node_limit(block_size, csum_tail(self.sb.has_metadata_csum)) as u16,
        );
        dx_set_count(&mut new_page, DIRENT_HEADER, icount2);
        // The old node keeps the lower half.
        dx_set_count(&mut node_page, node_frame.entries_at, icount1);
        // The root names the new node right after the old one.
        dx_insert_entry(
            parent_page,
            parent_frame.entries_at,
            parent_frame.at,
            hash_new,
            new_logical as u32,
        );

        self.stamp_dx_tail(
            &mut node_page,
            node_frame.entries_at,
            dir_ino,
            dir.generation,
        );
        self.stamp_dx_tail(&mut new_page, DIRENT_HEADER, dir_ino, dir.generation);
        self.stamp_dx_tail(
            parent_page,
            parent_frame.entries_at,
            dir_ino,
            dir.generation,
        );
        self.write_bytes(node_disk, 0, &node_page);
        self.write_bytes_fresh(new_disk, 0, &new_page);
        self.write_bytes(parent_disk, 0, parent_page);
        Ok(())
    }

    /// An index this driver cannot walk - foreign, or corrupt, or a hash
    /// version it has no code for. Drop the flag and insert linearly, the
    /// way Linux's own checksum-less fallback does. The dead index bytes sit
    /// in the slack of `..` (root) or of a fake dirent covering the whole
    /// block (node), which linear walkers skip, so the directory stays
    /// exactly as walkable as before - just no longer sorted.
    pub(crate) fn dir_add_fallback(
        &self,
        dir: &mut InodeData,
        dir_ino: u32,
        name: &str,
        child: u32,
        ftype: u8,
    ) -> VfsResult<()> {
        dir.flags &= !INODE_INDEX_FL;
        self.dir_add_linear(dir, dir_ino, name, child, ftype)
    }
}

/// Move the mapped entries into a fresh leaf, packed to their minimal
/// lengths, the last one's record running to the end of the usable block -
/// which is where the checksum trailer starts, on a volume that has one.
/// Each source slot is emptied - inode zeroed, name wiped - so the
/// compaction of what stays never sees it.
pub(crate) fn dx_move_dirents(
    from: &mut [u8],
    to: &mut [u8],
    map: &[(u32, usize, usize)],
    limit: usize,
) {
    let mut at = 0;
    let last = map.len().saturating_sub(1);
    for (i, &(_hash, offs, size)) in map.iter().enumerate() {
        let own = dirent_len(from[offs + 6] as usize);
        to[at..at + own].copy_from_slice(&from[offs..offs + own]);
        set16(to, at + 4, own as u16);
        if i == last {
            set16(to, at + 4, (limit - at) as u16);
        }
        set32(from, offs, 0);
        for b in &mut from[offs + 6..offs + size] {
            *b = 0;
        }
        at += own;
    }
}

/// Compact the live entries of a leaf to their minimal lengths at the front
/// of the usable block; the last one's record runs to the end of it, as a
/// walker - and the trailer, where there is one - expect.
pub(crate) fn dx_pack_dirents(page: &mut [u8], limit: usize) {
    let (mut to, mut last) = (0usize, 0usize);
    let mut at = 0;
    while at + DIRENT_HEADER <= limit {
        let rec = le16(page, at + 4) as usize;
        if rec < DIRENT_HEADER || at + rec > limit {
            break;
        }
        let ino = le32(page, at);
        let name_len = page[at + 6] as usize;
        if ino != 0 && name_len != 0 {
            let own = dirent_len(name_len);
            page.copy_within(at..at + own, to);
            set16(page, to + 4, own as u16);
            last = to;
            to += own;
        }
        at += rec;
    }
    set16(page, last + 4, (limit - last) as u16);
}
