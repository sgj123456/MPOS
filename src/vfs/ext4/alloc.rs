use super::*;

impl Core {
    // ---- groups and allocation ----

    /// Whether every pointer a group's descriptor offers is a block the volume
    /// has.
    ///
    /// A descriptor is the one structure whose numbers *everything* else is
    /// read through - the two bitmaps the allocator writes and the inode table
    /// every inode is found in - so a single bad word in it turns each of those
    /// reads into a request for a block outside the filesystem. Refusing the
    /// group is the answer with the smallest blast radius: the allocator moves
    /// on to the next one, and a read of an inode it holds comes back as the
    /// empty record that means "no such file".
    pub(crate) fn group_is_live(&self, g: &Group) -> bool {
        // Each pointer is checked where it starts, not for the run it covers:
        // the last group of a real volume legitimately has a table that is
        // truncated by the end of the disk, and e2fsck leaves it alone. A slot
        // past that end is refused by `inode_pos`, which knows which slot it is
        // asking for.
        self.block_is_live(g.block_bitmap)
            && self.block_is_live(g.inode_bitmap)
            && self.block_is_live(g.inode_table)
    }

    pub(crate) fn group(&self, g: u32) -> Group {
        assert!(g < self.groups, "ext2 group {g} out of range");
        let desc_size = self.sb.desc_size as usize;
        let (block, off) = self.sb.group_desc_loc(g);
        // Read only as much as the descriptor really is: a 32-byte one is not
        // followed by the high halves, and the bytes after it belong to the
        // next group.
        let mut bytes = [0u8; GROUP_DESC_BYTES_MAX];
        self.read_bytes(block, off, &mut bytes[..desc_size]);
        // The high halves live at 32, 36 and 40 - a word each, sixty-four
        // bits up the descriptor, not the next field along. They exist only
        // in the 64-byte layout; a 32-byte one simply has 32-bit pointers.
        let high = desc_size >= 64;
        let wide = |lo: usize, at: usize| {
            le32(&bytes, lo) as u64
                | if high {
                    (le32(&bytes, at) as u64) << 32
                } else {
                    0
                }
        };
        Group {
            block_bitmap: wide(0, 32),
            inode_bitmap: wide(4, 36),
            inode_table: wide(8, 40),
            free_blocks: le16(&bytes, 12) as u32
                + if desc_size >= 46 {
                    (le16(&bytes, 44) as u32) << 16
                } else {
                    0
                },
            free_inodes: le16(&bytes, 14) as u32
                + if desc_size >= 48 {
                    (le16(&bytes, 46) as u32) << 16
                } else {
                    0
                },
            flags: le16(&bytes, 18),
        }
    }

    /// Push a change in free block/inode counts to both the group descriptor
    /// and the superblock, so the on-disk bookkeeping is right after every
    /// single allocation rather than at some future flush.
    ///
    /// The two structures carry the same two numbers at *different* offsets,
    /// and the easy mistake is to carry one over to the other:
    ///
    /// * a group descriptor is `u32, u32, u32, u16, u16, u16` - free blocks at
    ///   12, free inodes at **14**, used directories at 16;
    /// * the superblock is `u32, u32, u32, u32, u32` - free blocks at 12, free
    ///   inodes at **16**.
    ///
    /// Writing the inode delta at 14 in the superblock does not fail loudly:
    /// it straddles the two counters, so the free-block u32 ends up with a
    /// stray 0xffff in its high half and `statfs` reports an absurd number.
    pub(crate) fn bump_free(&self, g: u32, blocks: i32, inodes: i32) {
        self.bump_free_units(g, blocks, inodes, blocks, inodes);
    }

