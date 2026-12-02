use super::*;

impl Core {
    // ---- directories ----

    /// The physical blocks of a directory, as far as its size reaches.
    ///
    /// A directory's `i_size` and its block map are two separate facts stored
    /// in two separate places, and on a volume that has been damaged - or
    /// invented - they need not agree. A logical block the mapping does not
    /// hold is skipped rather than trusted: it names no entries, which is what
    /// reading an unmapped block would have answered anyway. The walk this
    /// replaces took the agreement of the two as a promise and `expect`ed on
    /// it, which makes a mismatch a dead kernel.
    fn dir_blocks(&self, dir: &InodeData) -> Vec<u64> {
        let block_size = self.block_size() as u64;
        (0..dir.size / block_size)
            .filter_map(|l| self.bmap_lookup(dir, l))
            .collect()
    }

    /// One leaf block of a directory, with the trailer check a
    /// `metadata_csum` volume's format defines.
    ///
    /// The fold covers the directory's inode number and generation in place of
    /// the fake entry's own fields, and the stored word is the trailer's last
    /// four octets. A page whose bytes no longer match is damage: `e2fsck -fn`
    /// refuses a one-bit change there with `目录 inode 2，块 #0：目录通过了
    /// 检查，但校验和错误。` while the image it was taken from is clean
    /// (`docs/notes/` §3.64, §3.65). The refusal is `EUCLEAN`, not `EIO` - the
    /// choice §3.33 measured for an inode `ext4_iget` refuses.
    fn dir_page(
        &self,
        dir_ino: u32,
        dir: &InodeData,
        block: u64,
    ) -> VfsResult<alloc::vec::Vec<u8>> {
        let mut page = alloc::vec![0u8; self.block_size()];
        self.read_bytes(block, 0, &mut page);
        if self.sb.has_metadata_csum
            && !csum::dir_checksum_matches(&page, self.sb.csum_seed, dir_ino, dir.generation)
        {
            return Err(VfsError::Unclean);
        }
        Ok(page)
    }

    pub(crate) fn dir_lookup(
        &self,
        dir_ino: u32,
        dir: &InodeData,
        name: &str,
    ) -> VfsResult<Option<u32>> {
        // An indexed directory narrows to one leaf by the name's hash; the
        // index blocks themselves carry a `dx_tail`, a fold the leaf checksum
        // does not describe, so a listing that walked every block linearly
        // would refuse the index blocks of a `metadata_csum` volume (§3.101).
        if dir.flags & INODE_INDEX_FL != 0
            && let Some(leaf) = self.dx_leaf_for_name(dir, dir_ino, name)
        {
            let disk = self.bmap_lookup(dir, leaf).ok_or(VfsError::Unclean)?;
            let page = self.dir_page(dir_ino, dir, disk)?;
            return Ok(dir_find(&page, name));
        }
        for block in self.dir_blocks(dir) {
            let page = self.dir_page(dir_ino, dir, block)?;
            if let Some(ino) = dir_find(&page, name) {
                return Ok(Some(ino));
            }
        }
        Ok(None)
    }

    /// Every entry of a directory, name and file type, in on-disk order.
    /// The readdir behind `ls`: same block walk as `dir_lookup`, but nothing
    /// stops early.
    pub(crate) fn dir_entries(
        &self,
        dir_ino: u32,
        dir: &InodeData,
    ) -> VfsResult<Vec<(String, NodeKind)>> {
        Ok(self
            .dir_entries_positioned(dir_ino, dir)?
            .into_iter()
            .map(|(_at, name, kind)| (name, kind))
            .collect())
    }

