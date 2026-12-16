//! The journal's transaction format: the read side of jbd2's log.
//!
//! ext4 keeps its metadata changes in a transaction log (`jbd2`) so that a
//! crash between two metadata updates replays to a consistent midpoint instead
//! of leaving the record naming storage that never landed
//! (`docs/notes/03-filesystem.md` §3.53). This module is the **format** half of
//! reading that log: the journal superblock, a descriptor block and its tags, a
//! commit block, a revoke table. It holds no journal in memory, allocates only
//! what one block can carry (a descriptor's tags are bounded by the block
//! size), and knows nothing about a device or a mount - the caller feeds it
//! blocks, the same line this crate draws everywhere.
//!
//! # The shapes are measured, not read off a header
//!
//! A mounted Linux is not available to this project, so the shapes here were
//! manufactured and replayed by e2fsprogs itself: a hand-built transaction
//! (descriptor, data, commit) is accepted by `e2fsck -fy`, `debugfs
//! logdump -a` walks it, and the journal superblock's `s_start` names the first
//! block to replay. The one- and two-tag descriptors, the `SAME_UUID` and
//! `LAST_TAG` flags, `ESCAPE` and the revoke table that `logdump` parses are
//! `docs/notes/03-filesystem.md` §3.58; the probes that manufacture them are
//! `docs/notes/probes/probe-ext4-journal.sh`.
//!
//! # What is not here
//!
//! The **replay pass** (order, sequence matching, revoke-before-apply, wrapping
//! and the checkpoint that ends it), and the **writer**. Both are the driver's
//! work on top of these parsers; naming them here keeps the format honest
//! about how much of the journal it understands. `s_maxlen`/`s_first` bound the
//! log, and a journal that declares a feature this module has not measured
//! (journal checksums, fast commit) is refused rather than guessed at; `64BIT`
//! tags are measured and read, and written wide by the driver (§3.128).

use alloc::vec::Vec;

use crate::util::le32;

/// The magic every jbd2 block starts with (`0xc03b3998`), measured at the head
/// of the journal superblock, a descriptor, a commit and a revoke table.
pub const MAGIC: u32 = 0xc03b_3998;

/// Block type of the journal superblock. A `v2` superblock is `4`; `mke2fs`
/// and every kernel that carries `has_journal` write the v2 shape.
pub const SUPERBLOCK_V2: u32 = 4;

/// Block type of a descriptor block: the list of filesystem blocks whose new
/// contents follow it.
pub const DESCRIPTOR: u32 = 1;

/// Block type of a commit block: the transaction is complete through here, and
/// replay only applies transactions whose commit block was found.
pub const COMMIT: u32 = 2;

/// Block type of a revoke table: blocks the transaction invalidated from an
/// earlier one. Its records are applied *before* any replay writes, which is
/// why the table sits before its commit block.
pub const REVOKE: u32 = 5;

/// A tag whose data block is stored escaped: on replay the magic word is
/// written back as the block's first word (measured: a payload whose first
/// word is zero comes back as `magic`, and one that already held `magic` comes
/// back with it restored).
pub const TAG_ESCAPE: u16 = 0x1;

/// A tag whose filesystem uuid is the same as the previous one's, so the
/// 16-byte uuid word is omitted.
pub const TAG_SAME_UUID: u16 = 0x2;

/// The last tag in a descriptor block.
pub const TAG_LAST: u16 = 0x8;

/// A big-endian 16-bit field: the journal's blocks are big-endian on disk, in
/// contrast to the filesystem's own little-endian words.
fn be16(bytes: &[u8], at: usize) -> u16 {
    if at + 2 > bytes.len() {
        return 0;
    }
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

/// A big-endian 32-bit field.
fn be32(bytes: &[u8], at: usize) -> u32 {
    if at + 4 > bytes.len() {
        return 0;
    }
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// The journal superblock, as `mke2fs` leaves it and as `e2fsck` updates it.
///
/// `start` is the first journal block to replay (`0` means the log is empty and
/// a mount has nothing to do); `sequence` is the transaction number replay
/// expects next. Both are advanced by a checkpoint: the measured replay of a
/// one-transaction log leaves `start 0` and `sequence` two ahead of the value
/// written with the transaction (the +2 is measured, §3.58; the rule behind it
/// is not derived here, so the driver stamps the journal from what it did).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Super {
    /// Number of journal blocks, including this superblock (`s_maxlen`).
    pub maxlen: u32,
    /// The first block of the log (`s_first`, normally 1: block 0 is the
    /// superblock itself).
    pub first: u32,
    /// The transaction number replay expects next (`s_sequence`).
    pub sequence: u32,
    /// The first block to replay (`s_start`); `0` is `s_start = 0`, the log is
    /// empty.
    pub start: u32,
    /// The journal's own incompat word (`s_feature_incompat`); `0` is the
    /// narrow-tag journal `mke2fs` makes.
    pub incompat: u32,
    /// The journal's checksum type (`s_checksum_type`, offset 80); `0` is no
    /// journal checksum, which is what `mke2fs` leaves even with the
    /// filesystem's `metadata_csum` on.
    pub checksum_type: u32,
}

/// The journal's `REVOKE` feature (`s_feature_incompat` bit 0): the log may
/// carry revoke tables, which this reader already follows.
pub const INCOMPAT_REVOKE: u32 = 1 << 0;

/// The journal's `64BIT` feature (`s_feature_incompat` bit 1): every block
/// number on a tag carries a high word too, so a tag widens from 8 to 12 bytes.
/// Measured: `dumpe2fs -h` prints `journal_64bit` for this bit, and a hand-built
/// journal whose tags carry the extra `t_blocknr_high` word is replayed by
/// `e2fsck -fy` (`docs/notes/03-filesystem.md` §3.116). The wide tag is
/// `t_blocknr` be32, `t_checksum` be16, `t_flags` be16, `t_blocknr_high` be32.
pub const INCOMPAT_64BIT: u32 = 1 << 1;

/// The journal's `ASYNC_COMMIT` feature (`s_feature_incompat` bit 2): a commit
/// block that also carries checksums, letting fsync return before the commit
/// block reaches the platter. Not measured; refused.
pub const INCOMPAT_ASYNC_COMMIT: u32 = 1 << 2;

/// The journal's `CHECKSUM_V2` feature (`s_feature_incompat` bit 3): a per-tag
/// `t_checksum` word that this crate has not measured. Refused.
pub const INCOMPAT_CHECKSUM_V2: u32 = 1 << 3;

/// The journal's `CHECKSUM_V3` feature (`s_feature_incompat` bit 4): one crc32c
/// at the tail of each metadata block (descriptor, commit, revoke) instead of a
/// per-tag word. Not measured; refused. (The earlier constants named bit 3
/// "64BIT" and bits 1/2 "CHECKSUM_V2"/"CHECKSUM_V3"; `dumpe2fs -h` measures the
/// names above, so a real v3 journal was being *accepted* and then misparsed -
/// §3.116.)
pub const INCOMPAT_CHECKSUM_V3: u32 = 1 << 4;

/// The journal's `FAST_COMMIT` feature (`s_feature_incompat` bit 5): a compact
/// per-inode delta log stored in the journal. Not measured; refused.
pub const INCOMPAT_FAST_COMMIT: u32 = 1 << 5;

/// The legacy `CHECKSUM` compat feature (`s_feature_compat` bit 0): a crc32c on
/// every journal block. Not measured; refused.
pub const COMPAT_CHECKSUM: u32 = 1 << 0;

/// The features a replay cannot follow safely: the per-block checksum schemes
/// (v2 and v3), the checksum-carrying commit and the fast-commit delta log.
/// `64BIT` is not in this set - it only widens a tag, and that is measured.
pub const UNMEASURED_INCOMPAT: u32 =
    INCOMPAT_ASYNC_COMMIT | INCOMPAT_CHECKSUM_V2 | INCOMPAT_CHECKSUM_V3 | INCOMPAT_FAST_COMMIT;

impl Super {
    /// Read a journal superblock from the log's first block.
    ///
    /// Returns `None` for a block that is not a v2 superblock, or one whose
    /// bounds do not agree (`first` past `maxlen`, `start` past `maxlen`). A
    /// journal that declares a checksum (`v2`/`v3`/legacy compat), a fast-commit
    /// delta log, or an async-commit block this crate has not measured is also
    /// `None`: replaying it would be a guess. `64BIT` is accepted - it only
    /// widens a tag, measured against `e2fsck`.
    pub fn parse(block: &[u8]) -> Option<Self> {
        if block.len() < 84 || be32(block, 0) != MAGIC || be32(block, 4) != SUPERBLOCK_V2 {
            return None;
        }
        let maxlen = be32(block, 16);
        let first = be32(block, 20);
        let sequence = be32(block, 24);
        let start = be32(block, 28);
        let compat = be32(block, 36);
        let incompat = be32(block, 40);
        let checksum_type = be32(block, 80);
        if maxlen == 0 || first == 0 || first > maxlen || start > maxlen {
            return None;
        }
        if incompat & UNMEASURED_INCOMPAT != 0 || compat & COMPAT_CHECKSUM != 0 {
            return None;
        }
        // A journal that names a checksum type without the incompat bit that
        // carries it is inconsistent: refuse rather than replay its tags as if
        // they had no checksum words.
        if checksum_type != 0 {
            return None;
        }
        Some(Self {
            maxlen,
            first,
            sequence,
            start,
            incompat,
            checksum_type,
        })
    }

    /// Whether this log's tags are 12 bytes (`64BIT`): each tag carries a high
    /// word after its flags word, so a descriptor's tag walk steps 12 bytes.
    pub fn wide_tags(&self) -> bool {
        self.incompat & INCOMPAT_64BIT != 0
    }
}

/// One tag of a descriptor block: the filesystem block and the journal block
/// that follows the descriptor and holds its new contents.
///
/// The journal block is positional (the caller counts it while walking the
/// descriptor's data), so it is not repeated here; `escaped` says the replay
/// must restore the magic word in the first four bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tag {
    /// The filesystem block this tag logs.
    pub block: u64,
    /// The tag's raw flags word (`SAME_UUID`/`LAST_TAG`/`ESCAPE` and the
    /// unwritten bits).
    pub flags: u16,
}