    /// §3.89: the descriptor's free-block count and the superblock's are not in
    /// the same unit on a `bigalloc` volume - the group counts **clusters**
    /// (one bitmap bit each) while the superblock counts **blocks** (§3.72
    /// measured 2008 vs 32128, a ratio apart). So an allocation moves the two
    /// by different amounts, and one call carries both deltas.
    fn bump_free_units(
        &self,
        g: u32,
        group_blocks: i32,
        group_inodes: i32,
        super_blocks: i32,
        super_inodes: i32,
    ) {
        let block_size = self.block_size();
        let desc_size = self.sb.desc_size as usize;
        let at = g as usize * desc_size;
        // The descriptor table starts at the block right after the *superblock*,
        // wherever that is (§3.72): on a `bigalloc` 1 KiB volume
        // `s_first_data_block` is 0 while the superblock is still in block 1,
        // and deriving this from the data start wrote a descriptor over the
        // superblock itself.
        let desc_block = self.sb.sb_block + 1 + (at / block_size) as u64;
        let desc_off = at % block_size;
        // The same two numbers, twice, in two shapes: u16 pairs in the
        // descriptor (with a high half once the layout is 64 bytes) and u32s
        // in the superblock (with a high word once block numbers are 64 bits).
        let wide = desc_size >= 64;
        self.update_block(desc_block, |page| {
            // Read the pair as one number, add, write the pair back: a carry
            // out of the low u16 is the whole point of the high one, and
            // adding to each half separately loses it.
            let bump = |page: &mut [u8], lo: usize, hi: usize, delta: i32| {
                let was = le16(page, lo) as u32
                    + if wide {
                        (le16(page, hi) as u32) << 16
                    } else {
                        0
                    };
                let now = (was as i64 + delta as i64) as u32;
                set16(page, lo, now as u16);
                if wide {
                    set16(page, hi, (now >> 16) as u16);
                }
            };
            bump(page, desc_off + 12, desc_off + 44, group_blocks);
            bump(page, desc_off + 14, desc_off + 46, group_inodes);
            true
        });
        self.update_block(self.sb.sb_block, |page| {
            let at = self.sb.sb_off;
            if self.sb.has_64bit {
                // Read the pair as one number: a carry out of the low word is
                // the whole point of the high one, and adding to each half
                // separately loses it.
                let was = le32(page, at + 12) as u64 | ((le32(page, at + 344) as u64) << 32);
                let now = (was as i64 + super_blocks as i64) as u64;
                set32(page, at + 12, now as u32);
                // 344, not 340: 340 is the high half of the *reserved* count.
                set32(page, at + 344, (now >> 32) as u32);
            } else {
                set32(
                    page,
                    at + 12,
                    (le32(page, at + 12) as i64 + super_blocks as i64) as u32,
                );
            }
            // Inodes are counted in 32 bits everywhere: there is no high word
            // for them to carry into.
            set32(
                page,
                at + 16,
                (le32(page, at + 16) as i64 + super_inodes as i64) as u32,
            );
            if self.sb.has_metadata_csum {
                // The counters above live inside what the superblock's own
                // checksum covers; leaving the old value behind would make
                // this write a write with a lie attached.
                let c = self::csum::sb_csum(&page[at..at + 1020]);
                set32(page, at + 1020, c);
            }
            true
        });
        // The counts just moved are inside the descriptor the group's own
        // checksum covers - and the bitmaps that changed hands with them
        // carry checksums of their own. One call puts the group back to
        // self-consistent.
        self.refresh_group_csums(g);
    }

    /// Move a group's used-directory count (`bg_used_dirs_count`, a u16 at
    /// descriptor offset 16) by one. It is the number `statfs`'s directory
    /// total and e2fsck's group summary both read, and this driver used to
    /// leave it at whatever mke2fs set: creating three directories on a fresh
    /// image made `e2fsck -fn` answer `组 #0 的目录计数错误 (2, counted=5)`
    /// (§3.82). The descriptor is inside its own checksum, so the fold is
    /// refreshed with the count.
    pub(crate) fn bump_used_dirs(&self, g: u32, delta: i16) {
        let block_size = self.block_size();
        let desc_size = self.sb.desc_size as usize;
        let at = g as usize * desc_size;
        let desc_block = self.sb.sb_block + 1 + (at / block_size) as u64;
        let desc_off = at % block_size;
        let changed = self.update_block(desc_block, |page| {
            let was = le16(page, desc_off + 16) as i32;
            let now = was + delta as i32;
            if now < 0 || now > u16::MAX as i32 {
                return false;
            }
            set16(page, desc_off + 16, now as u16);
            true
        });
        if changed {
            self.refresh_group_csums(g);
        }
    }