    /// Every entry of a directory with the **cookie** a resumed listing needs:
    /// the byte offset the entry begins at, counted from the directory's first
    /// block.
    ///
    /// The offset is the position Linux's ext4 puts in `d_off`, and the reason
    /// is a deletion: a caller reads one entry, unlinks it, then reads from the
    /// position it was given. An ordinal counts what is left *before* the
    /// entry, so removing one moves every later entry down and the next read
    /// skips it; the byte offset of an entry that was not removed does not move
    /// because another entry was. `rm -rf` on a directory larger than one
    /// `getdents` buffer is exactly that caller, and an ordinal position leaves
    /// names behind (measured: 3000 entries, `Directory not empty`).
    ///
    /// The logical block index is part of the cookie rather than the physical
    /// block, because the block map is walked in logical order: a hole is
    /// skipped here the way `dir_blocks` skips it, and a hole does not shift
    /// the positions of the blocks that follow.
    pub(crate) fn dir_entries_positioned(
        &self,
        dir_ino: u32,
        dir: &InodeData,
    ) -> VfsResult<Vec<(u64, String, NodeKind)>> {
        let block_size = self.block_size();
        let bs = block_size as u64;
        let mut found = Vec::new();
        let collect = |logical: u64, page: &[u8], found: &mut Vec<(u64, String, NodeKind)>| {
            dir_walk_at(page, |at, _ino, ftype, name| {
                // A name that is not text names nothing we can list; skip
                // it rather than fail the whole readdir.
                let Ok(name) = core::str::from_utf8(name) else {
                    return true;
                };
                let kind = match ftype {
                    FT_DIR => NodeKind::Dir,
                    FT_SYMLINK => NodeKind::Symlink,
                    FT_CHRDEV => NodeKind::CharDev,
                    _ => NodeKind::File,
                };
                found.push((logical * bs + at as u64, String::from(name), kind));
                true
            });
        };

        // An indexed directory's entries live in the leaves its index names;
        // the index pages themselves carry the eight-byte `dx_tail` fold, so
        // they are read with `read_bytes` and never passed to `dir_page`'s
        // leaf checksum (§3.101). The root block's own `.`/`..` come first.
        if dir.flags & INODE_INDEX_FL != 0
            && let Some(leaves) = self.dx_leaf_blocks(dir, dir_ino)
        {
            if let Some(root_disk) = self.bmap_lookup(dir, 0) {
                let mut page = alloc::vec![0u8; block_size];
                self.read_bytes(root_disk, 0, &mut page);
                collect(0, &page, &mut found);
            }
            for leaf in leaves {
                let disk = self.bmap_lookup(dir, leaf).ok_or(VfsError::Unclean)?;
                let page = self.dir_page(dir_ino, dir, disk)?;
                collect(leaf, &page, &mut found);
            }
            return Ok(found);
        }

        for logical in 0..dir.size / bs {
            let Some(block) = self.bmap_lookup(dir, logical) else {
                continue;
            };
            let page = self.dir_page(dir_ino, dir, block)?;
            collect(logical, &page, &mut found);
        }
        Ok(found)
    }