impl Tag {
    /// Whether replay restores the magic word in this block's first word.
    pub fn escaped(&self) -> bool {
        self.flags & TAG_ESCAPE != 0
    }

    /// The last tag of its descriptor.
    pub fn last(&self) -> bool {
        self.flags & TAG_LAST != 0
    }
}

/// A descriptor block: the tags that list one transaction's logged blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Descriptor {
    /// The transaction number this descriptor belongs to (`h_sequence`).
    pub sequence: u32,
    /// The tags in the order replay reads their data blocks.
    pub tags: Vec<Tag>,
}

/// Read a descriptor block whose tags are the narrow (8-byte) shape.
///
/// This is the journal `mke2fs` writes on a volume whose journal does not
/// declare `64BIT`. A `64BIT` journal widens each tag to 12 bytes; use
/// [`descriptor_tags`] with `wide_tags = true` for it.
pub fn descriptor(block: &[u8], uuid: &[u8; 16]) -> Option<Descriptor> {
    descriptor_tags(block, uuid, false)
}

/// Read a descriptor block, resolved against the filesystem uuid.
///
/// A tag is 8 bytes (`t_blocknr` be32, `t_checksum` be16, `t_flags` be16) on a
/// narrow journal, and 12 bytes when `wide_tags` (the journal's `64BIT` feature,
/// [`Super::wide_tags`]): the extra `t_blocknr_high` be32 widens the block
/// number, so the tag is `t_blocknr`, `t_checksum`, `t_flags`, `t_blocknr_high`
/// (measured with `e2fsck -fy` replaying a hand-built wide journal, §3.116).
/// A 16-byte uuid follows unless the tag sets [`TAG_SAME_UUID`]. `uuid` is the
/// filesystem's uuid: a tag that carries a different one names a journal from a
/// different volume, so the descriptor is refused rather than replayed. The
/// walk stops after a [`TAG_LAST`] tag (the measured shape has the last tag
/// carry it) and refuses a tag that runs past the block.
///
/// **Block 0 is a legal tag.** It was refused, on the reading that a zeroed tag
/// array is a torn descriptor and block 0 is what a torn one looks like - but on
/// a 4 KiB-block volume the superblock's home *is* block 0 (`s_first_data_block`
/// 0), so the writer journals it in every transaction that touches the free
/// counters, and the mount refused every log it had just written itself: a
/// crashed guest came back read-only with `the journal is not a log this driver
/// can replay` while `debugfs -R logdump` read the same descriptor's six tags
/// (`docs/notes/` §3.131). A torn array is still caught, and by the check that
/// knows: its tags carry no uuid, and the uuid test below refuses them.
pub fn descriptor_tags(block: &[u8], uuid: &[u8; 16], wide_tags: bool) -> Option<Descriptor> {
    if block.len() < 12 || be32(block, 0) != MAGIC || be32(block, 4) != DESCRIPTOR {
        return None;
    }
    let sequence = be32(block, 8);
    let tag_len = if wide_tags { 12 } else { 8 };
    let mut tags = Vec::new();
    let mut at = 12;
    loop {
        if at + tag_len > block.len() {
            return None;
        }
        let low = u64::from(be32(block, at));
        let flags = be16(block, at + 6);
        let high = if wide_tags {
            u64::from(be32(block, at + 8))
        } else {
            0
        };
        let blocknr = low | (high << 32);
        tags.push(Tag {
            block: blocknr,
            flags,
        });
        at += tag_len;
        if flags & TAG_SAME_UUID == 0 {
            if at + 16 > block.len() || block[at..at + 16] != uuid[..] {
                return None;
            }
            at += 16;
        }
        if flags & TAG_LAST != 0 {
            return Some(Descriptor { sequence, tags });
        }
        if tags.len() > block.len() / tag_len {
            // Unreachable given the bound above, kept as the explicit refusal
            // the loop's termination does not depend on.
            return None;
        }
    }
}

/// A commit block's transaction number, if the block is one.
///
/// Replay applies a transaction only when its commit block was found: the
/// descriptor's writes and data may be present while the commit was never
/// issued, and those are the writes that must not land (§3.53).
pub fn commit(block: &[u8]) -> Option<u32> {
    if block.len() < 12 || be32(block, 0) != MAGIC || be32(block, 4) != COMMIT {
        return None;
    }
    Some(be32(block, 8))
}

/// A revoke table: the transaction number and the filesystem blocks it revoked.
///
/// `r_count` at offset 12 is the number of bytes used after the 12-byte header
/// (records included). On a filesystem with the `64BIT` feature each record is
/// two big-endian words (`high`, `low`) making a 64-bit block number; on a
/// 32-bit filesystem it is one. `wide` says which shape the filesystem uses,
/// because the record width follows the *filesystem's* feature word, measured
/// with `debugfs logdump` (§3.58): the same table read the other way produced
/// `Revoke FS block 10127532886327` (two words folded into one) instead of
/// `2358` and `2359`.
///
/// Returns `None` for a block that is not a revoke table, a table whose byte
/// count is malformed, or one whose records run past the block.
pub fn revoke(block: &[u8], wide: bool) -> Option<(u32, Vec<u64>)> {
    if block.len() < 16 || be32(block, 0) != MAGIC || be32(block, 4) != REVOKE {
        return None;
    }
    let sequence = be32(block, 8);
    let used = be32(block, 12) as usize;
    if used < 16 || used > block.len() {
        return None;
    }
    let width = if wide { 8 } else { 4 };
    if !(used - 16).is_multiple_of(width) {
        return None;
    }
    let mut blocks = Vec::with_capacity((used - 16) / width);
    let mut at = 16;
    while at < used {
        let value = if wide {
            (u64::from(be32(block, at)) << 32) | u64::from(be32(block, at + 4))
        } else {
            u64::from(be32(block, at))
        };
        if value == 0 {
            return None;
        }
        blocks.push(value);
        at += width;
    }
    Some((sequence, blocks))
}