    pub(crate) fn alloc_block(&self) -> VfsResult<u64> {
        // §3.89: on a `bigalloc` volume the bitmap's unit is the **cluster** -
        // one bit covers `blocks_per_cluster` blocks, and the descriptor's
        // free count is clusters while the superblock's is blocks (§3.72).
        // The number handed out is the cluster's first block; the whole unit
        // is zeroed, because a fresh allocation reads as zeros.
        let ratio = self.sb.blocks_per_cluster() as u64;
        let per_group = self.sb.blocks_per_group as u64;
        for g in 0..self.groups {
            let mut group = self.group(g);
            if group.free_blocks == 0 || !self.group_is_live(&group) {
                continue;
            }
            if group.flags & GROUP_BLOCK_UNINIT != 0 {
                self.init_block_group(g);
                group = self.group(g);
                if group.free_blocks == 0 {
                    continue;
                }
            }
            let first = self.sb.first_data_block as u64 + g as u64 * per_group;
            let mut found = None;
            self.update_block(group.block_bitmap, |page| {
                for (byte_i, byte) in page.iter_mut().enumerate() {
                    if *byte == 0xff {
                        continue;
                    }
                    let bit = byte.trailing_ones();
                    *byte |= 1 << bit;
                    let block = first + (byte_i * 8 + bit as usize) as u64 * ratio;
                    if block < self.sb.blocks_count {
                        found = Some(block);
                    }
                    break;
                }
                found.is_some()
            });
            if let Some(block) = found {
                self.bump_free_units(g, -1, 0, -(ratio as i32), 0);
                for offset in 0..ratio {
                    self.update_block_fresh(block + offset, |page| {
                        page.fill(0);
                        true
                    });
                }
                return Ok(block);
            }
        }
        Err(VfsError::NoSpace)
    }

    /// Record that this group's inodes have now been used as far as table
    /// index `idx`: the `bg_itable_unused` tail shrinks to keep that inode
    /// inside the used region. Lives only in the 64-byte descriptor, where
    /// the field sits at 28 with its high half at 50.
    fn push_itable_high_water(&self, g: u32, idx: u32) {
        // The field exists whenever the descriptor layout is the `uninit_bg`
        // one - `GDT_CSUM` or `metadata_csum` - not only on a 64-bit volume:
        // a 32-byte descriptor carries it as a u16 at offset 28, and this
        // volume's group 0 promised 2036 unused tail slots. Taking a slot
        // without moving that promise is exactly what e2fsck names (§3.79).
        if !(self.sb.has_64bit || self.sb.has_gdt_csum || self.sb.has_metadata_csum) {
            return;
        }
        let per = self.sb.inodes_per_group;
        let desc_size = self.sb.desc_size as usize;
        let bs = self.block_size();
        let at = g as usize * desc_size;
        let block = self.sb.sb_block + 1 + (at / bs) as u64;
        let off = at % bs;
        self.update_block(block, |page| {
            let was = le16(page, off + 28) as u32
                + if desc_size >= 52 {
                    (le16(page, off + 50) as u32) << 16
                } else {
                    0
                };
            if idx < per.saturating_sub(was) {
                return false;
            }
            let unused = per - (idx + 1);
            set16(page, off + 28, unused as u16);
            if desc_size >= 52 {
                set16(page, off + 50, (unused >> 16) as u16);
            }
            true
        });
    }

    /// Lay down a group's block bitmap the first time a block is taken from it.
    ///
    /// `mke2fs` leaves most groups' block bitmaps *uninitialized*
    /// (`bg_flags & GROUP_BLOCK_UNINIT`) and records every one of the group's
    /// blocks as free; the bits on disk are zero, so an allocator that scans
    /// the bitmap finds its first clear bit and hands out the group's own
    /// metadata - the bitmap's own block, the inode bitmap, the head of the
    /// inode table - as if it were data. Nothing notices until e2fsck walks
    /// the group, so the lazy answer is the honest one: the layout is
    /// *measured* (`docs/notes/` §3.104), and laying it down before the first
    /// block is taken costs one bitmap write.
    ///
    /// What a group owns, all of it measured on real images:
    ///
    /// * its own block bitmap, inode bitmap and
    ///   `ceil(inodes_per_group * inode_size / block_size)` inode-table
    ///   blocks - 514 bits on the 1 KiB image;
    /// * nothing at all when `flex_bg` keeps them in the flex's first group
    ///   (a member's bitmap measured `free 8192`);
    /// * when it carries a superblock/descriptor backup (group 0, 1, or a
    ///   power of 3, 5 or 7 with `sparse_super`, otherwise every group): the
    ///   superblock's block, the primary table's `ceil(groups * desc_size /
    ///   block_size)` blocks and `s_reserved_gdt_blocks` beyond them - 772
    ///   bits, and its descriptor counted those 258 blocks as free.
    ///
    /// The descriptor's count is already net of a virgin group's *own local*
    /// metadata (`8192 - 514 = 7678` measured), so the common case moves no
    /// count; the delta carries the cases where the range holds metadata the
    /// count did not exclude.
    /// Whether group `g` carries a copy of the superblock and the descriptor
    /// table. The rule lives on `Super::is_backup_group` so an image reader
    /// and the allocator answer one question one way (§3.121).
    pub(crate) fn is_backup_group(&self, g: u32) -> bool {
        self.sb.is_backup_group(g)
    }