    /// Append `name -> child` to a directory. The caller owns the inode
    /// rewrite; `dir` is mutated in place so size, block count and flags stay
    /// truthful.
    ///
    /// An indexed directory takes the htree path: the entry has to land in
    /// the leaf the index names for its hash, and every leaf the tree gains
    /// has to be registered in the index, or the tree stops describing the
    /// entries and a Linux that later mounts the image walks a lie. A linear
    /// directory just carves slack; its flag stays unset, and a Linux that
    /// wants it indexed converts it on its own.
    /// Does this inode still carry its body in the record?
    ///
    /// An inline directory keeps `size` bytes in `i_block` (60) plus the
    /// `system.data` tail; it has no block map at all. Every mutation of its
    /// entries has to become a real block first - the write paths
    /// (`dir_add_linear`, `dir_remove`, `rewrite_entry`) edit a page reached
    /// through `dir_blocks`, and an inline directory has none. Linux does the
    /// same conversion at the same point (`ext4_convert_inline_data`).
    ///
    /// The body is `[parent u32][dirents]`; the destination page is built by
    /// `dir_init` (which writes `.` and `..`) and then the inline dirents are
    /// inserted by `dir_try_insert`, so rec_len and file types are the
    /// format's own rather than this function's guesses.
    pub(crate) fn inline_dir_to_extents(
        &self,
        dir: &mut InodeData,
        dir_ino: u32,
    ) -> VfsResult<bool> {
        if dir.flags & FS_INLINE_DATA_FL == 0 {
            return Ok(false);
        }
        let record = self.inode_record(dir_ino).ok_or(VfsError::Corrupt)?;
        let body =
            mpos_ext4::inode::inline_data(&record, dir.size as usize).ok_or(VfsError::Corrupt)?;
        if body.len() < 4 {
            return Err(VfsError::Corrupt);
        }
        let parent = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
        let block_size = self.block_size();
        // The mapping has to be an extent tree *before* a block is asked for:
        // `bmap_ensure` reads an inline inode's first 60 bytes as data, not as
        // a pointer table, and refuses an inline-flagged directory.
        dir.flags &= !FS_INLINE_DATA_FL;
        dir.flags |= INODE_EXTENTS_FL;
        self.reset_mapping(dir);
        dir.size = 0;
        dir.blocks = 0;
        let (block, allocated) = self.bmap_ensure(dir, dir_ino, 0)?;
        let mut page = alloc::vec![0u8; block_size];
        if !dirent::dir_init(&mut page, self.leaf_limit(block_size), dir_ino, parent) {
            return Err(VfsError::Corrupt);
        }
        let mut bad = false;
        dirent::dir_walk_at(&body[4..], |_at, child, ftype, name| {
            let Ok(name) = core::str::from_utf8(name) else {
                bad = true;
                return false;
            };
            if !dirent::dir_try_insert(&mut page, self.leaf_limit(block_size), name, child, ftype) {
                bad = true;
                return false;
            }
            true
        });
        if bad {
            return Err(VfsError::Corrupt);
        }
        self.update_dir_block(block, dir_ino, dir.generation, |live| {
            live.copy_from_slice(&page);
            true
        });
        dir.size = block_size as u64;
        if allocated {
            dir.blocks += self.block_units(dir.flags);
        }
        // The tail entry names bytes the record no longer holds; the area is
        // rebuilt without it by the xattr store, which reads the record's
        // remaining entries (a `system.data` entry has a name index the store
        // does not carry, so it is dropped rather than mis-stored).
        self.clear_inline_tail(dir_ino)?;
        Ok(true)
    }

    pub(crate) fn dir_add(
        &self,
        dir: &mut InodeData,
        dir_ino: u32,
        name: &str,
        child: u32,
        ftype: u8,
    ) -> VfsResult<()> {
        assert!(
            !name.is_empty() && name.len() <= 255,
            "ext2 names are 1..=255 bytes"
        );
        self.inline_dir_to_extents(dir, dir_ino)?;
        if dir.flags & INODE_INDEX_FL != 0 {
            self.dir_add_indexed(dir, dir_ino, name, child, ftype)
        } else {
            self.dir_add_linear(dir, dir_ino, name, child, ftype)
        }
    }

    /// The linear insert: carve slack out of existing blocks first and grow
    /// the directory by one block only when nothing fits.
    pub(crate) fn dir_add_linear(
        &self,
        dir: &mut InodeData,
        dir_ino: u32,
        name: &str,
        child: u32,
        ftype: u8,
    ) -> VfsResult<()> {
        let block_size = self.block_size();
        let limit = self.leaf_limit(block_size);
        for block in self.dir_blocks(dir) {
            if self.update_dir_block(block, dir_ino, dir.generation, |page| {
                dir_try_insert(page, limit, name, child, ftype)
            }) {
                return Ok(());
            }
        }
        // Nothing fit, so the directory grows by one block past the ones it has.
        let blocks = dir.size / block_size as u64;
        let (block, _allocated) = self.bmap_ensure(dir, dir_ino, blocks)?;
        self.update_dir_block(block, dir_ino, dir.generation, |page| {
            write_dirent(page, 0, child, limit, name, ftype);
            true
        });
        dir.size += block_size as u64;
        dir.blocks += self.block_units(dir.flags);
        Ok(())
    }