/// The type and transaction number of any jbd2 block with a heap-allocated
/// block body - the one question replay asks before it decides what a block is.
pub fn kind(block: &[u8]) -> Option<(u32, u32)> {
    if block.len() < 12 || be32(block, 0) != MAGIC {
        return None;
    }
    Some((be32(block, 4), be32(block, 8)))
}

/// The filesystem superblock's journal fields the mount needs: where the
/// journal inode is, and whether the filesystem was left needing recovery.
///
/// The journal inode number is not stored; ext4 reserves inode 8, which is the
/// measured shape every `mke2fs` image has (§3.56). The `RECOVER` bit in the
/// filesystem's incompat word says the journal has not been replayed since the
/// last unclean unmount.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mount {
    /// The filesystem's incompat word (`s_feature_incompat`, offset 96).
    pub incompat: u32,
    /// The filesystem's compat word (`s_feature_compat`, offset 92).
    pub compat: u32,
}

impl Mount {
    /// Read the fields a replay decision needs out of the filesystem
    /// superblock (the 1024-byte block at byte 1024 of the volume).
    pub fn parse(block: &[u8]) -> Option<Self> {
        if block.len() < 256 {
            return None;
        }
        Some(Self {
            incompat: le32(block, 96),
            compat: le32(block, 92),
        })
    }

    /// Whether the filesystem was left needing journal recovery (`RECOVER`).
    pub fn needs_recovery(&self) -> bool {
        self.incompat & (1 << 2) != 0
    }

    /// Whether the filesystem carries `has_journal` (`COMPAT_HAS_JOURNAL`).
    pub fn has_journal(&self) -> bool {
        self.compat & (1 << 2) != 0
    }
}

/// One filesystem block a committed transaction asks to be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Write<'a> {
    /// The filesystem block the tag names.
    pub block: u64,
    /// The journal block that carries the bytes (still escaped if `escaped`).
    pub data: &'a [u8],
    /// `TAG_ESCAPE`: the journal stored the magic word instead of block 0's
    /// first word, so the replay writes `MAGIC` there and the rest as stored.
    pub escaped: bool,
}

/// What replaying one journal would do: the writes of committed transactions
/// with revoked blocks taken out, plus the transaction number after them.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan<'a> {
    /// The writes, in journal order, with revoked blocks already taken out.
    pub writes: Vec<Write<'a>>,
    /// Every block a committed revoke table named.
    pub revoked: Vec<u64>,
    /// The sequence the journal names after these transactions, i.e. the one
    /// the next transaction would carry.
    pub next_sequence: u32,
    /// How many committed transactions the walk consumed.
    pub transactions: u32,
}

/// Walk the journal region (`blocks[0]` is the journal superblock, in the
/// journal's own block order) and return what a replay of it would write.
///
/// The order is the format's, measured in §3.58: one descriptor, its data
/// blocks in tag order, zero or more revoke tables, then one commit whose
/// sequence is the promise those writes may land. A transaction without its
/// commit is a crash (§3.53), so its writes are dropped. Revoke tables are
/// collected from committed transactions and suppress writes to the blocks
/// they name, which is jbd2's own rule (its replay pass sweeps the revoke
/// lists first, then skips any write whose block is on them). `wide` is the
/// filesystem's 64BIT feature: the revoke records are 8 bytes there and 4
/// bytes otherwise (measured through logdump, §3.58). The *tag* width is a
/// different question, answered by the journal superblock itself
/// ([`Super::wide_tags`]), so a 64-bit journal on a 64-bit filesystem reads
/// 12-byte tags and 8-byte revoke records.
///
/// `None` means the log is not one this reader can follow safely - a sequence
/// that does not match, a block type it does not know, a truncated region -
/// and the caller keeps the volume read-only rather than replaying a guess.
pub fn plan<'a>(blocks: &[&'a [u8]], sb: &Super, uuid: &[u8; 16], wide: bool) -> Option<Plan<'a>> {
    // The log is a **ring** from `first` to `maxlen - 1`: a transaction whose
    // blocks reach the end continues at `first` (measured with e2fsprogs: a
    // descriptor on the last log block, its data on block 1 and its commit on
    // block 2 replays; probe section O, §3.88). `at` therefore advances through
    // `advance`, and the walk is bounded by one turn of the ring - a log can
    // hold at most `maxlen - first` blocks, so a longer walk is a loop.
    let first = sb.first as usize;
    let maxlen = sb.maxlen as usize;
    let advance = |at: usize| -> usize { if at + 1 >= maxlen { first } else { at + 1 } };
    let mut at = sb.start as usize;
    if sb.start != 0 && (at < first || at >= blocks.len() || at >= maxlen) {
        return None;
    }
    let mut steps = 0usize;
    let mut expected = sb.sequence;
    let mut writes: Vec<Write<'a>> = Vec::new();
    let mut revoked: Vec<u64> = Vec::new();
    let mut transactions = 0u32;
    'walk: loop {
        steps += 1;
        if at >= blocks.len() || at >= maxlen || steps > maxlen {
            break;
        }
        let Some((blocktype, sequence)) = kind(blocks[at]) else {
            break;
        };
        match blocktype {
            SUPERBLOCK_V2 => break,
            DESCRIPTOR => {
                // A malformed descriptor at the tail is an append whose
                // blocks never landed whole: it commits nothing, so the walk
                // stops and the committed prefix (if any) still replays. When
                // it is the first block the walk yields no transaction and the
                // caller's refusal below still refuses the whole log.
                let Some(read) = descriptor_tags(blocks[at], uuid, sb.wide_tags()) else {
                    break 'walk;
                };
                if read.sequence != expected {
                    // A block left in the log by an earlier cycle. The log ends
                    // here: a descriptor whose sequence is not the one the log
                    // says comes next belongs to a transaction that was
                    // already checkpointed, and the tail after it is not a
                    // transaction this replay may apply (§3.82).
                    break 'walk;
                }
                at = advance(at);
                let mut pending: Vec<Write<'a>> = Vec::with_capacity(read.tags.len());
                for tag in &read.tags {
                    if at >= blocks.len() || at >= sb.maxlen as usize {
                        return None;
                    }
                    pending.push(Write {
                        block: tag.block,
                        data: blocks[at],
                        escaped: tag.escaped(),
                    });
                    at = advance(at);
                }
                let mut tables: Vec<u64> = Vec::new();
                loop {
                    if at >= blocks.len() || at >= sb.maxlen as usize {
                        break 'walk;
                    }
                    let Some((blocktype, sequence)) = kind(blocks[at]) else {
                        break 'walk;
                    };
                    match (blocktype, sequence) {
                        (REVOKE, sequence) if sequence == expected => {
                            let Some((_, records)) = revoke(blocks[at], wide) else {
                                break 'walk;
                            };
                            tables.extend(records);
                            at = advance(at);
                        }
                        _ => break,
                    }
                }
                if at >= blocks.len() || at >= sb.maxlen as usize {
                    break 'walk;
                }
                let Some(committed) = commit(blocks[at]) else {
                    break 'walk;
                };
                if committed != expected {
                    // Same stale-leftover rule as the descriptor above: a
                    // commit for another sequence ends the log, and the
                    // pending writes are not committed and are dropped.
                    break 'walk;
                }
                at = advance(at);
                writes.extend(pending);
                revoked.extend(tables);
                transactions += 1;
                expected = expected.wrapping_add(1);
            }
            // A commit-only transaction: the journal's own writer emits one for
            // an empty transaction (measured: `debugfs journal_write`), so it is
            // a legal log entry that writes nothing, not a malformed block.
            COMMIT => {
                if sequence != expected {
                    // A commit left by an earlier cycle, the one case §3.82
                    // measured directly: a crash can leave the previous
                    // transaction's commit block beyond the new one, and the
                    // log it describes was already checkpointed - the walk
                    // ends here rather than calling the volume corrupt.
                    break 'walk;
                }
                at = advance(at);
                transactions += 1;
                expected = expected.wrapping_add(1);
            }
            // A block whose header names a type this log never lays down is a
            // torn tail after the committed prefix, not a reason to refuse the
            // prefix; at the head it leaves no transaction and is refused.
            _ => break 'walk,
        }
    }
    writes.retain(|write| !revoked.contains(&write.block));
    // A log that claims a transaction is waiting and yields none is not a
    // clean journal: replaying "nothing" would mount a volume whose owner was
    // promised a transaction. Refuse it, and the mount stays read-only.
    if sb.start != 0 && transactions == 0 {
        return None;
    }
    Some(Plan {
        writes,
        revoked,
        next_sequence: expected,
        transactions,
    })
}