    pub(crate) fn init_block_group(&self, g: u32) {
        let bs = self.block_size() as u64;
        let per = self.sb.blocks_per_group as u64;
        let first = self.sb.first_data_block as u64;
        let start = first + g as u64 * per;
        let count = per.min(self.sb.blocks_count.saturating_sub(start)) as usize;
        let itable = (self.sb.inodes_per_group as u64 * self.sb.inode_size as u64).div_ceil(bs);
        let desc_blocks = (self.groups as u64 * self.sb.desc_size as u64).div_ceil(bs);
        // The end of the group's own range: `first + g*per .. + count`.
        let end = start + count as u64;
        let in_range = |block: u64| block >= start && block < end;
        let mut used = alloc::vec::Vec::new();
        used.resize(count, false);
        let mut mark = |block: u64| {
            if in_range(block) {
                used[(block - start) as usize] = true;
            }
        };
        let group = self.group(g);
        let mut own = 0i64;
        for b in [group.block_bitmap, group.inode_bitmap] {
            if in_range(b) {
                own += 1;
            }
            mark(b);
        }
        for b in 0..itable {
            let block = group.inode_table + b;
            if in_range(block) {
                own += 1;
            }
            mark(block);
        }
        // A flex's first group hosts every member's metadata; a member's own
        // bitmap may therefore contain some of it (when the leader's range
        // overflowed) or none of it. Walking the members whose descriptors
        // place blocks inside this range marks exactly what the range holds.
        let flex = if self.sb.has_flex_bg {
            1u32 << self.sb.log_groups_per_flex
        } else {
            1
        };
        let flex_start = g - g % flex;
        for d in flex_start..(flex_start + flex).min(self.groups) {
            let dg = self.group(d);
            // The leader's descriptor already excludes every member's
            // metadata that lands in its range (measured: free 4080 of 8192
            // for a leader hosting eight groups' 514-bit copies), so those
            // blocks belong in `own` exactly like the leader's own - the
            // leader's own bitmap and table were counted above, so only the
            // other members add here (`docs/notes/` §3.111).
            let mut count = |block: u64| {
                if d != g && in_range(block) {
                    own += 1;
                }
                mark(block);
            };
            count(dg.block_bitmap);
            count(dg.inode_bitmap);
            for b in 0..itable {
                count(dg.inode_table + b);
            }
        }
        if self.is_backup_group(g) {
            // The superblock sits at the group's first block on every block
            // size: on a 1 KiB volume `first_data_block` is 1, so group 1's
            // superblock is block 1 + 8192 = its own start.
            mark(start);
            for b in 0..(desc_blocks + self.sb.reserved_gdt_blocks as u64) {
                mark(start + 1 + b);
            }
            // A backup group's descriptor already counts its superblock, the
            // descriptor copy and the reserved GDT as used (measured: 772
            // bits on group 1 of a 1 KiB volume, free 7420 of 8192), so those
            // blocks belong in `own` too - `own` is the part the descriptor
            // has *already* excluded. Counting only the bitmaps and the table
            // here made a virgin backup group's delta positive by the backup
            // copy's 258 blocks, and laying the group down stole them from the
            // free count a second time (`docs/notes/` §3.111).
            let backup_blocks = 1 + desc_blocks + self.sb.reserved_gdt_blocks as u64;
            for b in 0..backup_blocks {
                let block = start + b;
                if in_range(block) {
                    own += 1;
                }
            }
        }
        let used_count = used.iter().filter(|b| **b).count() as i64;
        let delta = used_count - own;
        // A `bigalloc` volume's bitmap counts **clusters**, not blocks, and its
        // descriptor's free count is already net of the clusters this group's
        // own metadata touches (`mke2fs` leaves that arithmetic done): a virgin
        // non-flex group measured 8192 - 129 clusters where the bitmap block,
        // the inode bitmap and the group's 2048-block inode table cover 129
        // clusters, and a flex member's metadata lives in its leader's range so
        // it has none to mark. So the mask is built from the blocks above, one
        // bit per cluster, and the descriptor's counts do not move (§3.107).
        let big = self.sb.has_bigalloc;
        let ratio = self.sb.blocks_per_cluster() as u64;
        let clusters_per_group = (per / ratio) as usize;
        let bits = if big {
            clusters_per_group
        } else {
            per as usize
        };
        let valid = if big {
            (count as u64).div_ceil(ratio) as usize
        } else {
            count
        };
        let mut units = alloc::vec::Vec::new();
        units.resize(bits, false);
        if big {
            for (i, on) in used.iter().enumerate() {
                if !*on {
                    continue;
                }
                let block = start + i as u64;
                let unit = (block - first) / ratio;
                let bit = unit as usize - g as usize * clusters_per_group;
                if bit < bits {
                    units[bit] = true;
                }
            }
        }
        // The valid bits of this bitmap are the volume's blocks-per-group; the
        // tail past the last block of a short final group is padding e2fsck
        // wants set (`Inode 位图末尾的填充值未设置` was the twin warning for
        // the inode bitmap in §3.102).
        self.update_block_fresh(group.block_bitmap, |page| {
            page.fill(0);
            if big {
                for (i, on) in units.iter().enumerate() {
                    if *on {
                        page[i / 8] |= 1 << (i % 8);
                    }
                }
            } else {
                for (i, on) in used.iter().enumerate() {
                    if *on {
                        page[i / 8] |= 1 << (i % 8);
                    }
                }
            }
            for bit in valid..bits {
                page[bit / 8] |= 1 << (bit % 8);
            }
            true
        });
        let desc_size = self.sb.desc_size as usize;
        let at = g as usize * desc_size;
        let desc_block = self.sb.sb_block + 1 + (at / self.block_size()) as u64;
        let desc_off = at % self.block_size();
        self.update_block(desc_block, |page| {
            let flags = le16(page, desc_off + 18) & !GROUP_BLOCK_UNINIT;
            set16(page, desc_off + 18, flags);
            true
        });
        if delta != 0 {
            self.bump_free_units(g, -(delta as i32), 0, -(delta as i32), 0);
        } else {
            self.refresh_group_csums(g);
        }
    }