    /// Drop `name` from `dir` and report the inode it named. The entry's
    /// space goes to the one before it, so the block stays walkable without a
    /// hole in its middle; an entry with no predecessor is emptied instead,
    /// which is the zero inode a walk skips and a later insert reuses.
    ///
    /// No index bookkeeping: a removal never moves an entry between leaves
    /// and never changes a hash, so the index keeps describing the tree
    /// exactly as it did - which is what Linux's own delete does. The linear
    /// walk finds the entry wherever it lives (index blocks hide behind
    /// whole-block fake dirents, and block 0 of an indexed directory holds
    /// only "." and "..").
    pub(crate) fn dir_remove(
        &self,
        dir: &mut InodeData,
        dir_ino: u32,
        name: &str,
    ) -> VfsResult<u32> {
        self.inline_dir_to_extents(dir, dir_ino)?;
        for block in self.dir_blocks(dir) {
            let mut found = None;
            self.update_dir_block(block, dir_ino, dir.generation, |page| {
                dir_take(page, name, &mut found)
            });
            if let Some(ino) = found {
                return Ok(ino);
            }
        }
        Err(VfsError::NoEntry)
    }

    /// Rewrite the inode number the `..` entry of directory `ino` names.
    ///
    /// Every on-disk directory stores its parent's number in its first block,
    /// as the second entry's `inode` field. A directory that is renamed must
    /// have it rewritten, or the subtree names a parent it no longer sits
    /// under - the one way a rename can leave a tree that does not close.
    ///
    /// Only the number changes: the entry's name (`..`), its length and its
    /// file type stay as they are, so this is an in-place edit of four bytes
    /// rather than a remove and an insert, and the checksum is recomputed by
    /// `update_dir_block` on the way out.
    /// Point the entry `name` in `dir` at `ino`, in place - the four-byte edit
    /// `RENAME_EXCHANGE` is built from, beside [`Self::set_dir_parent`]'s.
    pub(crate) fn rewrite_entry(
        &self,
        dir: &mut InodeData,
        dir_ino: u32,
        name: &str,
        ino: u32,
    ) -> VfsResult<()> {
        self.inline_dir_to_extents(dir, dir_ino)?;
        let mut done = false;
        for block in self.dir_blocks(dir) {
            if self.update_dir_block(block, dir_ino, dir.generation, |page| {
                done = self::dirent::rewrite_dirent_inode(page, name, ino);
                done
            }) {
                return Ok(());
            }
        }
        Err(VfsError::NoEntry)
    }

    pub(crate) fn set_dir_parent(&self, ino: u32, parent: u32) -> VfsResult<()> {
        let mut data = self.read_inode(ino);
        if data.kind() != InodeKind::Dir {
            return Err(VfsError::NotDir);
        }
        // An inline directory's `..` is a word in its body, not a block of its
        // own; give it a block first and the rest of this door is the same.
        self.inline_dir_to_extents(&mut data, ino)?;
        let mut done = false;
        // `..` lives in the directory's first block, and every block of a
        // directory is reached by `dir_blocks` in logical order - so the first
        // one is where to look, and looking at the rest would be reading blocks
        // that cannot hold it.
        if let Some(&block) = self.dir_blocks(&data).first() {
            self.update_dir_block(block, ino, data.generation, |page| {
                done = self::dirent::rewrite_dirent_inode(page, "..", parent);
                done
            });
        }
        if !done {
            return Err(VfsError::Invalid);
        }
        self.write_inode(ino, &data);
        Ok(())
    }