/// Apply a plan, one write at a time, through whatever writes the disk.
///
/// An escaped block is restored from `scratch`: the journal stored the magic
/// word where the block's first word belongs (so that a block whose first word
/// is the magic cannot be mistaken for a journal block), and replay puts it
/// back - measured twice, including a payload that already began with it (§3.58).
/// `scratch` must hold one block; `false` means it did not, or the callback
/// refused a write, and a caller must not checkpoint the journal then.
pub fn apply(
    plan: &Plan<'_>,
    scratch: &mut [u8],
    mut write: impl FnMut(u64, &[u8]) -> bool,
) -> bool {
    for item in &plan.writes {
        if item.escaped {
            if scratch.len() < item.data.len() || scratch.len() < 4 {
                return false;
            }
            scratch[..item.data.len()].copy_from_slice(item.data);
            scratch[..4].copy_from_slice(&MAGIC.to_be_bytes());
            if !write(item.block, &scratch[..item.data.len()]) {
                return false;
            }
        } else if !write(item.block, item.data) {
            return false;
        }
    }
    true
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;
    use alloc::vec;

    const UUID: [u8; 16] = [
        0xbb, 0x59, 0xd0, 0x23, 0x31, 0xfd, 0x49, 0x28, 0xb5, 0x69, 0x54, 0x7b, 0xff, 0xa5, 0x5c,
        0x55,
    ];

    fn header(kind: u32, sequence: u32) -> [u8; 1024] {
        let mut block = [0u8; 1024];
        block[0..4].copy_from_slice(&MAGIC.to_be_bytes());
        block[4..8].copy_from_slice(&kind.to_be_bytes());
        block[8..12].copy_from_slice(&sequence.to_be_bytes());
        block
    }

    fn tag(block: u32, flags: u16) -> [u8; 8] {
        let mut word = [0u8; 8];
        word[0..4].copy_from_slice(&block.to_be_bytes());
        word[4..6].copy_from_slice(&0u16.to_be_bytes());
        word[6..8].copy_from_slice(&flags.to_be_bytes());
        word
    }

    #[test]
    fn a_measured_descriptor_reads_its_tags_and_uuid() {
        // The shape §3.58 measured: block 4417 with LAST_TAG and the volume's
        // uuid after the tag, then a second tag with SAME_UUID and no uuid.
        let mut block = header(DESCRIPTOR, 7);
        block[12..20].copy_from_slice(&tag(4417, TAG_SAME_UUID | TAG_ESCAPE | TAG_LAST));
        block[20..36].copy_from_slice(&UUID);
        let read = descriptor(&block[..], &UUID).expect("a descriptor");
        assert_eq!(read.sequence, 7);
        assert_eq!(read.tags.len(), 1);
        assert_eq!(read.tags[0].block, 4417);
        assert!(read.tags[0].escaped());
        assert!(read.tags[0].last());

        let mut block = header(DESCRIPTOR, 7);
        block[12..20].copy_from_slice(&tag(4417, 0));
        block[20..36].copy_from_slice(&UUID);
        block[36..44].copy_from_slice(&tag(4418, TAG_SAME_UUID | TAG_LAST));
        let read = descriptor(&block[..], &UUID).expect("a descriptor");
        assert_eq!(read.tags[0].block, 4417);
        assert_eq!(read.tags[1].block, 4418);
        assert!(!read.tags[1].escaped());
    }

    /// §3.82: a crash inside a transaction leaves the previous transaction's
    /// commit block beyond the new one. The log has one committed transaction;
    /// the block after it belongs to a cycle that was already checkpointed, so
    /// the walk ends there instead of calling the volume corrupt. Measured by
    /// the rename crash pin, which without this rule could not replay at all.
    #[test]
    fn a_transaction_that_wraps_past_the_logs_end_is_replayed() {
        // Measured with e2fsprogs (probe section O): the descriptor sits on the
        // last log block, its data on block 1 and its commit on block 2 - the
        // ring continues at `first`, not at a truncated end.
        let mut sb_block = header(SUPERBLOCK_V2, 0);
        sb_block[16..20].copy_from_slice(&6u32.to_be_bytes());
        sb_block[20..24].copy_from_slice(&1u32.to_be_bytes());
        sb_block[24..28].copy_from_slice(&3u32.to_be_bytes());
        sb_block[28..32].copy_from_slice(&5u32.to_be_bytes());
        let mut descriptor = header(DESCRIPTOR, 3);
        descriptor[12..20].copy_from_slice(&tag(4417, TAG_LAST));
        descriptor[20..36].copy_from_slice(&UUID);
        let mut data = [0u8; 1024];
        data[..4].copy_from_slice(b"WRAP");
        let blocks = [
            sb_block,
            data,
            header(COMMIT, 3),
            [0u8; 1024],
            [0u8; 1024],
            descriptor,
            [0u8; 1024],
            [0u8; 1024],
        ];
        let refs: Vec<&[u8]> = blocks.iter().map(|b| &b[..]).collect();
        let sb = Super {
            maxlen: 6,
            first: 1,
            sequence: 3,
            start: 5,
            incompat: 0,
            checksum_type: 0,
        };
        let plan = plan(&refs, &sb, &UUID, false).expect("the wrapped transaction replays");
        assert_eq!(plan.transactions, 1);
        assert_eq!(plan.writes.len(), 1);
        assert_eq!(plan.writes[0].block, 4417);
        assert_eq!(&plan.writes[0].data[..4], b"WRAP");
        assert_eq!(plan.next_sequence, 4);
    }

    fn a_stale_commit_beyond_the_committed_transaction_ends_the_walk() {
        let mut sb_block = header(SUPERBLOCK_V2, 1);
        sb_block[16..20].copy_from_slice(&8u32.to_be_bytes());
        sb_block[20..24].copy_from_slice(&1u32.to_be_bytes());
        sb_block[24..28].copy_from_slice(&3u32.to_be_bytes());
        sb_block[28..32].copy_from_slice(&1u32.to_be_bytes());
        let mut descriptor = header(DESCRIPTOR, 3);
        descriptor[12..20].copy_from_slice(&tag(4417, TAG_LAST));
        descriptor[20..36].copy_from_slice(&UUID);
        let mut data = [0u8; 1024];
        data[..4].copy_from_slice(b"DATA");
        let blocks = [
            sb_block,
            descriptor,
            data,
            header(COMMIT, 3),
            header(COMMIT, 2),
            [0u8; 1024],
        ];
        let refs: Vec<&[u8]> = blocks.iter().map(|b| &b[..]).collect();
        let sb = Super {
            maxlen: 8,
            first: 1,
            sequence: 3,
            start: 1,
            incompat: 0,
            checksum_type: 0,
        };
        let plan = plan(&refs, &sb, &UUID, false).expect("the committed transaction replays");
        assert_eq!(plan.transactions, 1);
        assert_eq!(plan.writes.len(), 1);
        assert_eq!(plan.writes[0].block, 4417);
        assert_eq!(plan.next_sequence, 4, "the stale tail is not a transaction");
    }

    #[test]
    fn a_descriptor_from_another_volume_is_refused() {
        let mut block = header(DESCRIPTOR, 1);
        block[12..20].copy_from_slice(&tag(4417, TAG_LAST));
        let mut other = UUID;
        other[0] ^= 1;
        block[20..36].copy_from_slice(&other);
        assert_eq!(descriptor(&block[..], &UUID), None);
    }

    #[test]
    fn a_truncated_descriptor_is_refused() {
        let mut block = header(DESCRIPTOR, 1);
        block[12..20].copy_from_slice(&tag(4417, TAG_LAST));
        assert_eq!(descriptor(&block[..32], &UUID), None, "uuid past the end");
        assert_eq!(descriptor(&block[..16], &UUID), None, "tag runs past");
        assert_eq!(
            descriptor(&header(COMMIT, 1)[..], &UUID),
            None,
            "not a descriptor"
        );
    }

    /// A descriptor may name **block 0**, because on a 4 KiB-block volume the
    /// superblock's home is block 0 (`s_first_data_block` 0) and the writer
    /// journals it in every transaction that touches the free counters.
    /// Refusing the tag refused every such log: a crashed guest came back
    /// read-only with "the journal is not a log this driver can replay" while
    /// `debugfs -R logdump` read the same descriptor's six tags
    /// (`docs/notes/` §3.131).
    #[test]
    fn a_descriptor_may_name_block_zero() {
        let mut block = header(DESCRIPTOR, 1);
        block[12..20].copy_from_slice(&tag(0, 0));
        block[20..36].copy_from_slice(&UUID);
        // Every tag after the first carries SAME_UUID, the shape every
        // measured descriptor has (e2fsprogs prints the flag as `0xa`).
        block[36..44].copy_from_slice(&tag(4417, TAG_LAST | TAG_SAME_UUID));
        let read = descriptor(&block[..], &UUID).expect("block 0 is a legal tag");
        assert_eq!(read.tags.len(), 2, "both tags are read");
        assert_eq!(read.tags[0].block, 0);
        assert_eq!(read.tags[1].block, 4417);
    }

    /// The torn shape the old rule was really about: a descriptor whose tag
    /// array never reached the medium reads as zeros - block 0, no flags, and
    /// sixteen zero bytes where the volume's uuid belongs. The uuid test is
    /// what refuses it, and it refuses it at the first tag as well as at a
    /// zeroed tail behind a whole one.
    #[test]
    fn a_zeroed_tag_array_is_refused() {
        let mut block = header(DESCRIPTOR, 1);
        assert_eq!(
            descriptor(&block[..], &UUID),
            None,
            "a zeroed array carries no uuid"
        );
        block[12..20].copy_from_slice(&tag(4417, 0));
        block[20..36].copy_from_slice(&UUID);
        assert_eq!(
            descriptor(&block[..], &UUID),
            None,
            "a zeroed tail names block 0 where a uuid belongs"
        );
    }

    #[test]
    fn a_commit_block_names_its_transaction() {
        let block = header(COMMIT, 9);
        assert_eq!(commit(&block[..]), Some(9));
        assert_eq!(commit(&header(DESCRIPTOR, 9)[..]), None);
    }

    #[test]
    fn a_measured_revoke_table_reads_wide_and_narrow_records() {
        let mut block = header(REVOKE, 3);
        block[12..16].copy_from_slice(&(16u32 + 8).to_be_bytes());
        block[16..20].copy_from_slice(&0u32.to_be_bytes());
        block[20..24].copy_from_slice(&2358u32.to_be_bytes());
        assert_eq!(revoke(&block[..], true), Some((3, vec![2358])));

        let mut block = header(REVOKE, 3);
        block[12..16].copy_from_slice(&(16u32 + 8).to_be_bytes());
        block[16..20].copy_from_slice(&2358u32.to_be_bytes());
        block[20..24].copy_from_slice(&2359u32.to_be_bytes());
        assert_eq!(revoke(&block[..], false), Some((3, vec![2358, 2359])));
        assert_eq!(
            revoke(&block[..], true),
            Some((3, vec![(2358 << 32) | 2359]))
        );
    }

    #[test]
    fn a_malformed_revoke_table_is_refused() {
        let mut block = header(REVOKE, 3);
        block[12..16].copy_from_slice(&16u32.to_be_bytes());
        assert_eq!(revoke(&block[..], true), Some((3, vec![])), "a header only");
        block[12..16].copy_from_slice(&2000u32.to_be_bytes());
        assert_eq!(revoke(&block[..], true), None, "past the block");
        block[12..16].copy_from_slice(&(16u32 + 6).to_be_bytes());
        block[16..22].copy_from_slice(&[0, 0, 0, 0, 9, 0]);
        assert_eq!(revoke(&block[..], true), None, "not a whole record");
    }

    #[test]
    fn a_journal_superblock_reads_the_measured_words() {
        let mut block = [0u8; 1024];
        block[0..4].copy_from_slice(&MAGIC.to_be_bytes());
        block[4..8].copy_from_slice(&SUPERBLOCK_V2.to_be_bytes());
        block[16..20].copy_from_slice(&4096u32.to_be_bytes());
        block[20..24].copy_from_slice(&1u32.to_be_bytes());
        block[24..28].copy_from_slice(&1u32.to_be_bytes());
        block[28..32].copy_from_slice(&1u32.to_be_bytes());
        let superblock = Super::parse(&block[..]).expect("a journal superblock");
        assert_eq!(superblock.maxlen, 4096);
        assert_eq!(superblock.first, 1);
        assert_eq!(superblock.sequence, 1);
        assert_eq!(superblock.start, 1);
        assert_eq!(superblock.incompat, 0);
        assert_eq!(superblock.checksum_type, 0);
    }

    #[test]
    fn the_journal_feature_bits_carry_the_measured_names() {
        // `dumpe2fs -h` on a journal superblock with each bit set prints these
        // names (probe-ext4-journal.sh, §3.116): that is the measurement that
        // corrects the earlier "bit 3 is 64BIT" reading (bit 3 is CSumV2).
        assert_eq!(INCOMPAT_REVOKE, 1 << 0);
        assert_eq!(INCOMPAT_64BIT, 1 << 1);
        assert_eq!(INCOMPAT_ASYNC_COMMIT, 1 << 2);
        assert_eq!(INCOMPAT_CHECKSUM_V2, 1 << 3);
        assert_eq!(INCOMPAT_CHECKSUM_V3, 1 << 4);
        assert_eq!(INCOMPAT_FAST_COMMIT, 1 << 5);
        assert_eq!(COMPAT_CHECKSUM, 1 << 0);
        assert_eq!(
            UNMEASURED_INCOMPAT,
            INCOMPAT_ASYNC_COMMIT
                | INCOMPAT_CHECKSUM_V2
                | INCOMPAT_CHECKSUM_V3
                | INCOMPAT_FAST_COMMIT
        );
        assert_eq!(UNMEASURED_INCOMPAT & INCOMPAT_64BIT, 0, "64BIT is served");
    }

    #[test]
    fn a_64bit_journal_is_accepted_and_checksum_journals_are_refused() {
        let mut block = [0u8; 1024];
        block[0..4].copy_from_slice(&MAGIC.to_be_bytes());
        block[4..8].copy_from_slice(&SUPERBLOCK_V2.to_be_bytes());
        block[16..20].copy_from_slice(&4096u32.to_be_bytes());
        block[20..24].copy_from_slice(&1u32.to_be_bytes());
        block[40..44].copy_from_slice(&INCOMPAT_64BIT.to_be_bytes());
        let wide = Super::parse(&block[..]).expect("64-bit tags are measured");
        assert!(wide.wide_tags());
        for bit in [
            INCOMPAT_ASYNC_COMMIT,
            INCOMPAT_CHECKSUM_V2,
            INCOMPAT_CHECKSUM_V3,
            INCOMPAT_FAST_COMMIT,
        ] {
            block[40..44].copy_from_slice(&bit.to_be_bytes());
            assert_eq!(
                Super::parse(&block[..]),
                None,
                "feature {bit:#x} is unmeasured and refused"
            );
        }
        // A legacy compat checksum, and a checksum_type with no incompat bit
        // to carry it, are both refused rather than replayed as unchecksummed.
        block[40..44].copy_from_slice(&0u32.to_be_bytes());
        block[36..40].copy_from_slice(&COMPAT_CHECKSUM.to_be_bytes());
        assert_eq!(Super::parse(&block[..]), None, "legacy compat checksum");
        block[36..40].copy_from_slice(&0u32.to_be_bytes());
        block[80..84].copy_from_slice(&1u32.to_be_bytes());
        assert_eq!(Super::parse(&block[..]), None, "checksum_type with no bit");
    }

    #[test]
    fn a_widened_tag_reads_a_block_above_the_thirty_two_bit_line() {
        // A `64BIT` journal's tag is 12 bytes; the high word widens the number.
        let mut block = header(DESCRIPTOR, 7);
        let mut tag = [0u8; 12];
        tag[0..4].copy_from_slice(&0x0000_0102u32.to_be_bytes()); // low
        tag[4..6].copy_from_slice(&0u16.to_be_bytes()); // t_checksum (unused)
        tag[6..8].copy_from_slice(&(TAG_SAME_UUID | TAG_LAST).to_be_bytes());
        tag[8..12].copy_from_slice(&3u32.to_be_bytes()); // high
        block[12..24].copy_from_slice(&tag);
        let read = descriptor_tags(&block[..], &UUID, true).expect("a wide descriptor");
        assert_eq!(read.sequence, 7);
        assert_eq!(read.tags[0].block, (3u64 << 32) | 0x102);
        assert!(read.tags[0].last());
        // Read as a narrow descriptor the same bytes step 8 at a time, so the
        // high word is never consumed: the block number comes out truncated
        // (0x102, not 3<<32|0x102). That difference is why the `wide_tags`
        // switch must follow the journal superblock, not be guessed.
        let narrow = descriptor_tags(&block[..], &UUID, false).expect("the bytes still parse");
        assert_eq!(
            narrow.tags[0].block, 0x102,
            "the narrow walk drops the high word"
        );
    }

    #[test]
    fn a_wide_tag_journal_transaction_is_planned() {
        // The plan reads a descriptor's tag width from the journal superblock,
        // so the same transaction body with 12-byte tags replays like any other.
        let mut sb_block = header(SUPERBLOCK_V2, 0);
        sb_block[16..20].copy_from_slice(&4u32.to_be_bytes()); // s_maxlen
        sb_block[20..24].copy_from_slice(&1u32.to_be_bytes()); // s_first
        sb_block[24..28].copy_from_slice(&1u32.to_be_bytes()); // s_sequence
        sb_block[28..32].copy_from_slice(&1u32.to_be_bytes()); // s_start
        sb_block[40..44].copy_from_slice(&INCOMPAT_64BIT.to_be_bytes());
        let mut descriptor = header(DESCRIPTOR, 1);
        let mut tag = [0u8; 12];
        tag[0..4].copy_from_slice(&4417u32.to_be_bytes());
        tag[6..8].copy_from_slice(&TAG_LAST.to_be_bytes());
        descriptor[12..24].copy_from_slice(&tag);
        descriptor[24..40].copy_from_slice(&UUID);
        let mut data = [0u8; 1024];
        data[..4].copy_from_slice(b"WIDE");
        let blocks = [sb_block, descriptor, data, header(COMMIT, 1)];
        let refs: Vec<&[u8]> = blocks.iter().map(|b| &b[..]).collect();
        let sb = Super {
            maxlen: 4,
            first: 1,
            sequence: 1,
            start: 1,
            incompat: INCOMPAT_64BIT,
            checksum_type: 0,
        };
        let plan = plan(&refs, &sb, &UUID, false).expect("the wide transaction replays");
        assert_eq!(plan.transactions, 1);
        assert_eq!(plan.writes.len(), 1);
        assert_eq!(plan.writes[0].block, 4417);
        assert_eq!(&plan.writes[0].data[..4], b"WIDE");
    }

    #[test]
    fn a_journal_superblock_with_impossible_bounds_is_refused() {
        let mut block = [0u8; 1024];
        block[0..4].copy_from_slice(&MAGIC.to_be_bytes());
        block[4..8].copy_from_slice(&SUPERBLOCK_V2.to_be_bytes());
        block[16..20].copy_from_slice(&4u32.to_be_bytes());
        block[20..24].copy_from_slice(&5u32.to_be_bytes());
        assert_eq!(Super::parse(&block[..]), None, "first past the log");
        block[20..24].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(Super::parse(&block[..]), None, "first is 0");
        block[20..24].copy_from_slice(&1u32.to_be_bytes());
        block[28..32].copy_from_slice(&9u32.to_be_bytes());
        assert_eq!(Super::parse(&block[..]), None, "start past the log");
    }

    #[test]
    fn the_mount_words_say_whether_recovery_is_needed() {
        let mut block = [0u8; 1024];
        block[92..96].copy_from_slice(&4u32.to_le_bytes());
        block[96..100].copy_from_slice(&4u32.to_le_bytes());
        let mount = Mount::parse(&block[..]).expect("a superblock");
        assert!(mount.has_journal());
        assert!(mount.needs_recovery());
        block[96..100].copy_from_slice(&0u32.to_le_bytes());
        let mount = Mount::parse(&block[..]).expect("a superblock");
        assert!(!mount.needs_recovery());
    }

    #[test]
    fn the_kind_question_costs_one_magic_check() {
        assert_eq!(kind(&header(DESCRIPTOR, 4)[..]), Some((DESCRIPTOR, 4)));
        assert_eq!(kind(b"not a journal"), None);
        assert_eq!(kind(&[0u8; 11]), None);
    }

    fn journal_super(start: u32, sequence: u32, maxlen: u32) -> [u8; 1024] {
        let mut block = header(SUPERBLOCK_V2, 0);
        block[16..20].copy_from_slice(&maxlen.to_be_bytes());
        block[20..24].copy_from_slice(&1u32.to_be_bytes());
        block[24..28].copy_from_slice(&sequence.to_be_bytes());
        block[28..32].copy_from_slice(&start.to_be_bytes());
        block
    }

    fn revoke_table(sequence: u32, records: &[u32]) -> [u8; 1024] {
        let mut block = header(REVOKE, sequence);
        let used = 16 + records.len() * 4;
        block[12..16].copy_from_slice(&(used as u32).to_be_bytes());
        for (i, blocknr) in records.iter().enumerate() {
            block[16 + i * 4..20 + i * 4].copy_from_slice(&blocknr.to_be_bytes());
        }
        block
    }

    #[test]
    fn a_torn_descriptor_after_a_committed_transaction_keeps_the_prefix() {
        // Crash while appending the second transaction: its descriptor block
        // reached the medium with its header but its tags never did. The first
        // transaction's commit is complete, so the walk stops at the torn
        // descriptor and replays what committed instead of refusing the log.
        let sb_block = journal_super(1, 1, 8);
        let mut first = header(DESCRIPTOR, 1);
        first[12..20].copy_from_slice(&tag(4417, TAG_LAST));
        first[20..36].copy_from_slice(&UUID);
        let mut data = [0u8; 1024];
        data[..4].copy_from_slice(b"ONE!");
        let mut torn = header(DESCRIPTOR, 2);
        torn[12..16].fill(0);
        let blocks: [&[u8]; 5] = [&sb_block, &first, &data, &header(COMMIT, 1), &torn];
        let sb = Super::parse(&sb_block).expect("journal superblock");
        let plan = plan(&blocks, &sb, &UUID, false).expect("the committed prefix replays");
        assert_eq!(plan.transactions, 1);
        assert_eq!(plan.writes.len(), 1);
        assert_eq!(plan.writes[0].block, 4417);
        assert_eq!(plan.next_sequence, 2);
    }

    #[test]
    fn a_committed_transaction_plans_its_write() {
        let sb_block = journal_super(1, 1, 8);
        let mut descriptor = header(DESCRIPTOR, 1);
        descriptor[12..20].copy_from_slice(&tag(4417, TAG_LAST));
        descriptor[20..36].copy_from_slice(&UUID);
        let data = {
            let mut block = [0u8; 1024];
            block[..4].copy_from_slice(b"new\n");
            block
        };
        let commit = header(COMMIT, 1);
        let blocks: [&[u8]; 4] = [&sb_block, &descriptor, &data, &commit];
        let sb = Super::parse(&sb_block).expect("journal superblock");
        let plan = plan(&blocks, &sb, &UUID, false).expect("a plan");
        assert_eq!(plan.writes.len(), 1);
        assert_eq!(plan.writes[0].block, 4417);
        assert_eq!(plan.writes[0].data, &data[..]);
        assert!(!plan.writes[0].escaped);
        assert_eq!(plan.transactions, 1);
        assert_eq!(plan.next_sequence, 2);
        assert!(plan.revoked.is_empty());
    }

    #[test]
    fn a_transaction_without_its_commit_writes_nothing() {
        // The measured crash window (§3.53): descriptor and data are in the
        // journal, the commit never landed. The earlier committed transaction
        // still applies; the incomplete one is dropped rather than guessed.
        let sb_block = journal_super(1, 1, 8);
        let mut first = header(DESCRIPTOR, 1);
        first[12..20].copy_from_slice(&tag(1, TAG_LAST));
        first[20..36].copy_from_slice(&UUID);
        let first_data = [1u8; 1024];
        let first_commit = header(COMMIT, 1);
        let mut second = header(DESCRIPTOR, 2);
        second[12..20].copy_from_slice(&tag(2, TAG_LAST));
        second[20..36].copy_from_slice(&UUID);
        let second_data = [2u8; 1024];
        let blocks: [&[u8]; 6] = [
            &sb_block,
            &first,
            &first_data,
            &first_commit,
            &second,
            &second_data,
        ];
        let sb = Super::parse(&sb_block).expect("journal superblock");
        let plan = plan(&blocks, &sb, &UUID, false).expect("the committed prefix");
        assert_eq!(plan.writes.len(), 1);
        assert_eq!(plan.writes[0].block, 1);
        assert_eq!(plan.transactions, 1);
    }

    #[test]
    fn a_revoke_table_suppresses_the_write_it_names() {
        let sb_block = journal_super(1, 1, 8);
        let mut first = header(DESCRIPTOR, 1);
        first[12..20].copy_from_slice(&tag(2360, TAG_LAST));
        first[20..36].copy_from_slice(&UUID);
        let first_data = [1u8; 1024];
        let first_commit = header(COMMIT, 1);
        let mut second = header(DESCRIPTOR, 2);
        second[12..20].copy_from_slice(&tag(2361, TAG_LAST));
        second[20..36].copy_from_slice(&UUID);
        let second_data = [2u8; 1024];
        let revoke = revoke_table(2, &[2360]);
        let commit = header(COMMIT, 2);
        let blocks: [&[u8]; 8] = [
            &sb_block,
            &first,
            &first_data,
            &first_commit,
            &second,
            &second_data,
            &revoke,
            &commit,
        ];
        let sb = Super::parse(&sb_block).expect("journal superblock");
        let plan = plan(&blocks, &sb, &UUID, false).expect("a plan");
        assert_eq!(plan.writes.len(), 1, "the revoked 2360 write is suppressed");
        assert_eq!(plan.writes[0].block, 2361);
        assert_eq!(plan.revoked, vec![2360u64]);
        assert_eq!(plan.next_sequence, 3);
    }

    #[test]
    fn a_sequence_that_does_not_match_the_commit_is_refused() {
        let sb_block = journal_super(1, 1, 8);
        let mut descriptor = header(DESCRIPTOR, 1);
        descriptor[12..20].copy_from_slice(&tag(4417, TAG_LAST));
        descriptor[20..36].copy_from_slice(&UUID);
        let data = [0u8; 1024];
        let wrong = header(COMMIT, 2);
        let blocks: [&[u8]; 4] = [&sb_block, &descriptor, &data, &wrong];
        let sb = Super::parse(&sb_block).expect("journal superblock");
        assert_eq!(plan(&blocks, &sb, &UUID, false), None);
    }

    #[test]
    fn an_escaped_block_is_applied_with_the_magic_word_restored() {
        // Measured (§3.58): `TAG_ESCAPE` marks a data block whose first word is
        // the journal magic at rest, and replay writes the magic word back.
        let sb_block = journal_super(1, 1, 8);
        let mut descriptor = header(DESCRIPTOR, 1);
        descriptor[12..20].copy_from_slice(&tag(4417, TAG_ESCAPE | TAG_LAST));
        descriptor[20..36].copy_from_slice(&UUID);
        let mut data = [0u8; 1024];
        data[..4].copy_from_slice(&0u32.to_be_bytes());
        data[4..8].copy_from_slice(b"tail");
        let commit = header(COMMIT, 1);
        let blocks: [&[u8]; 4] = [&sb_block, &descriptor, &data, &commit];
        let sb = Super::parse(&sb_block).expect("journal superblock");
        let plan = plan(&blocks, &sb, &UUID, false).expect("a plan");
        assert!(plan.writes[0].escaped);
        let mut scratch = [0u8; 1024];
        let mut seen: Vec<(u64, Vec<u8>)> = Vec::new();
        assert!(apply(&plan, &mut scratch, |block, bytes| {
            seen.push((block, bytes.to_vec()));
            true
        }));
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, 4417);
        assert_eq!(&seen[0].1[..4], &MAGIC.to_be_bytes());
        assert_eq!(&seen[0].1[4..8], b"tail");
    }

    #[test]
    fn a_dirty_log_that_yields_no_transaction_is_refused() {
        // `s_start != 0` is the journal saying "a transaction is waiting".
        // Walking it and finding none is not the clean case: a volume whose
        // owner was promised a transaction must not mount writable, so the
        // planner refuses rather than hand back an empty plan (§3.61).
        let superblock = journal_super(1, 1, 8);
        let parsed = Super::parse(&superblock).expect("a journal superblock");
        let garbage = [0x11u8; 1024];
        let blocks: [&[u8]; 3] = [&superblock, &garbage, &garbage];
        assert_eq!(plan(&blocks, &parsed, &UUID, false), None);
        // And a clean journal (start 0) is the one case an empty plan is right.
        let clean = journal_super(0, 1, 8);
        let parsed = Super::parse(&clean).expect("a journal superblock");
        let blocks: [&[u8]; 1] = [&clean];
        let planned = plan(&blocks, &parsed, &UUID, false).expect("a clean journal");
        assert_eq!(planned.transactions, 0);
        assert!(planned.writes.is_empty());
    }

    #[test]
    fn a_commit_only_transaction_counts_and_writes_nothing() {
        // `debugfs journal_write` emits exactly this for an empty transaction
        // (§3.58): a commit block is a legal log entry on its own.
        let sb_block = journal_super(1, 1, 8);
        let commit = header(COMMIT, 1);
        let blocks: [&[u8]; 2] = [&sb_block, &commit];
        let sb = Super::parse(&sb_block).expect("journal superblock");
        let plan = plan(&blocks, &sb, &UUID, false).expect("a plan");
        assert!(plan.writes.is_empty());
        assert_eq!(plan.transactions, 1);
        assert_eq!(plan.next_sequence, 2);
    }
}