    /// Lay down a group's inode table and bitmap the first time an inode is
    /// taken from it.
    ///
    /// `mke2fs` leaves most groups' inode tables/bitmaps *uninitialized*
    /// (`bg_flags & BG_INODE_UNINIT`) and records the whole group as free; the
    /// first allocation in such a group is what turns its descriptor into a
    /// normal one. This driver used to take the bit and leave the flag set, so
    /// e2fsck answered `位于 /d (12) 的项 "zz-meta-1462" 引用了组 5 中的 inode
    /// 10476，但该组被设置了 _INODE_UNINIT 标志。` - a name pointing into a
    /// table the descriptor still calls virgin (§3.102). The bitmap is zeroed
    /// (a virgin group has no used inode), the table is zeroed when the
    /// descriptor does not already promise it, the flag goes, and the
    /// descriptor's checksums are re-stamped.
    fn init_inode_group(&self, g: u32) {
        let group = self.group(g);
        let bs = self.block_size();
        let ino_len = (self.sb.inodes_per_group as usize).div_ceil(8);
        self.update_block(group.inode_bitmap, |page| {
            page[..ino_len].fill(0);
            // The bits past `inodes_per_group` are padding, and e2fsck wants
            // them set - `Inode 位图末尾的填充值未设置` was the one warning left.
            page[ino_len..].fill(0xff);
            true
        });
        if group.flags & GROUP_INODE_ZEROED == 0 {
            let inode_size = self.sb.inode_size as u64;
            let per = self.sb.inodes_per_group as u64;
            let blocks = (per * inode_size).div_ceil(bs as u64);
            for b in 0..blocks {
                self.update_block_fresh(group.inode_table + b, |page| {
                    page.fill(0);
                    true
                });
            }
        }
        let desc_size = self.sb.desc_size as usize;
        let at = g as usize * desc_size;
        let desc_block = self.sb.sb_block + 1 + (at / bs) as u64;
        let desc_off = at % bs;
        self.update_block(desc_block, |page| {
            let flags = le16(page, desc_off + 18) & !GROUP_INODE_UNINIT;
            set16(page, desc_off + 18, flags | GROUP_INODE_ZEROED);
            true
        });
        self.refresh_group_csums(g);
    }