    /// A brand-new inode: reserved fields zeroed, mode and links set, and for
    /// a directory a first block holding "." and "..".
    pub(crate) fn new_inode(
        &self,
        kind: NodeKind,
        parent: u32,
        rdev: Option<(u32, u32)>,
    ) -> VfsResult<u32> {
        let ino = self.alloc_inode()?;
        let block_size = self.block_size();
        // A regular file or a directory on a filesystem that promised extents
        // is born extent-mapped: Linux sets the flag as it creates one, and an
        // inode without it is a block map in a filesystem whose superblock says
        // there are none. A symlink is never extent-mapped anywhere - its
        // sixty bytes hold the target, not a tree.
        let extent = self.sb.has_extents && matches!(kind, NodeKind::File | NodeKind::Dir);
        // The node belongs to whoever is creating it, taken here because
        // this is the one place every create passes through - file, directory,
        // symlink, device node and `O_TMPFILE` alike - and because the
        // creator's identity is a fact about *now*: a name does not remember
        // who first wrote it, and nothing later can reconstruct it.
        let (uid, gid) = crate::sched::current_fs_owner();
        let mut data = InodeData {
            uid: uid as u16,
            gid: gid as u16,
            mode: match kind {
                NodeKind::Dir => S_IFDIR | 0o755,
                // A link's permissions are not consulted by anything - Linux
                // ignores them - but every real ext2 link carries 0777, and a
                // filesystem tool that reads this back should see what it
                // expects.
                NodeKind::Symlink => S_IFLNK | 0o777,
                // A device node's type lives in `i_mode`; the number itself is
                // stored in the block-pointer area by `InodeData::store` from
                // the `rdev` field below. `S_IFBLK` is a real on-disk type -
                // classifying it as a file would describe a block device as
                // ordinary bytes.
                NodeKind::BlockDev => S_IFBLK | 0o600,
                NodeKind::CharDev => S_IFCHR | 0o666,
                _ => S_IFREG | 0o644,
            },
            rdev,
            flags: if extent { INODE_EXTENTS_FL } else { 0 },
            generation: 0,
            size: 0,
            dir_acl: 0,
            links: 1,
            blocks: 0,
            block: [0; 15],
            // Born now, in all three senses: nothing has read it, nothing has
            // changed it, and nothing has written it yet.
            atime: now(),
            ctime: now(),
            mtime: now(),
            // A live inode has no deletion time. `store` writes this word on
            // every metadata edit, so leaving it at a recycled block's value
            // would stamp a brand-new file as already released - which is one
            // of `e2fsck`'s complaints (`docs/notes/` §3.49).
            dtime: 0,
            // A new inode has no external xattr block; the extra area, if the
            // inode has one, holds the attributes until one outgrows it.
            file_acl: 0,
        };
        if extent {
            let mut root = [0u8; EXTENT_ROOT_BYTES];
            ext_init_header(&mut root, 0);
            ext_put_root(&mut data, &root);
        }
        if kind == NodeKind::Dir {
            let (block, allocated) = self.bmap_ensure(&mut data, ino, 0)?;
            data.size = block_size as u64;
            if allocated {
                data.blocks += self.block_units(data.flags);
            }
            data.links = 2;
            self.update_dir_block(block, ino, 0, |page| {
                dir_init(page, self.leaf_limit(page.len()), ino, parent)
            });
        }
        self.write_new_inode(ino, &data);
        if kind == NodeKind::Dir {
            // The group's used-directory count is a promise e2fsck reads: a
            // directory exists here before any block of it is durable, so the
            // count moves now (§3.82). `bg_used_dirs_count` is the descriptor's
            // u16 at offset 16, not the neighbours at 24/26/28.
            let g = (ino - 1) / self.sb.inodes_per_group;
            self.bump_used_dirs(g, 1);
        }
        Ok(ino)
    }
}