/// Lay out one descriptor block naming `entries`' blocks: the header, then one
/// 8-byte tag per block, with the volume's uuid after the first tag and
/// `SAME_UUID` on the rest (what e2fsprogs' own writer emits, §3.58).
///
/// `escaped` is the caller's answer from the block's own first word: a data
/// word equal to [`MAGIC`] must be stored escaped or the replay would read the
/// payload as a header. This is the narrow-tag shape; a journal whose
/// superblock declares `64BIT` needs [`descriptor_block_tags`] with `wide` set.
pub fn descriptor_block(
    sequence: u32,
    uuid: &[u8; 16],
    entries: &[(u64, bool)],
    block: &mut [u8],
) -> bool {
    descriptor_block_tags(sequence, uuid, entries, false, block)
}

/// Lay out one descriptor block in the tag width the journal's own superblock
/// declares.
///
/// A narrow tag is 8 bytes and a `64BIT` tag is 12, with the extra
/// `t_blocknr_high` word after the flags (`[`descriptor_tags`]`, §3.116). The
/// width is not a preference: it is the journal's `INCOMPAT_64BIT` bit, and a
/// descriptor laid out the other way is one this driver's own replay reads as
/// garbage - which is why the writer takes the bit rather than picking a shape.
///
/// The bound follows the width: the `n` tags occupy `12 + n*tag + 16` bytes
/// (the first carries the uuid), so a descriptor can name
/// `(len - 28) / tag` blocks. The narrow `(len - 28) / 8` let the writer fill a
/// block exactly; the wide bound is `(len - 28) / 12`, measured by the
/// round-trip tests below (§3.116, §3.128).
pub fn descriptor_block_tags(
    sequence: u32,
    uuid: &[u8; 16],
    entries: &[(u64, bool)],
    wide: bool,
    block: &mut [u8],
) -> bool {
    let tag_len = if wide { 12 } else { 8 };
    if entries.is_empty() || entries.len() > (block.len().saturating_sub(28)) / tag_len {
        return false;
    }
    block.fill(0);
    block[0..4].copy_from_slice(&MAGIC.to_be_bytes());
    block[4..8].copy_from_slice(&DESCRIPTOR.to_be_bytes());
    block[8..12].copy_from_slice(&sequence.to_be_bytes());
    let mut at = 12;
    for (index, (number, escaped)) in entries.iter().enumerate() {
        let mut flags = 0u16;
        if *escaped {
            flags |= TAG_ESCAPE;
        }
        if index > 0 {
            flags |= TAG_SAME_UUID;
        }
        if index + 1 == entries.len() {
            flags |= TAG_LAST;
        }
        // A narrow tag names a 32-bit block; the wide shape splits the number
        // exactly the way `descriptor_tags` reads it back (`low`, checksum,
        // flags, `high`).
        let low = u32::try_from(*number & 0xffff_ffff).expect("a masked word fits");
        let high = if wide {
            u32::try_from(*number >> 32).expect("a block number is 64 bits")
        } else {
            if u32::try_from(*number).is_err() {
                return false;
            }
            0
        };
        block[at..at + 4].copy_from_slice(&low.to_be_bytes());
        block[at + 4..at + 6].copy_from_slice(&0u16.to_be_bytes());
        block[at + 6..at + 8].copy_from_slice(&flags.to_be_bytes());
        if wide {
            block[at + 8..at + 12].copy_from_slice(&high.to_be_bytes());
        }
        at += tag_len;
        if index == 0 {
            block[at..at + 16].copy_from_slice(uuid);
            at += 16;
        }
    }
    true
}