    pub(crate) fn alloc_inode(&self) -> VfsResult<u32> {
        // Orphaned numbers whose last mapping has gone are freed here, because
        // this is task context and releasing them needs block I/O: the path
        // that *notices* a mapping went is `Drop`, which may run inside a
        // process exit under the task table's lock (`Core::pinned`).
        self.drain_ready();
        let per_group = self.sb.inodes_per_group as u64;
        for g in 0..self.groups {
            let group = self.group(g);
            if group.free_inodes == 0 || !self.group_is_live(&group) {
                continue;
            }
            if group.flags & GROUP_INODE_UNINIT != 0 {
                self.init_inode_group(g);
            }
            // Group 0's bitmap starts with the reserved inodes; allocation
            // begins past them at s_first_ino.
            let start = if g == 0 {
                self.sb.first_ino as usize - 1
            } else {
                0
            };
            let mut found = None;
            self.update_block(group.inode_bitmap, |page| {
                for bit in start..self.sb.inodes_per_group as usize {
                    if page[bit / 8] & (1 << (bit % 8)) == 0 {
                        page[bit / 8] |= 1 << (bit % 8);
                        found = Some(g as u64 * per_group + bit as u64 + 1);
                        break;
                    }
                }
                found.is_some()
            });
            if let Some(ino) = found {
                // A number that comes back out of the bitmap is a new
                // incarnation: every handle made before this call belongs to
                // whatever file held the number last, and must be refused
                // rather than answer about this one (§6.71a). The bump belongs
                // *here* and not in `free_inode`, because a descriptor that
                // outlives `unlink` still reads its bytes -
                // `docs/notes/` §6.71a measured them intact - and it can only
                // do that while its handle is still the current incarnation.
                self.bump_generation(ino as u32);
                // Both words are disk data and neither is authoritative over
                // the other, so the honest answer is that the volume is
                // inconsistent: refuse the allocation and leave the bit set -
                // an inode marked used that is not costs one slot, while the
                // reverse hands one inode to two owners.
                if ino > self.sb.inodes_count as u64 {
                    return Err(VfsError::Corrupt);
                }
                // An inode taken from the table's never-used tail moves the
                // group's unused count down with it: that count is not an
                // opinion about free space but a promise about which table
                // slots were never written, and a used inode inside the
                // promised-virgin tail is the error e2fsck names.
                self.push_itable_high_water(g, ((ino - 1) % per_group) as u32);
                self.bump_free(g, 0, -1);
                // The number must name a record: a bitmap bit that does not
                // map into the table is the same inconsistency the count above
                // refuses. The record itself is zeroed and written by
                // `new_inode`'s single fresh-inode edit, not here - writing it
                // twice is the seventh block write item 342 removed.
                if self.inode_pos(ino as u32).is_none() {
                    return Err(VfsError::Corrupt);
                }
                return Ok(ino as u32);
            }
        }
        Err(VfsError::NoSpace)
    }

    /// Give one block back to the group it came from: clear its bitmap bit,
    /// put the free count back. The contents are left alone - ext2 promises
    /// nothing about them, and [`Self::alloc_block`] zeroes a block before
    /// anyone gets it.
    pub(crate) fn free_block(&self, block: u64) {
        let ratio = self.sb.blocks_per_cluster() as u64;
        let per_group = self.sb.blocks_per_group as u64;
        let first = self.sb.first_data_block as u64;
        // The number arrives out of an inode's own mapping, so it is disk data.
        // One below the first data block would underflow the subtraction here
        // and one in a group past the volume would index a descriptor that does
        // not exist. Neither is this filesystem's block to give back, and
        // leaving its bit set is the safe direction to be wrong in: the count
        // comes out one block short, where freeing a block twice hands the same
        // one to two owners.
        if block < first {
            return;
        }
        // On `bigalloc` the bitmap's bit is the **cluster** the block belongs
        // to (§3.89), and every block of one cluster maps to the same bit: the
        // first free takes the whole unit back, the rest find it clear and
        // change nothing. Counting them again would give the cluster away a
        // second time.
        let bit = ((block - first) / ratio) % (per_group / ratio);
        let g = ((block - first) / per_group) as u32;
        if g >= self.groups {
            return;
        }
        let group = self.group(g);
        if !self.group_is_live(&group) {
            return;
        }
        let mut cleared = false;
        self.update_block(group.block_bitmap, |page| {
            let byte = &mut page[(bit / 8) as usize];
            let mask = 1u8 << (bit % 8);
            if *byte & mask == 0 {
                return false;
            }
            *byte &= !mask;
            cleared = true;
            true
        });
        if cleared {
            self.bump_free_units(g, 1, 0, ratio as i32, 0);
        }
    }

    /// Free every block `data` maps. A block map's are the direct ones plus
    /// whatever the two levels of indirection reach - the indirect blocks
    /// themselves last, once nothing points through them - and a zero pointer
    /// is a hole, something nothing was ever allocated for. An extent tree's
    /// are the runs its leaves name, plus the tree's own blocks.
    ///
    /// A fast symlink has no blocks to free and must not be walked: its
    /// "pointers" are the *text* of the name it stands for, and a target that
    /// reads as a number would take blocks out of somebody else's file -
    /// or, when it does not read as a plausible one at all, walk off the end
    /// of the group table and take the kernel with it.
    pub(crate) fn free_blocks_of(&self, data: &InodeData) {
        if data.is_fast_symlink() {
            return;
        }
        if self.is_extent_mapped(data) {
            self.free_extents_of(data);
            return;
        }
        let per_block = self.block_size() / 4;
        for entry in &data.block[..DIRECT_BLOCKS] {
            if *entry != 0 {
                self.free_block(*entry as u64);
            }
        }
        // Block 12 is single-indirect, block 13 double: same walk, one level
        // apart, which is what the flag says.
        for (double, indirect) in [(false, data.block[12]), (true, data.block[13])] {
            if indirect != 0 {
                self.free_indirect(indirect as u64, per_block, double);
            }
        }
    }

    /// Free what one indirect block points at, then the block itself. A
    /// double-indirect points at indirect blocks rather than data, so its
    /// contents are freed one level down: the same walk, one step deeper.
    pub(crate) fn free_indirect(&self, block: u64, per_block: usize, double: bool) {
        for i in 0..per_block {
            let Some(target) = self.ptr_at(block, i) else {
                continue;
            };
            if double {
                self.free_indirect(target, per_block, false);
            } else {
                self.free_block(target);
            }
        }
        self.free_block(block);
    }