/// One transaction's commit block: the header nothing follows (§3.58).
pub fn commit_block(sequence: u32, block: &mut [u8]) {
    block.fill(0);
    block[0..4].copy_from_slice(&MAGIC.to_be_bytes());
    block[4..8].copy_from_slice(&COMMIT.to_be_bytes());
    block[8..12].copy_from_slice(&sequence.to_be_bytes());
}

#[cfg(all(test, not(target_os = "none")))]
mod writer_tests {
    use super::*;

    const UUID: [u8; 16] = [
        0xbb, 0x59, 0xd0, 0x23, 0x31, 0xfd, 0x49, 0x28, 0xb5, 0x69, 0x54, 0x7b, 0xff, 0xa5, 0x5c,
        0x55,
    ];

    #[test]
    fn a_descriptor_the_writer_lays_out_reads_back() {
        // The writer half of the measured shape: tags, the uuid after the
        // first, SAME_UUID after it, LAST on the last, ESCAPE where the
        // payload's first word is the journal's magic.
        let mut block = [0u8; 1024];
        assert!(descriptor_block(
            7,
            &UUID,
            &[(4417, false), (4418, true)],
            &mut block
        ));
        let read = descriptor(&block[..], &UUID).expect("its own descriptor");
        assert_eq!(read.sequence, 7);
        assert_eq!(read.tags.len(), 2);
        assert_eq!(read.tags[0].block, 4417);
        assert!(!read.tags[0].escaped());
        assert!(!read.tags[0].last());
        assert_eq!(read.tags[1].block, 4418);
        assert!(read.tags[1].escaped());
        assert!(read.tags[1].last());

        let mut commit_bytes = [0u8; 1024];
        commit_block(7, &mut commit_bytes);
        assert_eq!(commit(&commit_bytes[..]), Some(7));
        assert!(!descriptor_block(7, &UUID, &[], &mut block));

        // A descriptor names at most `(len - 28) / 8` blocks: the first tag
        // carries the 16-byte uuid, so one more would run past the block. The
        // bound is the one `Core::journal_capacity` asks, and one tag over it
        // is refused rather than written off the end.
        let max = (1024 - 28) / 8;
        let full: Vec<(u64, bool)> = (0..max as u64).map(|n| (n + 1, false)).collect();
        assert!(descriptor_block(9, &UUID, &full, &mut block));
        let read = descriptor(&block[..], &UUID).expect("a full descriptor");
        assert_eq!(read.tags.len(), max);
        let over: Vec<(u64, bool)> = (0..=max as u64).map(|n| (n + 1, false)).collect();
        assert!(!descriptor_block(9, &UUID, &over, &mut block));
    }