    /// Release an inode whose last name is gone: its data blocks first, then
    /// its record, then its bitmap bit. Each block puts its own count back as
    /// it goes, so only the inode is counted here.
    ///
    /// The record has to be **written**, not merely stopped being mentioned.
    /// Freeing a block tells the allocator it may hand the block out again; it
    /// says nothing to the inode record, which still carries `i_size`, the link
    /// count and every block pointer it had while alive. So the next owner
    /// legitimately claims the block while a record nothing can reach claims it
    /// too - and `e2fsck` walks the inode *table*, not the reachable tree, so it
    /// reports two inodes sharing a block. Measured on real ext4
    /// (the `freeino` probe, inode 4855994): Linux's `ext4_free_inode` sets
    /// `i_size`, `i_links_count` and `i_blocks` to zero, zeroes the extent tree,
    /// stamps `i_dtime`, and **keeps** mode, owner, flags and the timestamps -
    /// a check still names the record by them, so this is not a memset.
    /// (`docs/notes/` §3.49)
    pub(crate) fn free_inode(&self, ino: u32) {
        if !self.inode_is_live(ino) {
            return;
        }

        // The attribute storage is named by the record this call is about to
        // zero (an external block in `i_file_acl`, hidden inodes in its
        // entries), so capture the pointers first and release the storage
        // after the record no longer names it.
        let (xattr_inodes, xattr_block) = self.xattr_storage_of(ino);
        let mut data = self.read_inode(ino);
        self.free_blocks_of(&data);
        // What a released inode says about itself: no size, no links, no
        // blocks and no pointer to one. Everything a checker uses to *name*
        // the record (mode, owner, flags, times) is left as it was.
        data.size = 0;
        data.links = 0;
        data.blocks = 0;
        data.block = [0; 15];
        // An extent-mapped record keeps a *parsable, empty* tree rather than
        // zeroed words (`EXTENT_MAGIC`, no entries, the 60-byte root's
        // capacity). This is not cosmetic: e2fsck scans every inode-table
        // block and declares the block garbage once more than half of its
        // records carry `EXTENTS_FL` over an unparsable header - and the
        // clear it offers then takes the *live* inodes that share the block
        // with the freed ones. Measured on the installed image: a `rm -rf`
        // that freed thirteen records in one table block left it insane, and
        // `e2fsck -fy` deleted three surviving files sitting beside them
        // (`/root/.profile`, `/root/.cargo/env`, a `cargo-miri` symlink) -
        // whitespace a checker should read as "freed", not "corrupt". Linux's
        // `ext4_free_inode` re-initialises the header for the same reason
        // (`docs/notes/` §3.129).
        if data.flags & INODE_EXTENTS_FL != 0 {
            data.block[0] = u32::from(mpos_ext4::extent::EXTENT_MAGIC);
            data.block[1] = 4;
        }
        data.dtime = now();
        self.write_inode(ino, &data);

        // A hidden inode or a shared block only has its reference count
        // dropped; a private one is freed. Both come after the record write,
        // so a crash between the two leaks storage rather than leaving an
        // inode that names freed storage - the order §3.52d states and the
        // xattr store itself keeps.
        for ea in xattr_inodes {
            self.release_ea_inode(ea);
        }
        if xattr_block != 0 {
            self.release_xattr_block(xattr_block);
        }

        let g = (ino - 1) / self.sb.inodes_per_group;
        let index = (ino - 1) % self.sb.inodes_per_group;
        let group = self.group(g);
        if !self.group_is_live(&group) {
            return;
        }
        self.update_block(group.inode_bitmap, |page| {
            page[(index / 8) as usize] &= !(1u8 << (index % 8));
            true
        });
        self.bump_free(g, 0, 1);
        // The directory count is a promise about the group's live directories,
        // and a freed directory is one fewer of them.
        if data.kind() == InodeKind::Dir {
            self.bump_used_dirs(g, -1);
        }
    }

    /// Whether `ino` is a number that could name an inode of this volume at
    /// all, decided from the superblock alone: inode 0 is reserved, every
    /// position below is counted from 1, and the table cannot hold more than
    /// `groups * inodes_per_group` of them. Whether the group it lands in is a
    /// group this disk really has is the next question, and
    /// [`inode_pos`](Self::inode_pos) answers that one.
    pub(crate) fn inode_is_live(&self, ino: u32) -> bool {
        ino != 0
            && ino <= self.sb.inodes_count
            && u64::from(ino - 1) < u64::from(self.groups) * u64::from(self.sb.inodes_per_group)
    }

    /// Block and offset of inode `ino`, or `None` when the volume has no such
    /// place.
    ///
    /// `Ext4Fs::inode_of` hands out a handle for any `u32`, and a directory
    /// entry can carry any `u32` too, so this is where an invented inode number
    /// stops being a read request for a block outside the filesystem. The
    /// answer for it is the same one the format has for an empty table slot:
    /// there is no record there, which every caller already reads as a file
    /// that does not exist.
    pub(crate) fn inode_pos(&self, ino: u32) -> Option<(u64, usize)> {
        if !self.inode_is_live(ino) {
            return None;
        }
        let index = (ino - 1) % self.sb.inodes_per_group;
        let group = self.group((ino - 1) / self.sb.inodes_per_group);
        if !self.group_is_live(&group) {
            return None;
        }
        let off = index as usize * self.sb.inode_size as usize;
        let block = group.inode_table + (off / self.block_size()) as u64;
        self.block_is_live(block)
            .then_some((block, off % self.block_size()))
    }
}