    #[test]
    fn a_wide_descriptor_the_writer_lays_out_reads_back() {
        // The `64BIT` width: 12-byte tags with the high word after the flags,
        // the same sequence the reader (`descriptor_tags`) walks, and the
        // capacity its own bound asks - `(len - 28) / 12`, not `/ 8`. A block
        // number above the 32-bit line survives the round trip, which is the
        // one thing the narrow shape cannot carry.
        let mut block = [0u8; 1024];
        let first = 0x1_0000_0102u64;
        let second = 0x2_0000_0003u64;
        assert!(descriptor_block_tags(
            11,
            &UUID,
            &[(first, false), (second, true)],
            true,
            &mut block
        ));
        let read = descriptor_tags(&block[..], &UUID, true).expect("its own wide descriptor");
        assert_eq!(read.sequence, 11);
        assert_eq!(read.tags.len(), 2);
        assert_eq!(read.tags[0].block, first);
        assert!(!read.tags[0].escaped());
        assert_eq!(read.tags[1].block, second);
        assert!(read.tags[1].escaped());
        assert!(read.tags[1].last());

        let max = (1024 - 28) / 12;
        let full: Vec<(u64, bool)> = (0..max as u64).map(|n| (n + 1, false)).collect();
        assert!(descriptor_block_tags(12, &UUID, &full, true, &mut block));
        let read = descriptor_tags(&block[..], &UUID, true).expect("a full wide descriptor");
        assert_eq!(read.tags.len(), max);
        let over: Vec<(u64, bool)> = (0..=max as u64).map(|n| (n + 1, false)).collect();
        assert!(
            !descriptor_block_tags(12, &UUID, &over, true, &mut block),
            "one tag past the wide bound would run past the block"
        );

        // The narrow shape cannot name a block above 32 bits, and says so
        // rather than truncating it (§3.128's writer).
        assert!(!descriptor_block_tags(
            13,
            &UUID,
            &[(0x1_0000_0102, false)],
            false,
            &mut block
        ));
    }
}
